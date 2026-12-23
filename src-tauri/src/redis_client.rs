use crate::conn_options::{ConnectOptions, SentinelOptions, TlsMaterial, MAX_DB};
use crate::ssh_tunnel::SshTunnel;
use redis::aio::MultiplexedConnection;
use redis::cluster::ClusterClient;
use redis::cluster_async::ClusterConnection;
use redis::{
    AsyncConnectionConfig, Client, Cmd, ConnectionAddr, ConnectionInfo, FromRedisValue, Pipeline, RedisConnectionInfo,
    RedisResult, Script, TlsMode,
};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// TCP connect timeout. Without it an unreachable host blocks for the OS
/// default (~21s on Windows) and the UI looks frozen.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
/// Upper bound for a single command round-trip.
pub const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

const CLUSTER_OVER_SSH: &str = "This server is a Redis Cluster node. Redis Cluster through an SSH tunnel is not supported \
     (cluster nodes redirect clients to addresses the tunnel cannot follow). Connect without SSH or to a standalone / sentinel setup.";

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
    /// "standalone", "cluster" or "sentinel".
    pub mode: String,
    pub name: String,
    /// Standalone / sentinel: the node in use. Cluster: the masters.
    pub master_nodes: Vec<String>,
    pub seed_hosts: Vec<String>,
    /// Read-only (safe) mode: every write is refused in the backend, whatever the UI does.
    pub read_only: bool,
    /// Selected logical database (always 0 for a cluster).
    pub db: i64,
    /// How nodes are reached (auth, TLS, SSH tunnel). Holding it keeps the tunnel alive.
    pub link: Link,
    /// Normalised options the connection was opened with (no secrets).
    pub options: ConnectOptions,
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

/// Everything needed to open a connection to one node of a connection:
/// credentials, TLS material, database and the optional SSH tunnel.
#[derive(Clone, Default)]
pub struct Link {
    pub auth: Auth,
    pub tls: Option<TlsMaterial>,
    pub db: i64,
    pub tunnel: Option<Arc<SshTunnel>>,
}

/// Secrets of the extra hops, read from the keychain (or the form) by the command layer.
#[derive(Default)]
pub struct ExtraSecrets {
    /// SSH password, or private-key passphrase.
    pub ssh: Option<String>,
    /// Password of the sentinels.
    pub sentinel: Option<String>,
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

/// rustls needs a process-wide crypto provider; only `ring` is compiled in, but
/// install it explicitly so another dependency enabling a second provider can
/// never turn TLS connects into a panic.
fn ensure_crypto_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// `host:port` (scheme, credentials and path stripped) → (host, port). Default port 6379.
pub fn split_host_port(host_port: &str) -> Result<(String, u16), String> {
    let clean = clean_host_port(host_port);
    let clean = clean.split(['/', '?', '#']).next().unwrap_or("").trim();
    if clean.is_empty() {
        return Err(format!("Invalid address '{}'", host_port.trim()));
    }
    // [v6]:port, [v6], host:port, host
    let (host, port) = if let Some(rest) = clean.strip_prefix('[') {
        let (h, after) = rest.split_once(']').ok_or_else(|| format!("Invalid address '{}'", clean))?;
        (h.to_string(), after.strip_prefix(':'))
    } else {
        match clean.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') => (h.to_string(), Some(p)),
            Some(_) => (clean.to_string(), None), // bare IPv6
            None => (clean.to_string(), None),
        }
    };
    let port = match port {
        Some(p) => p.parse::<u16>().map_err(|_| format!("Invalid port in '{}'", clean))?,
        None => 6379,
    };
    if host.is_empty() {
        return Err(format!("Invalid address '{}'", clean));
    }
    Ok((host, port))
}

fn join_host_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{}]:{}", host, port)
    } else {
        format!("{}:{}", host, port)
    }
}

/// redis-rs connection info for one node. `via` replaces the address (SSH local forward).
fn node_info(host_port: &str, link: &Link, via: Option<SocketAddr>, db: i64) -> Result<ConnectionInfo, String> {
    let (host, port) = match via {
        Some(a) => (a.ip().to_string(), a.port()),
        None => split_host_port(host_port)?,
    };
    let addr = match &link.tls {
        Some(t) => ConnectionAddr::TcpTls { host, port, insecure: t.insecure, tls_params: None },
        None => ConnectionAddr::Tcp(host, port),
    };
    Ok(ConnectionInfo {
        addr,
        redis: RedisConnectionInfo {
            db,
            username: link.auth.username.clone(),
            password: link.auth.password.clone(),
            ..Default::default()
        },
    })
}

fn make_client(info: ConnectionInfo, link: &Link) -> Result<Client, String> {
    let res = match &link.tls {
        Some(t) => {
            ensure_crypto_provider();
            match &t.certs {
                Some(certs) => Client::build_with_tls(info, certs.clone()),
                None => Client::open(info),
            }
        }
        None => Client::open(info),
    };
    res.map_err(|e| format!("Invalid connection settings: {}", e))
}

async fn open_multiplexed(host: &str, link: &Link) -> Result<MultiplexedConnection, String> {
    let via = match &link.tunnel {
        Some(t) => {
            let (h, p) = split_host_port(host)?;
            Some(t.forward(&h, p).await?)
        }
        None => None,
    };
    let shown = match &link.tunnel {
        Some(t) => format!("{} (via SSH {})", clean_host_port(host), t.label),
        None => clean_host_port(host),
    };
    let con = match (via, &link.tls) {
        // Verified TLS through a tunnel: redis-rs would check the certificate
        // against the local forward (127.0.0.1), so do the handshake ourselves
        // with the real Redis host name.
        (Some(local), Some(tls)) if !tls.insecure => {
            let (server, _) = split_host_port(host)?;
            tls_over_forward(local, &server, tls, link).await
        }
        _ => {
            let client = make_client(node_info(host, link, via, link.db)?, link)?;
            client.get_multiplexed_async_connection_with_config(&conn_config()).await.map_err(|e| e.to_string())
        }
    }
    .map_err(|e| {
        if needs_auth(&e) { auth_error(&shown, &link.auth, &e) } else { format!("Failed to connect to {}: {}", shown, e) }
    })?;
    // A server that needs a password accepts the socket and answers NOAUTH to
    // everything: fail here, with a clear message, rather than on every request.
    let mut probe = con.clone();
    if let Err(e) = redis::cmd("PING").query_async::<redis::Value>(&mut probe).await {
        return Err(auth_error(&shown, &link.auth, &e.to_string()));
    }
    Ok(con)
}

/// The server wants a password (NOAUTH on a command, or on the SELECT redis-rs sends while connecting).
fn needs_auth(err: &str) -> bool {
    err.contains("NOAUTH") || err.contains("Authentication required")
}

