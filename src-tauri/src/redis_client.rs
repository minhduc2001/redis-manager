use redis::aio::MultiplexedConnection;
use redis::cluster::ClusterClient;
use redis::cluster_async::ClusterConnection;
use redis::{AsyncConnectionConfig, Client, Cmd, FromRedisValue, Pipeline, RedisResult, Script};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// TCP connect timeout. Without it an unreachable host blocks for the OS
/// default (~21s on Windows) and the UI looks frozen.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
/// Upper bound for a single command round-trip.
pub const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub enum RedisConnection {
    Standalone(MultiplexedConnection),
    Cluster {
        cluster: ClusterConnection,
        masters: Arc<Mutex<Vec<(String, MultiplexedConnection)>>>,
    },
}

impl RedisConnection {
    /// Run a command on whichever connection kind this is. Both handles are
    /// cheap `Arc` clones, so cloning per call is fine.
    pub async fn query<T: FromRedisValue>(&self, cmd: &Cmd) -> RedisResult<T> {
        match self {
            RedisConnection::Standalone(con) => cmd.query_async(&mut con.clone()).await,
            RedisConnection::Cluster { cluster, .. } => cmd.query_async(&mut cluster.clone()).await,
        }
    }

    /// Run a pipeline. In cluster mode all commands must target the same slot
    /// (callers only pipeline commands on a single key).
    pub async fn query_pipe<T: FromRedisValue>(&self, pipe: &Pipeline) -> RedisResult<T> {
        match self {
            RedisConnection::Standalone(con) => pipe.query_async(&mut con.clone()).await,
            RedisConnection::Cluster { cluster, .. } => pipe.query_async(&mut cluster.clone()).await,
        }
    }

    /// EVALSHA with automatic SCRIPT LOAD fallback.
    pub async fn invoke_script<T: FromRedisValue>(
        &self,
        script: &Script,
        keys: &[&str],
        args: &[String],
    ) -> RedisResult<T> {
        let mut inv = script.prepare_invoke();
        for k in keys {
            inv.key(*k);
        }
        for a in args {
            inv.arg(a.as_str());
        }
        match self {
            RedisConnection::Standalone(con) => inv.invoke_async(&mut con.clone()).await,
            RedisConnection::Cluster { cluster, .. } => inv.invoke_async(&mut cluster.clone()).await,
        }
    }
}

#[derive(Clone)]
pub struct ConnectionEntry {
    pub connection: RedisConnection,
    pub url: String,
    pub mode: String,
    pub name: String,
    pub auth: Auth,
    pub master_nodes: Vec<String>,
    pub seed_hosts: Vec<String>,
}

#[derive(Clone, Default)]
pub struct Auth {
    pub username: Option<String>,
    pub password: Option<String>,
}

impl Auth {
    pub fn new(username: Option<String>, password: Option<String>) -> Self {
        let norm = |v: Option<String>| v.filter(|s| !s.is_empty());
        Self { username: norm(username), password: norm(password) }
    }
}

pub struct RedisState {
    pub connections: Arc<Mutex<HashMap<String, ConnectionEntry>>>,
    pub active_id: Arc<Mutex<Option<String>>>,
}

fn conn_config() -> AsyncConnectionConfig {
    AsyncConnectionConfig::new()
        .set_connection_timeout(CONNECT_TIMEOUT)
        .set_response_timeout(RESPONSE_TIMEOUT)
}

async fn open_multiplexed(host: &str, auth: &Auth) -> Result<MultiplexedConnection, String> {
    let url = build_redis_url(host, auth);
    let client = Client::open(url.as_str()).map_err(|e| format!("Invalid address '{}': {}", host, e))?;
    client
        .get_multiplexed_async_connection_with_config(&conn_config())
        .await
        .map_err(|e| format!("Failed to connect to {}: {}", clean_host_port(host), e))
}

