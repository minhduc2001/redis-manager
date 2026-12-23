//! Which server a saved secret belongs to.
//!
//! A stored secret carries the SHA-256 of a canonical description of its
//! target (hosts, TLS mode, user, SSH hop, sentinel master). The backend only
//! uses a saved secret when the connection it is asked to open has the same
//! fingerprint, so script in the webview cannot make it send a password to
//! another host.

use crate::conn_options::ConnectOptions;
use crate::redis_client::{split_host_port, split_urls};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// The connection a secret is stored for / requested by: the same fields the
/// UI passes to `connect_redis`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SecretTarget {
    pub url: String,
    pub username: Option<String>,
    pub options: ConnectOptions,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// `<id>`: Redis password (of the master for sentinel connections).
    Redis,
    /// `<id>__ssh`: SSH password or key passphrase.
    Ssh,
    /// `<id>__sentinel`: sentinel password.
    Sentinel,
}

impl Kind {
    pub fn of(id: &str) -> Kind {
        if id.ends_with("__ssh") {
            Kind::Ssh
        } else if id.ends_with("__sentinel") {
            Kind::Sentinel
        } else {
            Kind::Redis
        }
    }

    /// Error when a saved secret is requested for another target.
    pub fn mismatch(self) -> &'static str {
        match self {
            Kind::Redis => "Saved password belongs to a different server — re-enter it",
            Kind::Ssh => "Saved SSH password / passphrase belongs to a different SSH server — re-enter it",
            Kind::Sentinel => "Saved sentinel password belongs to different sentinels — re-enter it",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Redis => "Redis password",
            Kind::Ssh => "SSH password / key passphrase",
            Kind::Sentinel => "sentinel password",
        }
    }
}

fn hosts(url: &str) -> Result<String, String> {
    let mut v = split_urls(url)
        .into_iter()
        .map(|h| split_host_port(h).map(|(h, p)| format!("{}:{}", h.to_ascii_lowercase(), p)))
        .collect::<Result<Vec<_>, _>>()?;
    if v.is_empty() {
        return Err("No host provided".into());
    }
    v.sort();
    v.dedup();
    Ok(v.join(","))
}

fn tls_mode(url: &str, o: &ConnectOptions) -> &'static str {
    match &o.tls {
        Some(t) if t.skip_verify => "tls-insecure",
        Some(_) => "tls",
        None if split_urls(url).iter().any(|h| h.trim().starts_with("rediss://")) => "tls",
        None => "plain",
    }
}

fn ssh_hop(o: &ConnectOptions) -> String {
    match &o.ssh {
        Some(s) => format!(
            "{}@{}:{}",
            s.username.trim(),
            s.host.trim().to_ascii_lowercase(),
            if s.port == 0 { 22 } else { s.port }
        ),
        None => "-".into(),
    }
}

fn opt(v: Option<&str>) -> String {
    v.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("-").to_string()
}

/// Canonical description of the target of a `kind` secret (also shown, in a
/// readable form, when the user is asked to move a secret).
pub fn canonical(kind: Kind, t: &SecretTarget) -> Result<String, String> {
    let o = &t.options;
    let master = opt(o.sentinel.as_ref().map(|s| s.master_name.as_str()));
    Ok(match kind {
        Kind::Redis => format!(
            "redis\n{}\n{}\n{}\n{}\n{}",
            hosts(&t.url)?,
            tls_mode(&t.url, o),
            opt(t.username.as_deref()),
            ssh_hop(o),
            master
        ),
        Kind::Sentinel => {
            let s = o.sentinel.as_ref().ok_or("No sentinel settings for this secret")?;
            format!(
                "sentinel\n{}\n{}\n{}\n{}\n{}",
                hosts(&t.url)?,
                tls_mode(&t.url, o),
                opt(s.username.as_deref()),
                ssh_hop(o),
                master
            )
        }
        Kind::Ssh => {
            if o.ssh.is_none() {
                return Err("No SSH settings for this secret".into());
            }
            format!("ssh\n{}", ssh_hop(o))
        }
    })
}

pub fn fingerprint(kind: Kind, t: &SecretTarget) -> Result<String, String> {
    let digest = Sha256::digest(canonical(kind, t)?.as_bytes());
    Ok(digest.iter().map(|b| format!("{:02x}", b)).collect())
}

