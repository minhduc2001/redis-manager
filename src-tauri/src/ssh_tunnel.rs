//! SSH local port forwarding (pure Rust, `russh` with the `ring` backend).
//!
//! One `SshTunnel` per open connection. `forward(host, port)` binds
//! 127.0.0.1:0 and, for every accepted socket, opens a `direct-tcpip` channel
//! to `host:port` *as seen from the SSH server* and copies bytes both ways.
//! Dropping the tunnel (disconnect / reconnect) aborts the listeners, every
//! forwarded socket and the SSH session.
//!
//! Host keys: trust on first use. SHA-256 fingerprints are stored per
//! `host:port` in a JSON file in the app config dir; a changed key is refused.

use crate::conn_options::{expand_home, SshOptions};
use russh::client::{self, AuthResult, Handle};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

const SSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

// ─── Known hosts (TOFU) ──────────────────────────────────────────────────────

static KNOWN_HOSTS_PATH: OnceLock<PathBuf> = OnceLock::new();
/// Serialises read-modify-write of the known-hosts file.
static KNOWN_HOSTS_LOCK: StdMutex<()> = StdMutex::new(());

/// Called once at startup with `<app config dir>/ssh_known_hosts.json`.
pub fn set_known_hosts_path(path: PathBuf) {
    let _ = KNOWN_HOSTS_PATH.set(path);
}

pub fn known_hosts_file() -> PathBuf {
    KNOWN_HOSTS_PATH
        .get()
        .cloned()
        .unwrap_or_else(|| std::env::temp_dir().join("redis-manager-ssh_known_hosts.json"))
}

pub fn host_id(host: &str, port: u16) -> String {
    format!("{}:{}", host.trim().to_ascii_lowercase(), port)
}

fn load_known(path: &Path) -> Result<BTreeMap<String, String>, String> {
    match std::fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(BTreeMap::new()),
        Ok(s) => serde_json::from_str(&s)
            .map_err(|e| format!("SSH known-hosts file '{}' is corrupt: {}", path.display(), e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(format!("Cannot read SSH known-hosts file '{}': {}", path.display(), e)),
    }
}

fn save_known(path: &Path, map: &BTreeMap<String, String>) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("Cannot create '{}': {}", dir.display(), e))?;
    }
    let json = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(|e| format!("Cannot write '{}': {}", tmp.display(), e))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("Cannot write '{}': {}", path.display(), e))
}

/// Outcome of checking a presented host key against the store.
#[derive(Debug, PartialEq)]
pub enum HostKeyCheck {
    Known,
    /// First time: the key was stored.
    Learned,
}

/// Trust on first use: store an unknown key, accept a matching one, refuse a changed one.
pub fn check_host_key(path: &Path, id: &str, fingerprint: &str) -> Result<HostKeyCheck, String> {
    let _g = KNOWN_HOSTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load_known(path)?;
    match map.get(id) {
        Some(stored) if stored == fingerprint => Ok(HostKeyCheck::Known),
        Some(stored) => Err(format!(
            "SSH host key for {} has CHANGED (stored {}, server sent {}). This may be a man-in-the-middle attack, \
             so the connection was refused. If the server key was legitimately replaced, use \"Forget host key\" and connect again.",
            id, stored, fingerprint
        )),
        None => {
            map.insert(id.to_string(), fingerprint.to_string());
            save_known(path, &map)?;
            Ok(HostKeyCheck::Learned)
        }
    }
}

/// Remove a stored host key. Returns whether one was stored.
pub fn forget_host_key(path: &Path, id: &str) -> Result<bool, String> {
    let _g = KNOWN_HOSTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load_known(path)?;
    let had = map.remove(id).is_some();
    if had {
        save_known(path, &map)?;
    }
    Ok(had)
}

/// Tests: pin a (fake) fingerprint for a host, under the store lock.
#[cfg(test)]
pub fn pin_host_key_for_test(path: &Path, id: &str, fingerprint: &str) {
    let _g = KNOWN_HOSTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load_known(path).unwrap_or_default();
    map.insert(id.to_string(), fingerprint.to_string());
    save_known(path, &map).unwrap();
}