fn auth_error(shown: &str, auth: &Auth, err: &str) -> String {
    if needs_auth(err) {
        let hint = if auth.password.is_some() { "check the username" } else { "enter the password" };
        format!("{} requires authentication (NOAUTH): {}", shown, hint)
    } else {
        format!("{} did not answer PING: {}", shown, err)
    }
}

/// rustls client config from our TLS material (system roots unless a CA file is set).
fn rustls_config(tls: &TlsMaterial) -> Result<rustls::ClientConfig, String> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    match tls.certs.as_ref().and_then(|c| c.root_cert.as_ref()) {
        Some(pem) => {
            for cert in rustls_pemfile::certs(&mut pem.as_slice()) {
                let cert = cert.map_err(|e| format!("Invalid CA certificate: {}", e))?;
                roots.add(cert).map_err(|e| format!("Invalid CA certificate: {}", e))?;
            }
        }
        None => {
            for cert in rustls_native_certs::load_native_certs().map_err(|e| format!("Cannot load system certificates: {}", e))? {
                let _ = roots.add(cert);
            }
        }
    }
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots);
    match tls.certs.as_ref().and_then(|c| c.client_tls.as_ref()) {
        Some(client) => {
            let chain: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut client.client_cert.as_slice())
                .collect::<Result<_, _>>()
                .map_err(|e| format!("Invalid client certificate: {}", e))?;
            let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut client.client_key.as_slice())
                .map_err(|e| format!("Invalid client key: {}", e))?
                .ok_or_else(|| "No private key in the client key file".to_string())?;
            builder.with_client_auth_cert(chain, key).map_err(|e| format!("Invalid client certificate / key: {}", e))
        }
        None => Ok(builder.with_no_client_auth()),
    }
}

/// TLS handshake over the SSH local forward, verified against `server_name`,
/// then the usual redis-rs setup (AUTH, SELECT) on that stream.
async fn tls_over_forward(local: SocketAddr, server_name: &str, tls: &TlsMaterial, link: &Link) -> Result<MultiplexedConnection, String> {
    let config = std::sync::Arc::new(rustls_config(tls)?);
    let name = rustls::pki_types::ServerName::try_from(server_name.to_string())
        .map_err(|_| format!("'{}' is not a valid TLS server name", server_name))?;
    let info = node_info(server_name, link, None, link.db)?.redis;
    let handshake = async move {
        let tcp = tokio::net::TcpStream::connect(local).await.map_err(|e| e.to_string())?;
        let _ = tcp.set_nodelay(true);
        let stream = tokio_rustls::TlsConnector::from(config)
            .connect(name, tcp)
            .await
            .map_err(|e| format!("TLS handshake failed: {}", e))?;
        let (con, driver) = MultiplexedConnection::new_with_response_timeout(&info, stream, Some(RESPONSE_TIMEOUT))
            .await
            .map_err(|e| e.to_string())?;
        tokio::spawn(driver);
        Ok::<_, String>(con)
    };
    tokio::time::timeout(CONNECT_TIMEOUT, handshake)
        .await
        .map_err(|_| "timed out".to_string())?
}

async fn open_cluster(urls: &[&str], link: &Link, retries: u32) -> Result<ClusterConnection, String> {
    if link.tunnel.is_some() {
        return Err(CLUSTER_OVER_SSH.to_string());
    }
    let nodes = urls.iter().map(|u| node_info(u, link, None, 0)).collect::<Result<Vec<_>, _>>()?;
    let mut builder = ClusterClient::builder(nodes)
        .retries(retries)
        .connection_timeout(CONNECT_TIMEOUT)
        .response_timeout(RESPONSE_TIMEOUT);
    if let Some(t) = &link.tls {
        ensure_crypto_provider();
        // Set the mode first: `certs()` alone would force verification on.
        builder = builder.tls(if t.insecure { TlsMode::Insecure } else { TlsMode::Secure });
        if let Some(certs) = &t.certs {
            builder = builder.certs(certs.clone());
        }
    }
    let client = builder.build().map_err(|e| format!("Failed to build cluster client: {}", e))?;
    let mut con = client
        .get_async_connection()
        .await
        .map_err(|e| format!("Failed to connect to cluster: {}", e))?;
    if let Err(e) = redis::cmd("PING").query_async::<redis::Value>(&mut con).await {
        return Err(auth_error(&format!("Cluster {}", clean_host_port(urls[0])), &link.auth, &e.to_string()));
    }
    Ok(con)
}

async fn is_cluster_node(con: &MultiplexedConnection) -> bool {
    redis::cmd("INFO")
        .arg("cluster")
        .query_async::<String>(&mut con.clone())
        .await
        .map(|s| s.contains("cluster_enabled:1"))
        .unwrap_or(false)
}

pub(crate) fn split_urls(url: &str) -> Vec<&str> {
    url.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect()
}