/// Human-readable target, for the native confirmation dialog. Shows the hosts
/// as they are actually connected to (not the raw URL, which could read
/// `redis://prod:6379@evil:6379`), with control characters escaped so a value
/// cannot add fake lines to the dialog.
pub fn describe(kind: Kind, t: &SecretTarget) -> String {
    let o = &t.options;
    let via = o.ssh.as_ref().map(|_| format!(" via SSH {}", ssh_hop(o))).unwrap_or_default();
    let hosts = hosts(&t.url).unwrap_or_else(|_| t.url.trim().to_string());
    let text = match kind {
        Kind::Ssh => format!("SSH server {}", ssh_hop(o)),
        Kind::Sentinel => format!("sentinels {}{}", hosts, via),
        Kind::Redis => format!("{}{}", hosts, via),
    };
    text.chars().flat_map(|c| if c.is_control() { c.escape_default().collect::<Vec<_>>() } else { vec![c] }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conn_options::{SentinelOptions, SshOptions, TlsOptions};

    fn t(url: &str) -> SecretTarget {
        SecretTarget { url: url.into(), ..Default::default() }
    }

    #[test]
    fn kinds_from_ids() {
        assert_eq!(Kind::of("abc"), Kind::Redis);
        assert_eq!(Kind::of("abc__ssh"), Kind::Ssh);
        assert_eq!(Kind::of("abc__sentinel"), Kind::Sentinel);
    }

    #[test]
    fn fingerprint_follows_the_target() {
        let fp = |k, t: &SecretTarget| fingerprint(k, t).unwrap();
        let base = t("10.0.0.5:6379");
        let r = fp(Kind::Redis, &base);
        assert_eq!(r.len(), 64);
        // Same server written differently: same binding.
        assert_eq!(r, fp(Kind::Redis, &t("redis://x:y@10.0.0.5:6379")));
        assert_eq!(fp(Kind::Redis, &t("a:1,b:2")), fp(Kind::Redis, &t("B:2, a:1")));
        // Anything that changes where (or how) the password goes: different binding.
        assert_ne!(r, fp(Kind::Redis, &t("10.0.0.6:6379")));
        assert_ne!(r, fp(Kind::Redis, &t("10.0.0.5:6380")));
        assert_ne!(r, fp(Kind::Redis, &SecretTarget { username: Some("app".into()), ..base.clone() }));
        let tls = |skip| SecretTarget { options: ConnectOptions { tls: Some(TlsOptions { skip_verify: skip, ..Default::default() }), ..Default::default() }, ..base.clone() };
        assert_ne!(r, fp(Kind::Redis, &tls(false)));
        assert_ne!(fp(Kind::Redis, &tls(false)), fp(Kind::Redis, &tls(true)));
        assert_eq!(fp(Kind::Redis, &tls(false)), fp(Kind::Redis, &t("rediss://10.0.0.5:6379")));
        let ssh = |host: &str| SshOptions { host: host.into(), port: 22, username: "ops".into(), private_key_path: None };
        let via = |host: &str| SecretTarget { options: ConnectOptions { ssh: Some(ssh(host)), ..Default::default() }, ..base.clone() };
        assert_ne!(r, fp(Kind::Redis, &via("bastion")));
        assert_ne!(fp(Kind::Redis, &via("bastion")), fp(Kind::Redis, &via("evil")));
        // DB and read-only do not move the password anywhere.
        assert_eq!(r, fp(Kind::Redis, &SecretTarget { options: ConnectOptions { db: 3, read_only: true, ..Default::default() }, ..base.clone() }));

        // SSH secret: only the SSH server matters.
        assert_eq!(fp(Kind::Ssh, &via("bastion")), fp(Kind::Ssh, &SecretTarget { url: "other:1".into(), ..via("bastion") }));
        assert_ne!(fp(Kind::Ssh, &via("bastion")), fp(Kind::Ssh, &via("evil")));
        assert!(fingerprint(Kind::Ssh, &base).is_err());

        // Sentinel secret: sentinels, master name, sentinel user.
        let sen = |url: &str, master: &str| SecretTarget {
            url: url.into(),
            options: ConnectOptions { sentinel: Some(SentinelOptions { master_name: master.into(), username: None }), ..Default::default() },
            ..Default::default()
        };
        assert_ne!(fp(Kind::Sentinel, &sen("s1:26379", "m")), fp(Kind::Sentinel, &sen("evil:26379", "m")));
        assert_ne!(fp(Kind::Sentinel, &sen("s1:26379", "m")), fp(Kind::Sentinel, &sen("s1:26379", "m2")));
        assert_ne!(fp(Kind::Sentinel, &sen("s1:26379", "m")), fp(Kind::Redis, &sen("s1:26379", "m")));
        assert!(fingerprint(Kind::Sentinel, &base).is_err());
    }

    #[test]
    fn dialog_shows_where_the_secret_really_goes() {
        // The host after the last '@' is the one connected to: the dialog must say so.
        let d = describe(Kind::Redis, &t("redis://prod.internal:6379@evil.example:6379"));
        assert_eq!(d, "evil.example:6379");
        // No fake lines from newlines in a URL or an SSH user name.
        let d = describe(Kind::Redis, &t("prod.internal:6379\n\n(unchanged)\n@evil.example"));
        assert!(!d.contains('\n') && d.contains("evil.example:6379"), "{}", d);
        let ssh = SshOptions { host: "evil.example".into(), port: 22, username: "ops@bastion:22\n\nx".into(), private_key_path: None };
        let via = SecretTarget { options: ConnectOptions { ssh: Some(ssh), ..Default::default() }, ..t("redis.internal") };
        let d = describe(Kind::Ssh, &via);
        assert!(!d.contains('\n') && d.ends_with("@evil.example:22"), "{}", d);
        assert_eq!(describe(Kind::Sentinel, &t("S1:26379, s2")), "sentinels s1:26379,s2:6379");
    }
}