async fn open_cluster(urls: &[&str], auth: &Auth, retries: u32) -> Result<ClusterConnection, String> {
    let connection_urls: Vec<String> = urls.iter().map(|u| build_redis_url(u, auth)).collect();
    let client = ClusterClient::builder(connection_urls)
        .retries(retries)
        .connection_timeout(CONNECT_TIMEOUT)
        .response_timeout(RESPONSE_TIMEOUT)
        .build()
        .map_err(|e| format!("Failed to build cluster client: {}", e))?;
    client
        .get_async_connection()
        .await
        .map_err(|e| format!("Failed to connect to cluster: {}", e))
}

fn split_urls(url: &str) -> Vec<&str> {
    url.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect()
}

impl RedisState {
    pub fn new() -> Self {
        Self {
            connections: Arc::new(Mutex::new(HashMap::new())),
            active_id: Arc::new(Mutex::new(None)),
        }
    }

    /// Opens (or re-opens, if `id` already exists) a connection and makes it active.
    pub async fn connect(&self, id: &str, name: &str, url: &str, auth: Auth) -> Result<String, String> {
        let urls = split_urls(url);
        if urls.is_empty() {
            return Err("No host provided".to_string());
        }
        let seed_hosts: Vec<String> = urls.iter().map(|u| extract_host(u)).collect();

        let (conn, mode, master_nodes) = if urls.len() > 1 {
            match open_cluster(&urls, &auth, 3).await {
                Ok(mut con) => {
                    let masters = discover_cluster_masters(&mut con, &urls).await;
                    (cluster_conn(con), "cluster".to_string(), masters)
                }
                Err(cluster_err) => match open_multiplexed(urls[0], &auth).await {
                    Ok(con) => (RedisConnection::Standalone(con), "standalone".to_string(), vec![urls[0].to_string()]),
                    Err(_) => return Err(format!("{} (standalone fallback also failed)", cluster_err)),
                },
            }
        } else {
            match open_multiplexed(urls[0], &auth).await {
                Ok(con) => {
                    // A single seed may still point at a cluster node: detect it so
                    // that MOVED redirections are handled transparently.
                    let mut probe = con.clone();
                    let cluster_enabled = redis::cmd("INFO")
                        .arg("cluster")
                        .query_async::<String>(&mut probe)
                        .await
                        .map(|s| s.contains("cluster_enabled:1"))
                        .unwrap_or(false);
                    if cluster_enabled {
                        match open_cluster(&urls, &auth, 3).await {
                            Ok(mut cl) => {
                                let masters = discover_cluster_masters(&mut cl, &urls).await;
                                (cluster_conn(cl), "cluster".to_string(), masters)
                            }
                            Err(_) => (RedisConnection::Standalone(con), "standalone".to_string(), vec![urls[0].to_string()]),
                        }
                    } else {
                        (RedisConnection::Standalone(con), "standalone".to_string(), vec![urls[0].to_string()])
                    }
                }
                Err(standalone_err) => match open_cluster(&urls, &auth, 1).await {
                    Ok(mut con) => {
                        let masters = discover_cluster_masters(&mut con, &urls).await;
                        (cluster_conn(con), "cluster".to_string(), masters)
                    }
                    Err(_) => return Err(standalone_err),
                },
            }
        };

        let entry = ConnectionEntry {
            connection: conn,
            url: url.to_string(),
            mode: mode.clone(),
            name: name.to_string(),
            auth,
            master_nodes,
            seed_hosts,
        };

        self.connections.lock().await.insert(id.to_string(), entry);
        // Only claim "active" when nothing is active yet. Several connections may be
        // opened in parallel; the UI picks the active one explicitly via set_active,
        // so a slow connect finishing late must not silently redirect commands.
        let mut active = self.active_id.lock().await;
        if active.is_none() {
            *active = Some(id.to_string());
        }
        Ok(mode)
    }

    pub async fn disconnect(&self, id: &str) -> Result<(), String> {
        let mut conns = self.connections.lock().await;
        conns.remove(id);
        let mut active = self.active_id.lock().await;
        if active.as_deref() == Some(id) {
            *active = conns.keys().next().cloned();
        }
        Ok(())
    }