/// Ask the sentinels, in order, for the current master address of `opts.master_name`.
async fn resolve_sentinel_master(
    sentinels: &[&str],
    opts: &SentinelOptions,
    password: Option<String>,
    link: &Link,
) -> Result<String, String> {
    // Sentinels have no databases; they share the TLS settings and tunnel of the data nodes.
    let slink = Link {
        auth: Auth::new(opts.username.clone(), password),
        tls: link.tls.clone(),
        db: 0,
        tunnel: link.tunnel.clone(),
    };
    let mut errors = Vec::new();
    for s in sentinels {
        let mut con = match open_multiplexed(s, &slink).await {
            Ok(c) => c,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let reply = redis::cmd("SENTINEL")
            .arg("GET-MASTER-ADDR-BY-NAME")
            .arg(&opts.master_name)
            .query_async::<Option<(String, u16)>>(&mut con)
            .await;
        match reply {
            Ok(Some((host, port))) => return Ok(join_host_port(&host, port)),
            Ok(None) => errors.push(format!("{} does not monitor a master named '{}'", clean_host_port(s), opts.master_name)),
            Err(e) => errors.push(format!("{}: {}", clean_host_port(s), e)),
        }
    }
    Err(format!("Sentinel could not resolve master '{}': {}", opts.master_name, errors.join("; ")))
}

/// A freshly opened connection, before it is registered.
pub struct Opened {
    pub connection: RedisConnection,
    pub mode: String,
    pub master_nodes: Vec<String>,
    pub seed_hosts: Vec<String>,
    pub link: Link,
    pub db: i64,
    pub options: ConnectOptions,
}

/// Open a connection with every option applied (TLS, SSH, Sentinel, DB):
/// shared by connect and test-connection.
pub async fn open_connection(url: &str, auth: Auth, opts: ConnectOptions, secrets: ExtraSecrets) -> Result<Opened, String> {
    let urls = split_urls(url);
    if urls.is_empty() {
        return Err("No host provided".to_string());
    }
    let opts = opts.normalized(&urls)?;
    let tls = opts.tls.as_ref().map(TlsMaterial::load).transpose()?;
    let tunnel = match &opts.ssh {
        Some(ssh) => Some(SshTunnel::open(ssh, secrets.ssh).await?),
        None => None,
    };
    let link = Link { auth, tls, db: opts.db, tunnel };
    let seed_hosts: Vec<String> = urls.iter().map(|u| extract_host(u)).collect();
    let standalone = |con, node: String, mode: &str, link: Link, opts: ConnectOptions| Opened {
        connection: RedisConnection::Standalone(con),
        mode: mode.to_string(),
        master_nodes: vec![node],
        seed_hosts: seed_hosts.clone(),
        db: link.db,
        link,
        options: opts,
    };

    if let Some(sentinel) = &opts.sentinel {
        let master = resolve_sentinel_master(&urls, sentinel, secrets.sentinel, &link).await?;
        let mut con = open_multiplexed(&master, &link).await?;
        let role = redis::cmd("INFO").arg("replication").query_async::<String>(&mut con).await.unwrap_or_default();
        if role.lines().any(|l| l.trim() == "role:slave") {
            return Err(format!(
                "Sentinel reported {} as master of '{}' but it is a replica (failover in progress?). Try again.",
                master, sentinel.master_name
            ));
        }
        let opts = opts.clone();
        return Ok(standalone(con, master, "sentinel", link, opts));
    }

    if link.tunnel.is_some() {
        let con = open_multiplexed(urls[0], &link).await.map_err(|e| {
            if e.contains("SELECT is not allowed in cluster mode") { CLUSTER_OVER_SSH.to_string() } else { e }
        })?;
        if is_cluster_node(&con).await {
            return Err(CLUSTER_OVER_SSH.to_string());
        }
        return Ok(standalone(con, urls[0].to_string(), "standalone", link, opts));
    }

    let cluster = |con: ClusterConnection, masters: Vec<String>, link: Link, opts: ConnectOptions| Opened {
        connection: cluster_conn(con),
        mode: "cluster".to_string(),
        master_nodes: masters,
        seed_hosts: seed_hosts.clone(),
        db: 0,
        link: Link { db: 0, ..link },
        options: opts,
    };

    if urls.len() > 1 {
        match open_cluster(&urls, &link, 3).await {
            Ok(mut con) => {
                let masters = discover_cluster_masters(&mut con, &urls).await;
                Ok(cluster(con, masters, link, opts))
            }
            Err(cluster_err) => match open_multiplexed(urls[0], &link).await {
                Ok(con) => Ok(standalone(con, urls[0].to_string(), "standalone", link, opts)),
                // The server answered but wants a password: that is the real problem.
                Err(e) if e.contains("NOAUTH") => Err(e),
                Err(_) => Err(format!("{} (standalone fallback also failed)", cluster_err)),
            },
        }
    } else {
        match open_multiplexed(urls[0], &link).await {
            Ok(con) => {
                // A single seed may still point at a cluster node: detect it so
                // that MOVED redirections are handled transparently.
                if is_cluster_node(&con).await {
                    match open_cluster(&urls, &link, 3).await {
                        Ok(mut cl) => {
                            let masters = discover_cluster_masters(&mut cl, &urls).await;
                            Ok(cluster(cl, masters, link, opts))
                        }
                        Err(_) => Ok(standalone(con, urls[0].to_string(), "standalone", link, opts)),
                    }
                } else {
                    Ok(standalone(con, urls[0].to_string(), "standalone", link, opts))
                }
            }
            // A cluster node refuses SELECT n (n > 0); cluster mode then uses DB 0.
            Err(standalone_err) => match open_cluster(&urls, &link, 1).await {
                Ok(mut con) => {
                    let masters = discover_cluster_masters(&mut con, &urls).await;
                    Ok(cluster(con, masters, link, opts))
                }
                Err(_) => Err(standalone_err),
            },
        }
    }
}

impl RedisState {
    pub fn new() -> Self {
        Self {
            connections: Arc::new(Mutex::new(HashMap::new())),
            active_id: Arc::new(Mutex::new(None)),
        }
    }

    /// Opens (or re-opens, if `id` already exists) a plain connection and makes it active.
    /// Kept for callers without options (tests).
    #[allow(dead_code)]
    pub async fn connect(&self, id: &str, name: &str, url: &str, auth: Auth) -> Result<String, String> {
        self.connect_with_options(id, name, url, auth, ConnectOptions::default(), ExtraSecrets::default())
            .await
    }

    /// Opens (or re-opens, if `id` already exists) a connection with TLS / SSH /
    /// Sentinel / DB / read-only options. Re-opening drops the previous entry,
    /// which tears down its SSH tunnel.
    pub async fn connect_with_options(
        &self,
        id: &str,
        name: &str,
        url: &str,
        auth: Auth,
        opts: ConnectOptions,
        secrets: ExtraSecrets,
    ) -> Result<String, String> {
        let opened = open_connection(url, auth, opts, secrets).await?;
        let mode = opened.mode.clone();
        let entry = ConnectionEntry {
            connection: opened.connection,
            url: url.to_string(),
            mode: opened.mode,
            name: name.to_string(),
            master_nodes: opened.master_nodes,
            seed_hosts: opened.seed_hosts,
            read_only: opened.options.read_only,
            db: opened.db,
            link: opened.link,
            options: opened.options,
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

    /// Switch an open standalone / sentinel connection to another database
    /// (re-opens the node connection through the same TLS / SSH link).
    pub async fn select_db(&self, id: &str, db: i64) -> Result<(), String> {
        if !(0..=MAX_DB).contains(&db) {
            return Err(format!("Database index must be between 0 and {}", MAX_DB));
        }
        let entry = self
            .connections
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| "Connection not found".to_string())?;
        if matches!(entry.connection, RedisConnection::Cluster { .. }) {
            return Err("Redis Cluster only has database 0".to_string());
        }
        let node = entry.master_nodes.first().cloned().unwrap_or_else(|| entry.url.clone());
        let link = Link { db, ..entry.link.clone() };
        let con = open_multiplexed(&node, &link).await?;
        let mut conns = self.connections.lock().await;
        let e = conns.get_mut(id).ok_or_else(|| "Connection was closed".to_string())?;
        e.connection = RedisConnection::Standalone(con);
        e.db = db;
        e.link = link;
        e.options.db = db;
        Ok(())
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

    /// Guard for raw commands (CLI). Refuses commands that would corrupt the
    /// shared multiplexed connection, and write commands on a read-only
    /// connection. Returns the connection the command must run on (the one
    /// that was checked, so a concurrent switch of the active connection
    /// cannot send it elsewhere).
    pub async fn ensure_command_allowed(&self, args: &[Vec<u8>]) -> Result<RedisConnection, String> {
        let entry = self.get_active_entry().await?;
        let name = args.first().map(|a| String::from_utf8_lossy(a).to_uppercase()).unwrap_or_default();
        if let Some(why) = connection_state_command(args) {
            return Err(format!("{} cannot be used in the console: {}", name, why));
        }
        if entry.read_only && (is_write_command(args) || server_says_write(&entry.connection, args).await) {
            return Err(format!("{} ({} is a write command)", READ_ONLY_ERROR, name));
        }
        Ok(entry.connection)
    }

    pub async fn set_read_only(&self, id: &str, read_only: bool) -> Result<(), String> {
        let mut conns = self.connections.lock().await;
        let entry = conns.get_mut(id).ok_or_else(|| "Connection not found".to_string())?;
        entry.read_only = read_only;
        entry.options.read_only = read_only;
        Ok(())
    }

    /// Direct connections to every master (needed for SCAN / DBSIZE / INFO,
    /// which are per-node in a cluster). Cached after the first call.
    pub async fn get_master_connections(&self) -> Result<Vec<(String, MultiplexedConnection)>, String> {
        let entry = self.get_active_entry().await?;
        match &entry.connection {
            // The node actually in use (the resolved master for a sentinel connection).
            RedisConnection::Standalone(con) => {
                let node = entry.master_nodes.first().cloned().unwrap_or_else(|| entry.url.clone());
                Ok(vec![(node, con.clone())])
            }
            RedisConnection::Cluster { masters, .. } => {
                let mut guard = masters.lock().await;
                if !guard.is_empty() {
                    return Ok(guard.clone());
                }

                let connect_all = |nodes: Vec<String>| {
                    let seeds = entry.seed_hosts.clone();
                    let link = entry.link.clone();
                    futures::future::join_all(nodes.into_iter().map(move |n| {
                        let seeds = seeds.clone();
                        let link = link.clone();
                        async move { connect_master_node(&n, &seeds, &link).await.ok().map(|c| (n, c)) }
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

    /// Every open connection with whether it is the active one.
    pub async fn list_entries(&self) -> Vec<(String, ConnectionEntry, bool)> {
        let conns = self.connections.lock().await;
        let active = self.active_id.lock().await.clone().unwrap_or_default();
        conns.iter().map(|(id, e)| (id.clone(), e.clone(), *id == active)).collect()
    }
}

fn cluster_conn(cluster: ClusterConnection) -> RedisConnection {
    RedisConnection::Cluster {
        cluster,
        masters: Arc::new(Mutex::new(Vec::new())),
    }
}

pub fn extract_host(host_port: &str) -> String {
    match split_host_port(host_port) {
        Ok((host, _)) => host,
        Err(_) => clean_host_port(host_port),
    }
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
    link: &Link,
) -> Result<MultiplexedConnection, String> {
    let link = Link { db: 0, ..link.clone() };
    if let Ok(con) = open_multiplexed(node_addr, &link).await {
        return Ok(con);
    }
    // Announced address unreachable (Docker / NAT): try the announced port on the seed hosts.
    if let Some((_, port)) = node_addr.rsplit_once(':') {
        for host in seed_hosts {
            let alt = join_host_port(host, port.parse().unwrap_or(6379));
            if alt != node_addr {
                if let Ok(con) = open_multiplexed(&alt, &link).await {
                    return Ok(con);
                }
            }
        }
    }
    Err(format!("Failed to connect to cluster master node: {}", node_addr))
}

/// Opens the connection exactly as `connect` would (all options), then
/// returns the round-trip latency of PING in milliseconds.
pub async fn test_redis_connection(url: &str, auth: Auth, opts: ConnectOptions, secrets: ExtraSecrets) -> Result<u64, String> {
    let opened = open_connection(url, auth, opts, secrets).await?;
    let start = std::time::Instant::now();
    opened
        .connection
        .query::<String>(&redis::cmd("PING"))
        .await
        .map_err(|e| format!("PING failed: {}", e))?;
    Ok(start.elapsed().as_millis() as u64)
}

/// Parse `INFO keyspace` → (db, keys) pairs.
pub fn parse_keyspace(info: &str) -> Vec<(i64, u64)> {
    info.lines()
        .filter_map(|line| {
            let (db, rest) = line.trim().strip_prefix("db")?.split_once(':')?;
            let db = db.parse::<i64>().ok()?;
            let keys = rest.split(',').find_map(|kv| kv.strip_prefix("keys="))?.parse::<u64>().ok()?;
            Some((db, keys))
        })
        .collect()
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
        | "SLAVEOF" | "FAILOVER" | "MULTI" | "EXEC" | "PUBLISH" | "SPUBLISH" | "MODULE"
        // Redis 8.x: vector sets, DELEX / MSETEX, stream XACKDEL / XDELEX / XCFGSET
        | "VADD" | "VREM" | "VSETATTR" | "DELEX" | "MSETEX" | "XACKDEL" | "XDELEX" | "XCFGSET" => true,
        "LATENCY" => sub == "RESET",
        "SLOWLOG" => sub == "RESET",
        _ => {
            // Module commands (JSON.SET, TS.ADD, BF.ADD, FT.DROPINDEX…): guess from the verb.
            if let Some((_, verb)) = name.split_once('.') {
                const W: [&str; 22] = [
                    "SET", "DEL", "ADD", "INCR", "DECR", "MULT", "MERGE", "CLEAR", "TOGGLE", "APPEND", "POP", "INSERT",
                    "CREATE", "DROP", "ALTER", "RESERVE", "FORGET", "ARRTRIM", "RESET", "LOADCHUNK", "UPDATE", "RESTORE",
                ];
                // FT.CONFIG SET and friends.
                (verb == "CONFIG" && sub != "GET") || W.iter().any(|w| verb.contains(w))
            } else {
                false
            }
        }
    }
}

/// Commands that change the state of the connection itself. The console shares
/// one multiplexed connection with the rest of the app, so these would silently
/// affect every other request (wrong database, queued or lost replies, pushed
/// messages) and are refused there. Returns why.
pub fn connection_state_command(args: &[Vec<u8>]) -> Option<&'static str> {
    let first = args.first()?;
    let name = String::from_utf8_lossy(first).to_uppercase();
    let sub = args.get(1).map(|a| String::from_utf8_lossy(a).to_uppercase()).unwrap_or_default();
    match name.as_str() {
        "SELECT" => Some("use the database switcher instead (the console shares the app's connection)"),
        "MULTI" | "EXEC" | "DISCARD" | "WATCH" | "UNWATCH" => {
            Some("transactions need a dedicated connection; the console shares the app's connection")
        }
        "SUBSCRIBE" | "PSUBSCRIBE" | "SSUBSCRIBE" | "UNSUBSCRIBE" | "PUNSUBSCRIBE" | "SUNSUBSCRIBE" | "MONITOR"
        | "SYNC" | "PSYNC" => Some("it streams replies and would block the app's connection"),
        "RESET" | "HELLO" | "AUTH" | "QUIT" => Some("it would change or close the connection the app uses"),
        "CLIENT" if sub == "REPLY" => Some("it would make the app's connection lose replies"),
        _ => None,
    }
}

/// `COMMAND INFO` reply → the command's flags (None when the server does not know it).
fn command_flags(v: &redis::Value) -> Option<Vec<String>> {
    use redis::Value as V;
    let entry = match v {
        V::Array(items) | V::Set(items) => items.first()?,
        _ => return None,
    };
    let (V::Array(doc) | V::Set(doc)) = entry else { return None };
    let (V::Array(flags) | V::Set(flags)) = doc.get(2)? else { return None };
    Some(
        flags
            .iter()
            .filter_map(|f| match f {
                V::SimpleString(s) => Some(s.to_lowercase()),
                V::BulkString(b) => Some(String::from_utf8_lossy(b).to_lowercase()),
                _ => None,
            })
            .collect(),
    )
}

/// Asks the server whether a command writes (`COMMAND INFO` flags), so module
/// commands and commands newer than [`is_write_command`]'s list are caught too.
/// The subcommand form (`config|set`) is checked first. When COMMAND is not
/// available, the static list alone decides.
async fn server_says_write(conn: &RedisConnection, args: &[Vec<u8>]) -> bool {
    let Some(first) = args.first() else { return false };
    let name = String::from_utf8_lossy(first).to_lowercase();
    // Flagged "write" by the server because of an optional STORE argument:
    // `is_write_command` already looks at the arguments.
    if matches!(name.as_str(), "sort" | "georadius" | "georadiusbymember") {
        return false;
    }
    let mut names = Vec::with_capacity(2);
    if let Some(sub) = args.get(1) {
        names.push(format!("{}|{}", name, String::from_utf8_lossy(sub).to_lowercase()));
    }
    names.push(name);
    for n in names {
        match conn.query::<redis::Value>(redis::cmd("COMMAND").arg("INFO").arg(&n)).await {
            Ok(v) => {
                if let Some(flags) = command_flags(&v) {
                    return flags.iter().any(|f| f == "write");
                }
            }
            Err(_) => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_write_commands() {
        let c = |s: &str| s.split(' ').map(|x| x.as_bytes().to_vec()).collect::<Vec<_>>();
        for w in ["SET a b", "del a", "CONFIG SET maxmemory 1", "EVAL x 0", "SORT k STORE d", "JSON.SET k $ 1", "FLUSHALL", "XGROUP CREATE s g $", "SLOWLOG RESET",
            // missed before: Redis 8 core commands and module writes whose verb was not in the list
            "VADD v VALUES 1 1 a", "vrem v a", "VSETATTR v a {}", "DELEX k", "MSETEX 1 k v EX 10", "XACKDEL s g ids 1 1-0", "XDELEX s ids 1 1-0", "XCFGSET s IDMP-DURATION 1",
            "JSON.NUMMULTBY k $ 2", "JSON.FORGET k", "JSON.ARRTRIM k $ 0 1", "TS.DECRBY k 1", "TDIGEST.RESET k", "FT.ALIASUPDATE a i", "FT.SYNUPDATE i g t", "BF.LOADCHUNK k 1 x", "FT.CONFIG SET TIMEOUT 1"] {
            assert!(is_write_command(&c(w)), "{} should be a write", w);
        }
        for r in ["GET a", "HGETALL h", "CONFIG GET *", "CLIENT LIST", "SORT k LIMIT 0 10", "JSON.GET k", "INFO", "SCAN 0", "SLOWLOG GET 10", "OBJECT ENCODING k", "XINFO STREAM s", "EVAL_RO x 0", "MEMORY USAGE k", "FT.CONFIG GET *", "TDIGEST.TRIMMED_MEAN k 0 1", "FT.SEARCH i *", "JSON.GET k", "TS.RANGE k - +"] {
            assert!(!is_write_command(&c(r)), "{} should be read-only", r);
        }
    }

    #[test]
    fn refuses_connection_state_commands_in_console() {
        let c = |s: &str| s.split(' ').map(|x| x.as_bytes().to_vec()).collect::<Vec<_>>();
        for bad in ["SELECT 3", "select 0", "MULTI", "exec", "WATCH k", "SUBSCRIBE ch", "monitor", "RESET", "HELLO 3", "AUTH u p", "QUIT", "CLIENT REPLY OFF"] {
            assert!(connection_state_command(&c(bad)).is_some(), "{} should be refused", bad);
        }
        for ok in ["GET a", "CLIENT LIST", "CLIENT SETNAME x", "INFO", "SWAPDB 0 1", "PUBLISH ch m"] {
            assert!(connection_state_command(&c(ok)).is_none(), "{} should be allowed", ok);
        }
        use redis::Value as V;
        let ss = |s: &str| V::SimpleString(s.into());
        let info = V::Array(vec![V::Array(vec![V::BulkString(b"vadd".to_vec()), V::Int(-5), V::Array(vec![ss("write"), ss("denyoom"), ss("module")])])]);
        assert_eq!(command_flags(&info).unwrap(), vec!["write", "denyoom", "module"]);
        assert!(command_flags(&V::Array(vec![V::Nil])).is_none());
    }

    #[test]
    fn parses_addresses() {
        let p = |s: &str| split_host_port(s).unwrap();
        assert_eq!(p("127.0.0.1:6379"), ("127.0.0.1".into(), 6379));
        assert_eq!(p("redis://old:creds@h.example:7000"), ("h.example".into(), 7000));
        assert_eq!(p("rediss://h:6380/2"), ("h".into(), 6380));
        assert_eq!(p("cache.local"), ("cache.local".into(), 6379));
        assert_eq!(p("[::1]:6390"), ("::1".into(), 6390));
        assert_eq!(p("::1"), ("::1".into(), 6379));
        assert!(split_host_port("h:notaport").is_err());
        assert!(split_host_port("").is_err());
        assert_eq!(extract_host("redis://h.example:7000"), "h.example");
        assert_eq!(join_host_port("::1", 6379), "[::1]:6379");
        assert_eq!(join_host_port("10.0.0.5", 6379), "10.0.0.5:6379");
    }

    #[test]
    fn builds_node_info() {
        let link = Link { auth: Auth::new(Some("app".into()), Some("p@ss:w/rd".into())), db: 3, ..Default::default() };
        let info = node_info("redis://old:creds@h:1", &link, None, link.db).unwrap();
        assert!(matches!(&info.addr, ConnectionAddr::Tcp(h, 1) if h == "h"));
        assert_eq!(info.redis.db, 3);
        assert_eq!(info.redis.username.as_deref(), Some("app"));
        assert_eq!(info.redis.password.as_deref(), Some("p@ss:w/rd"));

        let tls = Link { tls: Some(TlsMaterial { insecure: true, certs: None }), ..Default::default() };
        let via: SocketAddr = "127.0.0.1:55001".parse().unwrap();
        let info = node_info("10.1.2.3:6379", &tls, Some(via), 0).unwrap();
        assert!(matches!(&info.addr, ConnectionAddr::TcpTls { host, port: 55001, insecure: true, .. } if host == "127.0.0.1"));
        assert!(Auth::new(Some(String::new()), Some(String::new())).password.is_none());
    }

    #[test]
    fn parses_keyspace() {
        let info = "# Keyspace\r\ndb0:keys=12,expires=1,avg_ttl=0\r\ndb3:keys=4,expires=0,avg_ttl=0,subexpiry=0\r\n";
        assert_eq!(parse_keyspace(info), vec![(0, 12), (3, 4)]);
        assert!(parse_keyspace("# Keyspace\r\n").is_empty());
    }

    // ─── Integration tests (skipped unless the env var points at a disposable server) ───

    fn it_env(name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|v| !v.is_empty())
    }

    use crate::test_support::it_known_hosts;

    async fn ping(opened: &Opened) -> String {
        opened.connection.query::<String>(&redis::cmd("PING")).await.unwrap()
    }

    /// RM_IT_TLS=127.0.0.1:port (redis --tls-port, cert for 127.0.0.1), RM_IT_TLS_DIR=dir with ca.crt, client.crt, client.key.
    /// Optional RM_IT_TLS_MTLS=127.0.0.1:port of a server with tls-auth-clients yes.
    #[tokio::test]
    async fn integration_tls() {
        use crate::conn_options::TlsOptions;
        let (Some(addr), Some(dir)) = (it_env("RM_IT_TLS"), it_env("RM_IT_TLS_DIR")) else { return };
        let f = |n: &str| Some(format!("{}/{}", dir, n));
        let opts = |tls: TlsOptions| ConnectOptions { tls: Some(tls), ..Default::default() };

        // Trusted via our CA file.
        let o = open_connection(&addr, Auth::default(), opts(TlsOptions { ca_file: f("ca.crt"), ..Default::default() }), ExtraSecrets::default()).await.unwrap();
        assert_eq!(ping(&o).await, "PONG");
        assert_eq!(o.mode, "standalone");
        // rediss:// alone uses the system store: self-signed CA must be rejected.
        let err = open_connection(&format!("rediss://{}", addr), Auth::default(), ConnectOptions::default(), ExtraSecrets::default()).await.err().unwrap();
        assert!(err.to_lowercase().contains("certificate") || err.to_lowercase().contains("unknownissuer"), "{}", err);
        // ...unless verification is skipped.
        let o = open_connection(&format!("rediss://{}", addr), Auth::default(), opts(TlsOptions { skip_verify: true, ..Default::default() }), ExtraSecrets::default()).await.unwrap();
        assert_eq!(ping(&o).await, "PONG");
        // Plain TCP against a TLS port fails.
        assert!(open_connection(&addr, Auth::default(), ConnectOptions::default(), ExtraSecrets::default()).await.is_err());
        // DB selection over TLS.
        let o = open_connection(&addr, Auth::default(), ConnectOptions { db: 5, ..opts(TlsOptions { ca_file: f("ca.crt"), ..Default::default() }) }, ExtraSecrets::default()).await.unwrap();
        o.connection.query::<()>(&redis::cmd("SET").arg("rm:it:db").arg("5")).await.unwrap();
        let ks: String = o.connection.query(&redis::cmd("INFO").arg("keyspace")).await.unwrap();
        assert!(parse_keyspace(&ks).iter().any(|(db, _)| *db == 5), "{}", ks);

        if let Some(mtls) = it_env("RM_IT_TLS_MTLS") {
            let no_cert = open_connection(&mtls, Auth::default(), opts(TlsOptions { ca_file: f("ca.crt"), ..Default::default() }), ExtraSecrets::default()).await;
            assert!(no_cert.is_err(), "server requires a client cert");
            let with_cert = TlsOptions { ca_file: f("ca.crt"), cert_file: f("client.crt"), key_file: f("client.key"), ..Default::default() };
            let o = open_connection(&mtls, Auth::default(), opts(with_cert), ExtraSecrets::default()).await.unwrap();
            assert_eq!(ping(&o).await, "PONG");
        }
    }

    /// RM_IT_SSH=127.0.0.1:port of an sshd; RM_IT_SSH_TARGET=redis host:port as seen from the sshd;
    /// RM_IT_SSH_USER / RM_IT_SSH_PASSWORD; optional RM_IT_SSH_KEY=private key file for the same user.
    #[tokio::test]
    async fn integration_ssh() {
        use crate::conn_options::SshOptions;
        let (Some(ssh), Some(target), Some(user), Some(pw)) =
            (it_env("RM_IT_SSH"), it_env("RM_IT_SSH_TARGET"), it_env("RM_IT_SSH_USER"), it_env("RM_IT_SSH_PASSWORD"))
        else {
            return;
        };
        let _serial = crate::test_support::SSH_HOST_KEYS_LOCK.lock().await;
        let known = it_known_hosts();
        let (host, port) = split_host_port(&ssh).unwrap();
        let id = crate::ssh_tunnel::host_id(&host, port);
        let _ = crate::ssh_tunnel::forget_host_key(&known, &id);
        let ssh_opts = |key: Option<String>| ConnectOptions {
            ssh: Some(SshOptions { host: host.clone(), port, username: user.clone(), private_key_path: key }),
            ..Default::default()
        };
        let secrets = |s: &str| ExtraSecrets { ssh: Some(s.to_string()), sentinel: None };

        // Password auth; first use stores the host key.
        let o = open_connection(&target, Auth::default(), ssh_opts(None), secrets(&pw)).await.unwrap();
        assert_eq!(ping(&o).await, "PONG");
        assert!(std::fs::read_to_string(&known).unwrap().contains(&format!("\"{}\": \"SHA256:", id)));
        // Bulk traffic through the forward (several sockets, large values).
        let big = "x".repeat(512 * 1024);
        o.connection.query::<()>(&redis::cmd("SET").arg("rm:it:ssh").arg(&big)).await.unwrap();
        let back: String = o.connection.query(&redis::cmd("GET").arg("rm:it:ssh")).await.unwrap();
        assert_eq!(back.len(), big.len());
        let tunnel = o.link.tunnel.clone().unwrap();
        let local = tunnel.forward(&split_host_port(&target).unwrap().0, split_host_port(&target).unwrap().1).await.unwrap();
        drop(o);
        drop(tunnel);
        tokio::time::sleep(Duration::from_millis(200)).await;
        // The tunnel is gone with the connection.
        let after = tokio::time::timeout(Duration::from_secs(2), tokio::net::TcpStream::connect(local)).await;
        assert!(!matches!(after, Ok(Ok(_))), "local forward should be closed after drop");

        // Wrong password.
        let err = open_connection(&target, Auth::default(), ssh_opts(None), secrets("wrong")).await.err().unwrap();
        assert!(err.contains("authentication failed"), "{}", err);
        // Key auth.
        if let Some(key) = it_env("RM_IT_SSH_KEY") {
            let o = open_connection(&target, Auth::default(), ssh_opts(Some(key)), ExtraSecrets::default()).await.unwrap();
            assert_eq!(ping(&o).await, "PONG");
        }
        // Encrypted RSA key (rsa-sha2 negotiation + passphrase).
        if let (Some(key), Some(pass)) = (it_env("RM_IT_SSH_RSA_KEY"), it_env("RM_IT_SSH_RSA_PASS")) {
            let err = open_connection(&target, Auth::default(), ssh_opts(Some(key.clone())), ExtraSecrets::default()).await.err().unwrap();
            assert!(err.contains("passphrase"), "{}", err);
            let o = open_connection(&target, Auth::default(), ssh_opts(Some(key)), secrets(&pass)).await.unwrap();
            assert_eq!(ping(&o).await, "PONG");
        }
        // Unreachable target behind the tunnel → clear error.
        let err = open_connection("127.0.0.1:1", Auth::default(), ssh_opts(None), secrets(&pw)).await.err().unwrap();
        assert!(err.contains("could not reach"), "{}", err);
        // Changed host key is refused.
        crate::ssh_tunnel::pin_host_key_for_test(&known, &id, "SHA256:not-the-real-key");
        let err = open_connection(&target, Auth::default(), ssh_opts(None), secrets(&pw)).await.err().unwrap();
        assert!(err.contains("CHANGED"), "{}", err);
        assert!(crate::ssh_tunnel::forget_host_key(&known, &id).unwrap());
        assert!(open_connection(&target, Auth::default(), ssh_opts(None), secrets(&pw)).await.is_ok());

        // TLS behind the tunnel: the certificate is checked against the Redis host
        // name (not the 127.0.0.1 forward), with mutual TLS too; another name of
        // the same server (not in its certificate) is refused unless skip-verify.
        if let (Some(tls_target), Some(dir)) = (it_env("RM_IT_QA_TLS_VIA_SSH"), it_env("RM_IT_TLS_DIR")) {
            use crate::conn_options::TlsOptions;
            let tls = |skip: bool, client: bool| {
                let mut o = ssh_opts(None);
                o.tls = Some(TlsOptions {
                    skip_verify: skip,
                    ca_file: Some(format!("{}/ca.crt", dir)),
                    cert_file: client.then(|| format!("{}/client.crt", dir)),
                    key_file: client.then(|| format!("{}/client.key", dir)),
                });
                o
            };
            let o = open_connection(&tls_target, Auth::default(), tls(false, false), secrets(&pw)).await.unwrap();
            assert_eq!(ping(&o).await, "PONG");
            assert_eq!(o.connection.query::<String>(&redis::cmd("SELECT").arg(0)).await.unwrap(), "OK");
            // DB selection happens inside our own TLS stream setup.
            let mut db3 = tls(false, false);
            db3.db = 3;
            let o = open_connection(&tls_target, Auth::default(), db3, secrets(&pw)).await.unwrap();
            let info: String = o.connection.query(&redis::cmd("CLIENT").arg("INFO")).await.unwrap();
            assert!(info.contains("db=3"), "{}", info);
            let wrong = tls_target.replace("rm-senior-ssh-tls", "rm-senior-wrong-tls");
            let err = open_connection(&wrong, Auth::default(), tls(false, false), secrets(&pw)).await.err().unwrap();
            assert!(err.contains("TLS handshake failed") && err.contains("rm-senior-wrong-tls"), "{}", err);
            assert!(open_connection(&wrong, Auth::default(), tls(true, false), secrets(&pw)).await.is_ok());
            // Without our CA the system roots do not trust the test CA.
            let mut no_ca = tls(false, false);
            no_ca.tls.as_mut().unwrap().ca_file = None;
            assert!(open_connection(&tls_target, Auth::default(), no_ca, secrets(&pw)).await.is_err());
            if let Some(mtls_target) = it_env("RM_IT_SSH_MTLS_TARGET") {
                assert!(open_connection(&mtls_target, Auth::default(), tls(false, false), secrets(&pw)).await.is_err(), "client cert required");
                let o = open_connection(&mtls_target, Auth::default(), tls(false, true), secrets(&pw)).await.unwrap();
                assert_eq!(ping(&o).await, "PONG");
            }
        }

        // Through the state: the entry keeps the tunnel; select_db reuses it.
        let st = RedisState::new();
        st.connect_with_options("s", "s", &target, Auth::default(), ssh_opts(None), secrets(&pw)).await.unwrap();
        st.select_db("s", 2).await.unwrap();
        let e = st.get_active_entry().await.unwrap();
        assert_eq!(e.db, 2);
        assert_eq!(e.connection.query::<String>(&redis::cmd("PING")).await.unwrap(), "PONG");
        st.disconnect("s").await.unwrap();
        let _ = crate::ssh_tunnel::forget_host_key(&known, &id);
    }

    /// RM_IT_SENTINEL=comma list of sentinels, RM_IT_SENTINEL_MASTER=name, optional RM_IT_SENTINEL_PASSWORD
    /// and RM_IT_SENTINEL_MASTER_PASSWORD. SSH + Sentinel: RM_IT_SENTINEL_SSH=sshd host:port whose
    /// network sees RM_IT_SENTINEL_VIA_SSH (sentinel address), with RM_IT_SSH_USER / RM_IT_SSH_PASSWORD.
    #[tokio::test]
    async fn integration_sentinel() {
        use crate::conn_options::{SentinelOptions, SshOptions};
        let (Some(sentinels), Some(master)) = (it_env("RM_IT_SENTINEL"), it_env("RM_IT_SENTINEL_MASTER")) else { return };
        let auth = || Auth::new(None, it_env("RM_IT_SENTINEL_MASTER_PASSWORD"));
        let opts = |name: &str| ConnectOptions {
            db: 1,
            sentinel: Some(SentinelOptions { master_name: name.into(), username: None }),
            ..Default::default()
        };
        let secrets = || ExtraSecrets { ssh: None, sentinel: it_env("RM_IT_SENTINEL_PASSWORD") };
        let o = open_connection(&sentinels, auth(), opts(&master), secrets()).await.unwrap();
        assert_eq!(o.mode, "sentinel");
        assert_eq!(o.db, 1);
        o.connection.query::<()>(&redis::cmd("SET").arg("rm:it:sentinel").arg("1")).await.unwrap();
        let err = open_connection(&sentinels, auth(), opts("no-such-master"), secrets()).await.err().unwrap();
        assert!(err.contains("no-such-master"), "{}", err);
        if it_env("RM_IT_SENTINEL_PASSWORD").is_some() {
            let err = open_connection(&sentinels, auth(), opts(&master), ExtraSecrets::default()).await.err().unwrap();
            assert!(err.to_uppercase().contains("AUTH"), "{}", err);
        }
        // Master password missing: connect / test fail at once with a clear message
        // (the socket opens fine; without the PING every later request said NOAUTH).
        if it_env("RM_IT_SENTINEL_MASTER_PASSWORD").is_some() {
            let err = open_connection(&sentinels, Auth::default(), opts(&master), secrets()).await.err().unwrap();
            assert!(err.contains("requires authentication (NOAUTH): enter the password"), "{}", err);
            // The master itself (as announced by the senior env's sentinel).
            let direct = "127.0.0.1:6411";
            let err = test_redis_connection(direct, Auth::default(), ConnectOptions::default(), ExtraSecrets::default()).await.err().unwrap();
            assert!(err.contains("NOAUTH"), "{}", err);
            let err = open_connection(direct, Auth::new(None, Some("wrong".into())), ConnectOptions::default(), ExtraSecrets::default()).await.err().unwrap();
            assert!(err.contains("WRONGPASS") || err.to_lowercase().contains("auth"), "{}", err);
        }
        // A first sentinel that is down is skipped.
        let with_dead = format!("127.0.0.1:1,{}", sentinels);
        assert!(open_connection(&with_dead, auth(), opts(&master), secrets()).await.is_ok());

        // Through the state: select_db stays on the resolved master.
        let st = RedisState::new();
        st.connect_with_options("s", "s", &sentinels, auth(), opts(&master), secrets()).await.unwrap();
        st.select_db("s", 4).await.unwrap();
        let e = st.get_active_entry().await.unwrap();
        assert_eq!((e.db, e.mode.as_str()), (4, "sentinel"));
        e.connection.query::<()>(&redis::cmd("SET").arg("rm:it:db4").arg("1")).await.unwrap();
        let ks: String = e.connection.query(&redis::cmd("INFO").arg("keyspace")).await.unwrap();
        assert!(parse_keyspace(&ks).iter().any(|(db, _)| *db == 4), "{}", ks);

        if let (Some(ssh), Some(via), Some(user), Some(pw)) =
            (it_env("RM_IT_SENTINEL_SSH"), it_env("RM_IT_SENTINEL_VIA_SSH"), it_env("RM_IT_SSH_USER"), it_env("RM_IT_SSH_PASSWORD"))
        {
            let _serial = crate::test_support::SSH_HOST_KEYS_LOCK.lock().await;
            let known = it_known_hosts();
            let (host, port) = split_host_port(&ssh).unwrap();
            let _ = crate::ssh_tunnel::forget_host_key(&known, &crate::ssh_tunnel::host_id(&host, port));
            let mut o = opts(&master);
            o.ssh = Some(SshOptions { host, port, username: user, private_key_path: None });
            let sec = ExtraSecrets { ssh: Some(pw), sentinel: it_env("RM_IT_SENTINEL_PASSWORD") };
            let opened = open_connection(&via, auth(), o, sec).await.unwrap();
            assert_eq!(opened.mode, "sentinel");
            assert!(opened.link.tunnel.is_some());
            assert_eq!(ping(&opened).await, "PONG");
        }
    }

    /// RM_IT_CLUSTER=seed host:port of a cluster (DB fallback, masters, select_db refusal).
    /// Optional RM_IT_TLS_CLUSTER=seed of a TLS cluster + RM_IT_TLS_DIR with ca.crt.
    #[tokio::test]
    async fn integration_cluster() {
        use crate::conn_options::TlsOptions;
        if let Some(seed) = it_env("RM_IT_CLUSTER") {
            let st = RedisState::new();
            // A default DB other than 0 is ignored for a cluster (DB 0 only).
            let opts = ConnectOptions { db: 3, ..Default::default() };
            let mode = st.connect_with_options("c", "c", &seed, Auth::default(), opts, ExtraSecrets::default()).await.unwrap();
            assert_eq!(mode, "cluster");
            let e = st.get_active_entry().await.unwrap();
            assert_eq!(e.db, 0);
            assert_eq!(st.get_master_connections().await.unwrap().len(), 3);
            for i in 0..20 {
                e.connection.query::<()>(&redis::cmd("SET").arg(format!("rm:it:c:{}", i)).arg(i)).await.unwrap();
            }
            assert!(st.select_db("c", 1).await.unwrap_err().contains("database 0"));
        }
        if let (Some(seed), Some(dir)) = (it_env("RM_IT_TLS_CLUSTER"), it_env("RM_IT_TLS_DIR")) {
            let tls = TlsOptions { ca_file: Some(format!("{}/ca.crt", dir)), ..Default::default() };
            let st = RedisState::new();
            let opts = ConnectOptions { tls: Some(tls), ..Default::default() };
            let mode = st.connect_with_options("t", "t", &seed, Auth::default(), opts, ExtraSecrets::default()).await.unwrap();
            assert_eq!(mode, "cluster");
            let e = st.get_active_entry().await.unwrap();
            for i in 0..20 {
                e.connection.query::<()>(&redis::cmd("SET").arg(format!("rm:it:tc:{}", i)).arg(i)).await.unwrap();
            }
            let masters = st.get_master_connections().await.unwrap();
            assert_eq!(masters.len(), 3);
            let mut total = 0u64;
            for (_, mut con) in masters {
                total += redis::cmd("DBSIZE").query_async::<u64>(&mut con).await.unwrap();
            }
            assert!(total >= 20);
            // Insecure mode on a cluster as well.
            let insecure = ConnectOptions { tls: Some(TlsOptions { skip_verify: true, ..Default::default() }), ..Default::default() };
            let o = open_connection(&seed, Auth::default(), insecure, ExtraSecrets::default()).await.unwrap();
            assert_eq!(o.mode, "cluster");
        }
    }
}