fn fingerprint(key: &PublicKeyOrCertificate) -> String {
    match key {
        PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256).to_string(),
        PublicKeyOrCertificate::Certificate(cert) => cert.public_key().fingerprint(HashAlg::Sha256).to_string(),
    }
}

// ─── Client handler ──────────────────────────────────────────────────────────

struct HostKeyHandler {
    id: String,
    store: PathBuf,
    /// Why the key was refused (shown instead of russh's generic "unknown key").
    refusal: Arc<StdMutex<Option<String>>>,
}

impl client::Handler for HostKeyHandler {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        match check_host_key(&self.store, &self.id, &fingerprint(key)) {
            Ok(_) => Ok(true),
            Err(msg) => {
                *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                Ok(false)
            }
        }
    }
}

// ─── Tunnel ──────────────────────────────────────────────────────────────────

pub struct SshTunnel {
    handle: Arc<Handle<HostKeyHandler>>,
    /// Local forwards already open, by remote target.
    forwards: tokio::sync::Mutex<HashMap<(String, u16), SocketAddr>>,
    tasks: StdMutex<Vec<JoinHandle<()>>>,
    /// `user@host:port`, for messages.
    pub label: String,
}

impl SshTunnel {
    /// Connect and authenticate. `secret` is the SSH password, or the key
    /// passphrase when `opts.private_key_path` is set.
    pub async fn open(opts: &SshOptions, secret: Option<String>) -> Result<Arc<Self>, String> {
        let label = format!("{}@{}:{}", opts.username, opts.host, opts.port);
        // Load the key first: a wrong passphrase should not cost a network round trip.
        let key = match &opts.private_key_path {
            Some(path) => {
                let path = expand_home(path);
                Some(
                    russh::keys::load_secret_key(&path, secret.as_deref().filter(|s| !s.is_empty())).map_err(|e| match e {
                        russh::keys::Error::KeyIsEncrypted => {
                            format!("SSH: private key '{}' is encrypted: enter its passphrase", path)
                        }
                        e => format!("SSH: cannot load private key '{}': {}", path, e),
                    })?,
                )
            }
            None if secret.as_deref().unwrap_or("").is_empty() => {
                return Err("SSH: enter a password or choose a private key file".into());
            }
            None => None,
        };
        let refusal = Arc::new(StdMutex::new(None));
        let handler = HostKeyHandler {
            id: host_id(&opts.host, opts.port),
            store: known_hosts_file(),
            refusal: refusal.clone(),
        };
        let mut config = client::Config::default();
        config.keepalive_interval = Some(Duration::from_secs(30));
        config.keepalive_max = 3;
        config.nodelay = true;
        let config = Arc::new(config);

        let connecting = client::connect(config, (opts.host.as_str(), opts.port), handler);
        let mut handle = match tokio::time::timeout(SSH_CONNECT_TIMEOUT, connecting).await {
            Err(_) => return Err(format!("SSH: timed out connecting to {}:{}", opts.host, opts.port)),
            Ok(Err(e)) => {
                if let Some(msg) = refusal.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    return Err(msg);
                }
                return Err(format!("SSH: cannot connect to {}:{}: {}", opts.host, opts.port, e));
            }
            Ok(Ok(h)) => h,
        };

        let auth = match key {
            Some(key) => {
                let hash = if key.algorithm().is_rsa() {
                    handle.best_supported_rsa_hash().await.ok().flatten().flatten()
                } else {
                    None
                };
                handle
                    .authenticate_publickey(opts.username.clone(), PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                    .await
            }
            None => handle.authenticate_password(opts.username.clone(), secret.unwrap_or_default()).await,
        }
        .map_err(|e| format!("SSH authentication error for {}: {}", label, e))?;

        if let AuthResult::Failure { .. } = auth {
            return Err(format!("SSH authentication failed for {}", label));
        }

        Ok(Arc::new(Self {
            handle: Arc::new(handle),
            forwards: tokio::sync::Mutex::new(HashMap::new()),
            tasks: StdMutex::new(Vec::new()),
            label,
        }))
    }