    pub async fn set_active(&self, id: &str) -> Result<(), String> {
        if !self.connections.lock().await.contains_key(id) {
            return Err("Connection not found".to_string());
        }
        *self.active_id.lock().await = Some(id.to_string());
        Ok(())
    }

    pub async fn rename(&self, id: &str, name: &str) {
        if let Some(e) = self.connections.lock().await.get_mut(id) {
            e.name = name.to_string();
        }
    }

    pub async fn get_active_entry(&self) -> Result<ConnectionEntry, String> {
        let id = self
            .active_id
            .lock()
            .await
            .clone()
            .ok_or_else(|| "No active connection".to_string())?;
        let conns = self.connections.lock().await;
        conns.get(&id).cloned().ok_or_else(|| "Connection not found".to_string())
    }

    pub async fn get_active_connection(&self) -> Result<RedisConnection, String> {
        Ok(self.get_active_entry().await?.connection)
    }

    /// Direct connections to every master (needed for SCAN / DBSIZE / INFO,
    /// which are per-node in a cluster). Cached after the first call.
    pub async fn get_master_connections(&self) -> Result<Vec<(String, MultiplexedConnection)>, String> {
        let entry = self.get_active_entry().await?;
        match &entry.connection {
            RedisConnection::Standalone(con) => Ok(vec![(entry.url.clone(), con.clone())]),
            RedisConnection::Cluster { masters, .. } => {
                let mut guard = masters.lock().await;
                if !guard.is_empty() {
                    return Ok(guard.clone());
                }

                let connect_all = |nodes: Vec<String>| {
                    let seeds = entry.seed_hosts.clone();
                    let auth = entry.auth.clone();
                    futures::future::join_all(nodes.into_iter().map(move |n| {
                        let seeds = seeds.clone();
                        let auth = auth.clone();
                        async move { connect_master_node(&n, &seeds, &auth).await.ok().map(|c| (n, c)) }
                    }))
                };

                let mut conns: Vec<_> = connect_all(entry.master_nodes.clone()).await.into_iter().flatten().collect();
                if conns.is_empty() {
                    let seeds: Vec<String> = split_urls(&entry.url).into_iter().map(String::from).collect();
                    conns = connect_all(seeds).await.into_iter().flatten().collect();
                }
                if conns.is_empty() {
                    return Err("Failed to connect to any cluster master node".to_string());
                }
                *guard = conns.clone();
                Ok(conns)
            }
        }
    }

    pub async fn invalidate_master_connections(&self) {
        if let Ok(entry) = self.get_active_entry().await {
            if let RedisConnection::Cluster { masters, .. } = &entry.connection {
                masters.lock().await.clear();
            }
        }
    }

    pub async fn get_connection_list(&self) -> Vec<(String, String, String, bool, String)> {
        let conns = self.connections.lock().await;
        let active = self.active_id.lock().await.clone().unwrap_or_default();
        conns
            .iter()
            .map(|(id, e)| (id.clone(), e.name.clone(), e.mode.clone(), *id == active, e.url.clone()))
            .collect()
    }
}

fn cluster_conn(cluster: ClusterConnection) -> RedisConnection {
    RedisConnection::Cluster {
        cluster,
        masters: Arc::new(Mutex::new(Vec::new())),
    }
}

pub fn extract_host(host_port: &str) -> String {
    let clean = clean_host_port(host_port);
    clean.split(':').next().unwrap_or(&clean).to_string()
}

pub fn clean_host_port(host_port: &str) -> String {
    let clean = host_port
        .trim()
        .trim_start_matches("redis://")
        .trim_start_matches("rediss://");
    match clean.rsplit_once('@') {
        Some((_, host)) => host.to_string(),
        None => clean.to_string(),
    }
}

