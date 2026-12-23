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
    /// Read-only (safe) mode: every write is refused in the backend, whatever the UI does.
    pub read_only: bool,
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
            read_only: false,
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

    /// The active connection, for a write. Refused when the connection is read-only.
    /// Every mutating command must go through this (or `ensure_command_allowed`).
    pub async fn writable_connection(&self) -> Result<RedisConnection, String> {
        let entry = self.get_active_entry().await?;
        if entry.read_only {
            return Err(READ_ONLY_ERROR.to_string());
        }
        Ok(entry.connection)
    }

    /// Guard for raw commands (CLI): refuses write commands on a read-only connection.
    pub async fn ensure_command_allowed(&self, args: &[Vec<u8>]) -> Result<(), String> {
        let entry = self.get_active_entry().await?;
        if entry.read_only && is_write_command(args) {
            let name = args.first().map(|a| String::from_utf8_lossy(a).to_uppercase()).unwrap_or_default();
            return Err(format!("{} ({} is a write command)", READ_ONLY_ERROR, name));
        }
        Ok(())
    }

    pub async fn set_read_only(&self, id: &str, read_only: bool) -> Result<(), String> {
        let mut conns = self.connections.lock().await;
        let entry = conns.get_mut(id).ok_or_else(|| "Connection not found".to_string())?;
        entry.read_only = read_only;
        Ok(())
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

pub const READ_ONLY_ERROR: &str = "Connection is in read-only mode";

/// Whether a raw command (name + args) can modify data or server state.
/// Conservative: unknown module commands that look like writes are treated as writes.
pub fn is_write_command(args: &[Vec<u8>]) -> bool {
    let Some(first) = args.first() else { return false };
    let name = String::from_utf8_lossy(first).to_uppercase();
    let sub = args.get(1).map(|a| String::from_utf8_lossy(a).to_uppercase()).unwrap_or_default();
    let has_arg = |w: &str| args.iter().skip(1).any(|a| a.eq_ignore_ascii_case(w.as_bytes()));
    match name.as_str() {
        // Commands with read-only subcommands
        "CONFIG" => sub != "GET",
        "CLIENT" => !matches!(sub.as_str(), "LIST" | "INFO" | "GETNAME" | "ID" | "TRACKINGINFO" | "GETREDIR" | "NO-EVICT" | "NO-TOUCH"),
        "SCRIPT" => sub != "EXISTS",
        "FUNCTION" => !matches!(sub.as_str(), "LIST" | "DUMP" | "STATS"),
        "ACL" => !matches!(sub.as_str(), "WHOAMI" | "LIST" | "USERS" | "CAT" | "GETUSER" | "LOG" | "DRYRUN" | "GENPASS"),
        "CLUSTER" => !matches!(
            sub.as_str(),
            "INFO" | "NODES" | "SLOTS" | "SHARDS" | "KEYSLOT" | "COUNTKEYSINSLOT" | "GETKEYSINSLOT" | "MYID" | "MYSHARDID" | "REPLICAS" | "SLAVES" | "LINKS"
        ),
        "MEMORY" => sub == "PURGE",
        "XGROUP" => sub != "HELP",
        "SORT" | "GEORADIUS" | "GEORADIUSBYMEMBER" => has_arg("STORE") || has_arg("STOREDIST"),
        // Pure writes
        "SET" | "SETEX" | "PSETEX" | "SETNX" | "GETSET" | "GETDEL" | "GETEX" | "APPEND" | "INCR" | "INCRBY"
        | "INCRBYFLOAT" | "DECR" | "DECRBY" | "SETRANGE" | "MSET" | "MSETNX" | "DEL" | "UNLINK" | "EXPIRE"
        | "PEXPIRE" | "EXPIREAT" | "PEXPIREAT" | "PERSIST" | "RENAME" | "RENAMENX" | "MOVE" | "COPY"
        | "RESTORE" | "RESTORE-ASKING" | "MIGRATE" | "HSET" | "HSETNX" | "HMSET" | "HDEL" | "HINCRBY"
        | "HINCRBYFLOAT" | "HEXPIRE" | "HPEXPIRE" | "HEXPIREAT" | "HPEXPIREAT" | "HPERSIST" | "HGETDEL"
        | "HGETEX" | "HSETEX" | "LPUSH" | "RPUSH" | "LPUSHX" | "RPUSHX" | "LPOP" | "RPOP" | "RPOPLPUSH"
        | "LMOVE" | "BLMOVE" | "BRPOPLPUSH" | "BLPOP" | "BRPOP" | "LSET" | "LREM" | "LINSERT" | "LTRIM"
        | "LMPOP" | "BLMPOP" | "SADD" | "SREM" | "SPOP" | "SMOVE" | "SINTERSTORE" | "SUNIONSTORE"
        | "SDIFFSTORE" | "ZADD" | "ZREM" | "ZINCRBY" | "ZPOPMIN" | "ZPOPMAX" | "BZPOPMIN" | "BZPOPMAX"
        | "ZREMRANGEBYSCORE" | "ZREMRANGEBYRANK" | "ZREMRANGEBYLEX" | "ZUNIONSTORE" | "ZINTERSTORE"
        | "ZDIFFSTORE" | "ZRANGESTORE" | "ZMPOP" | "BZMPOP" | "XADD" | "XDEL" | "XTRIM" | "XACK" | "XCLAIM"
        | "XAUTOCLAIM" | "XSETID" | "XREADGROUP" | "PFADD" | "PFMERGE" | "PFDEBUG" | "GEOADD"
        | "GEOSEARCHSTORE" | "SETBIT" | "BITOP" | "BITFIELD" | "FLUSHDB" | "FLUSHALL" | "SWAPDB" | "EVAL"
        | "EVALSHA" | "FCALL" | "SHUTDOWN" | "DEBUG" | "SAVE" | "BGSAVE" | "BGREWRITEAOF" | "REPLICAOF"
        | "SLAVEOF" | "FAILOVER" | "MULTI" | "EXEC" | "PUBLISH" | "SPUBLISH" | "MODULE" => true,
        "LATENCY" => sub == "RESET",
        "SLOWLOG" => sub == "RESET",
        _ => {
            // Module commands (JSON.SET, TS.ADD, BF.ADD, FT.DROPINDEX…): guess from the verb.
            if let Some((_, verb)) = name.split_once('.') {
                const W: [&str; 14] = [
                    "SET", "DEL", "ADD", "INCR", "MERGE", "CLEAR", "TOGGLE", "APPEND", "POP", "INSERT", "CREATE",
                    "DROP", "ALTER", "RESERVE",
                ];
                W.iter().any(|w| verb.contains(w))
            } else {
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_write_commands() {
        let c = |s: &str| s.split(' ').map(|x| x.as_bytes().to_vec()).collect::<Vec<_>>();
        for w in ["SET a b", "del a", "CONFIG SET maxmemory 1", "EVAL x 0", "SORT k STORE d", "JSON.SET k $ 1", "FLUSHALL", "XGROUP CREATE s g $", "SLOWLOG RESET"] {
            assert!(is_write_command(&c(w)), "{} should be a write", w);
        }
        for r in ["GET a", "HGETALL h", "CONFIG GET *", "CLIENT LIST", "SORT k LIMIT 0 10", "JSON.GET k", "INFO", "SCAN 0", "SLOWLOG GET 10", "OBJECT ENCODING k", "XINFO STREAM s", "EVAL_RO x 0", "MEMORY USAGE k"] {
            assert!(!is_write_command(&c(r)), "{} should be read-only", r);
        }
    }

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