    /// Local address that reaches `host:port` through the tunnel (created on first use).
    pub async fn forward(&self, host: &str, port: u16) -> Result<SocketAddr, String> {
        let mut forwards = self.forwards.lock().await;
        if let Some(addr) = forwards.get(&(host.to_string(), port)) {
            return Ok(*addr);
        }
        if self.handle.is_closed() {
            return Err(format!("SSH session {} is closed", self.label));
        }

        // Probe once so an unreachable target gives a clear error instead of a
        // reset socket on the Redis side.
        let probe = tokio::time::timeout(
            SSH_CONNECT_TIMEOUT,
            self.handle.channel_open_direct_tcpip(host, port as u32, "127.0.0.1", 0),
        )
        .await
        .map_err(|_| format!("SSH: timed out opening a channel to {}:{} via {}", host, port, self.label))?
        .map_err(|e| format!("SSH server {} could not reach {}:{}: {}", self.label, host, port, e))?;
        let _ = probe.close().await;

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| format!("Cannot open local tunnel port: {}", e))?;
        let local = listener.local_addr().map_err(|e| e.to_string())?;
        let handle = self.handle.clone();
        let target = host.to_string();
        let task = tokio::spawn(async move {
            // Dropping the JoinSet (when this task is aborted) aborts every copy task.
            let mut conns = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((sock, peer)) = accepted else { continue };
                        let handle = handle.clone();
                        let target = target.clone();
                        conns.spawn(pipe(handle, sock, peer, target, port));
                    }
                    Some(_) = conns.join_next(), if !conns.is_empty() => {}
                }
            }
        });
        self.tasks.lock().unwrap_or_else(|e| e.into_inner()).push(task);
        forwards.insert((host.to_string(), port), local);
        Ok(local)
    }
}

async fn pipe(handle: Arc<Handle<HostKeyHandler>>, mut sock: TcpStream, peer: SocketAddr, host: String, port: u16) {
    let _ = sock.set_nodelay(true);
    let Ok(channel) = handle
        .channel_open_direct_tcpip(host, port as u32, peer.ip().to_string(), peer.port() as u32)
        .await
    else {
        return;
    };
    let mut stream = channel.into_stream();
    let _ = tokio::io::copy_bidirectional(&mut sock, &mut stream).await;
}

impl Drop for SshTunnel {
    fn drop(&mut self) {
        for t in self.tasks.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            t.abort();
        }
        let handle = self.handle.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let _ = handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("rm-known-{}-{}.json", name, std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn trust_on_first_use() {
        let p = tmp("tofu");
        let id = host_id("Bastion.Example", 22);
        assert_eq!(id, "bastion.example:22");
        assert_eq!(check_host_key(&p, &id, "SHA256:aaa").unwrap(), HostKeyCheck::Learned);
        assert_eq!(check_host_key(&p, &id, "SHA256:aaa").unwrap(), HostKeyCheck::Known);
        let err = check_host_key(&p, &id, "SHA256:bbb").unwrap_err();
        assert!(err.contains("CHANGED") && err.contains("SHA256:aaa") && err.contains("SHA256:bbb"), "{}", err);
        // Other ports are other hosts.
        assert_eq!(check_host_key(&p, &host_id("bastion.example", 2222), "SHA256:bbb").unwrap(), HostKeyCheck::Learned);
        assert!(forget_host_key(&p, &id).unwrap());
        assert!(!forget_host_key(&p, &id).unwrap());
        assert_eq!(check_host_key(&p, &id, "SHA256:bbb").unwrap(), HostKeyCheck::Learned);
        let stored: BTreeMap<String, String> = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(stored.len(), 2);
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn corrupt_store_is_an_error_not_a_reset() {
        let p = tmp("corrupt");
        std::fs::write(&p, "{not json").unwrap();
        assert!(check_host_key(&p, "h:22", "SHA256:x").unwrap_err().contains("corrupt"));
        std::fs::remove_file(&p).ok();
    }
}