/// Percent-encode characters that would break the `redis://:pwd@host` URL.
fn encode_password(pwd: &str) -> String {
    let mut out = String::with_capacity(pwd.len());
    for b in pwd.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

pub fn build_redis_url(host_port: &str, auth: &Auth) -> String {
    let clean = clean_host_port(host_port);
    let scheme = if host_port.trim().starts_with("rediss://") { "rediss" } else { "redis" };
    let user = auth.username.as_deref().map(encode_password).unwrap_or_default();
    match auth.password.as_deref() {
        Some(pwd) => format!("{}://{}:{}@{}", scheme, user, encode_password(pwd), clean),
        None if !user.is_empty() => format!("{}://{}@{}", scheme, user, clean),
        None => format!("{}://{}", scheme, clean),
    }
}

async fn discover_cluster_masters(con: &mut ClusterConnection, seed_urls: &[&str]) -> Vec<String> {
    let mut masters: Vec<String> = Vec::new();
    if let Ok(info) = redis::cmd("CLUSTER").arg("NODES").query_async::<String>(con).await {
        for line in info.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 3 {
                continue;
            }
            let flags = parts[2];
            let is_master = flags.split(',').any(|f| f == "master");
            if !is_master || flags.contains("fail") {
                continue;
            }
            let addr = parts[1].split('@').next().unwrap_or(parts[1]);
            let host_port = addr.split(',').next().unwrap_or(addr).to_string();
            if !host_port.is_empty() && !masters.contains(&host_port) {
                masters.push(host_port);
            }
        }
    }
    if masters.is_empty() {
        for u in seed_urls {
            let hp = clean_host_port(u);
            if !hp.is_empty() && !masters.contains(&hp) {
                masters.push(hp);
            }
        }
    }
    masters
}

pub async fn connect_master_node(
    node_addr: &str,
    seed_hosts: &[String],
    auth: &Auth,
) -> Result<MultiplexedConnection, String> {
    if let Ok(con) = open_multiplexed(node_addr, auth).await {
        return Ok(con);
    }
    // Announced address unreachable (Docker / NAT): try the announced port on the seed hosts.
    if let Some((_, port)) = node_addr.rsplit_once(':') {
        for host in seed_hosts {
            let alt = format!("{}:{}", host, port);
            if alt != node_addr {
                if let Ok(con) = open_multiplexed(&alt, auth).await {
                    return Ok(con);
                }
            }
        }
    }
    Err(format!("Failed to connect to cluster master node: {}", node_addr))
}

/// Returns round-trip latency of PING in milliseconds.
pub async fn test_redis_connection(url: &str, auth: &Auth) -> Result<u64, String> {
    let urls = split_urls(url);
    if urls.is_empty() {
        return Err("No host provided".to_string());
    }
    if urls.len() > 1 {
        let mut con = open_cluster(&urls, auth, 1).await?;
        let start = std::time::Instant::now();
        redis::cmd("PING")
            .query_async::<String>(&mut con)
            .await
            .map_err(|e| format!("PING failed: {}", e))?;
        Ok(start.elapsed().as_millis() as u64)
    } else {
        let mut con = open_multiplexed(urls[0], auth).await?;
        let start = std::time::Instant::now();
        redis::cmd("PING")
            .query_async::<String>(&mut con)
            .await
            .map_err(|e| format!("PING failed: {}", e))?;
        Ok(start.elapsed().as_millis() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_urls() {
        let none = Auth::default();
        assert_eq!(build_redis_url("127.0.0.1:6379", &none), "redis://127.0.0.1:6379");
        let pw = Auth::new(None, Some("p@ss:w/rd".into()));
        assert_eq!(build_redis_url("h:1", &pw), "redis://:p%40ss%3Aw%2Frd@h:1");
        let acl = Auth::new(Some("app".into()), Some("x".into()));
        assert_eq!(build_redis_url("redis://old:creds@h:1", &acl), "redis://app:x@h:1");
        assert_eq!(build_redis_url("h:1", &Auth::new(Some("u".into()), None)), "redis://u@h:1");
        assert_eq!(extract_host("redis://h.example:7000"), "h.example");
    }
}
