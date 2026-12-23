//! Per-connection options sent by the UI (TLS, SSH tunnel, Sentinel, DB, read-only).
//!
//! Secrets are NOT part of these structs: passwords and passphrases live in the
//! OS keychain (see `secrets.rs`) and are read by the backend at connect time.

use redis::{ClientTlsConfig, TlsCertificates};
use serde::{Deserialize, Serialize};

/// Highest DB index accepted. Redis defaults to 16 databases, but `databases`
/// can be raised in redis.conf; the server rejects an index it does not have.
pub const MAX_DB: i64 = 9999;

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ConnectOptions {
    /// Logical database (standalone / sentinel only; a cluster only has DB 0).
    pub db: i64,
    /// Safe mode: every write is refused by the backend.
    pub read_only: bool,
    /// TLS on when present. A `rediss://` host turns it on with default settings.
    pub tls: Option<TlsOptions>,
    /// Reach Redis through an SSH local forward.
    pub ssh: Option<SshOptions>,
    /// Resolve the master through Redis Sentinel. The host list is then the sentinel list.
    pub sentinel: Option<SentinelOptions>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct TlsOptions {
    /// Accept any server certificate (no chain / hostname check). Insecure.
    pub skip_verify: bool,
    /// PEM file with the CA certificate(s) to trust instead of the system store.
    pub ca_file: Option<String>,
    /// PEM client certificate for mutual TLS (needs `key_file`).
    pub cert_file: Option<String>,
    /// PEM private key for mutual TLS (needs `cert_file`).
    pub key_file: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct SshOptions {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// Private key file; when absent the keychain secret is used as the SSH password.
    /// With a key, the keychain secret (if any) is the key passphrase.
    pub private_key_path: Option<String>,
}

impl Default for SshOptions {
    fn default() -> Self {
        Self { host: String::new(), port: 22, username: String::new(), private_key_path: None }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct SentinelOptions {
    pub master_name: String,
    /// ACL user for the sentinels (the password is in the keychain as `<id>__sentinel`).
    pub username: Option<String>,
}

fn norm(v: &mut Option<String>) {
    if let Some(s) = v {
        let t = s.trim();
        if t.is_empty() {
            *v = None;
        } else if t.len() != s.len() {
            *v = Some(t.to_string());
        }
    }
}

impl ConnectOptions {
    /// Trim fields, apply implied settings and reject inconsistent combinations.
    /// `hosts` is the comma-separated host list from the form.
    pub fn normalized(mut self, hosts: &[&str]) -> Result<Self, String> {
        if !(0..=MAX_DB).contains(&self.db) {
            return Err(format!("Database index must be between 0 and {}", MAX_DB));
        }
        if self.tls.is_none() && hosts.iter().any(|h| h.trim().starts_with("rediss://")) {
            self.tls = Some(TlsOptions::default());
        }
        if let Some(tls) = &mut self.tls {
            norm(&mut tls.ca_file);
            norm(&mut tls.cert_file);
            norm(&mut tls.key_file);
            if tls.cert_file.is_some() != tls.key_file.is_some() {
                return Err("Mutual TLS needs both a client certificate and a private key file".into());
            }
        }
        if let Some(ssh) = &mut self.ssh {
            ssh.host = ssh.host.trim().to_string();
            ssh.username = ssh.username.trim().to_string();
            norm(&mut ssh.private_key_path);
            if ssh.host.is_empty() {
                return Err("SSH host is required".into());
            }
            if ssh.username.is_empty() {
                return Err("SSH user is required".into());
            }
            if ssh.port == 0 {
                ssh.port = 22;
            }
            if self.sentinel.is_none() && hosts.len() > 1 {
                return Err("An SSH tunnel reaches a single Redis node: Redis Cluster over SSH is not supported".into());
            }
        }
        if let Some(s) = &mut self.sentinel {
            s.master_name = s.master_name.trim().to_string();
            norm(&mut s.username);
            if s.master_name.is_empty() {
                return Err("Sentinel master name is required".into());
            }
        }
        Ok(self)
    }
}

/// TLS settings ready to hand to the redis crate (certificate files already read).
#[derive(Clone)]
pub struct TlsMaterial {
    pub insecure: bool,
    pub certs: Option<TlsCertificates>,
}

fn read_file(path: &str, what: &str) -> Result<Vec<u8>, String> {
    let path = expand_home(path);
    let bytes = std::fs::read(&path).map_err(|e| format!("Cannot read {} '{}': {}", what, path, e))?;
    if !String::from_utf8_lossy(&bytes).contains("-----BEGIN") {
        return Err(format!("{} '{}' is not a PEM file", what, path));
    }
    Ok(bytes)
}

impl TlsMaterial {
    pub fn load(opts: &TlsOptions) -> Result<Self, String> {
        let root_cert = opts.ca_file.as_deref().map(|p| read_file(p, "CA certificate")).transpose()?;
        let client_tls = match (&opts.cert_file, &opts.key_file) {
            (Some(c), Some(k)) => Some(ClientTlsConfig {
                client_cert: read_file(c, "client certificate")?,
                client_key: read_file(k, "client key")?,
            }),
            _ => None,
        };
        let certs = if root_cert.is_some() || client_tls.is_some() {
            Some(TlsCertificates { client_tls, root_cert })
        } else {
            None
        };
        Ok(Self { insecure: opts.skip_verify, certs })
    }
}

/// `~/x` → `<home>/x` (paths typed by hand or copied from an ssh config).
pub fn expand_home(path: &str) -> String {
    let p = path.trim();
    if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            return std::path::Path::new(&home).join(rest).to_string_lossy().into_owned();
        }
    }
    p.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_partial_and_legacy_payloads() {
        // Old saved connections send nothing at all.
        let o: ConnectOptions = serde_json::from_str("{}").unwrap();
        assert_eq!(o, ConnectOptions::default());
        let o: ConnectOptions = serde_json::from_str(
            r#"{"db":3,"readOnly":true,"tls":{"skipVerify":true},"ssh":{"host":"bastion","username":"ops"},"sentinel":{"masterName":"mymaster"}}"#,
        )
        .unwrap();
        assert_eq!(o.db, 3);
        assert!(o.read_only);
        assert!(o.tls.as_ref().unwrap().skip_verify);
        assert_eq!(o.ssh.as_ref().unwrap().port, 22);
        assert_eq!(o.sentinel.unwrap().master_name, "mymaster");
    }

    #[test]
    fn normalizes_and_validates() {
        let o = ConnectOptions::default().normalized(&["rediss://h:6380"]).unwrap();
        assert_eq!(o.tls, Some(TlsOptions::default()), "rediss:// implies TLS");
        assert!(ConnectOptions::default().normalized(&["h:6379"]).unwrap().tls.is_none());

        let bad_db = ConnectOptions { db: -1, ..Default::default() };
        assert!(bad_db.normalized(&["h:1"]).is_err());

        let half_mtls = ConnectOptions {
            tls: Some(TlsOptions { cert_file: Some("c.pem".into()), key_file: Some("  ".into()), ..Default::default() }),
            ..Default::default()
        };
        assert!(half_mtls.normalized(&["h:1"]).unwrap_err().contains("both"));

        let ssh = |host: &str, user: &str| ConnectOptions {
            ssh: Some(SshOptions { host: host.into(), username: user.into(), port: 0, private_key_path: Some(" ".into()) }),
            ..Default::default()
        };
        let o = ssh(" bastion ", "ops").normalized(&["10.0.0.5:6379"]).unwrap();
        let s = o.ssh.unwrap();
        assert_eq!((s.host.as_str(), s.port, s.private_key_path), ("bastion", 22, None));
        assert!(ssh("", "ops").normalized(&["h:1"]).is_err());
        assert!(ssh("b", "").normalized(&["h:1"]).is_err());
        assert!(ssh("b", "u").normalized(&["a:1", "b:2"]).unwrap_err().contains("Cluster"));

        let sentinel = ConnectOptions { sentinel: Some(SentinelOptions::default()), ..Default::default() };
        assert!(sentinel.normalized(&["s1:26379"]).is_err());
        // SSH + several sentinels is fine (one forward per sentinel).
        let mut both = ssh("b", "u");
        both.sentinel = Some(SentinelOptions { master_name: "m".into(), username: None });
        assert!(both.normalized(&["s1:26379", "s2:26379"]).is_ok());
    }

    #[test]
    fn loads_tls_material() {
        let dir = std::env::temp_dir().join(format!("rm-tls-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pem = dir.join("ca.pem");
        std::fs::write(&pem, "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n").unwrap();
        let junk = dir.join("junk.txt");
        std::fs::write(&junk, "hello").unwrap();

        let m = TlsMaterial::load(&TlsOptions::default()).unwrap();
        assert!(!m.insecure && m.certs.is_none());
        let m = TlsMaterial::load(&TlsOptions { ca_file: Some(pem.to_string_lossy().into()), skip_verify: true, ..Default::default() }).unwrap();
        assert!(m.insecure && m.certs.unwrap().root_cert.is_some());
        let e = TlsMaterial::load(&TlsOptions { ca_file: Some(junk.to_string_lossy().into()), ..Default::default() }).err().unwrap();
        assert!(e.contains("not a PEM"), "{}", e);
        let e = TlsMaterial::load(&TlsOptions { ca_file: Some(dir.join("missing.pem").to_string_lossy().into()), ..Default::default() }).err().unwrap();
        assert!(e.contains("Cannot read CA certificate"), "{}", e);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn expands_home() {
        assert_eq!(expand_home("/etc/key"), "/etc/key");
        let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap();
        assert!(expand_home("~/.ssh/id_ed25519").starts_with(&home));
    }
}
