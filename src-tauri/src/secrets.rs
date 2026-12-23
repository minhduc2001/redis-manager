//! Connection passwords in the OS credential store
//! (Windows Credential Manager, macOS Keychain, Linux Secret Service).
//!
//! By design there is NO command that returns a stored secret to the webview:
//! the frontend can write, copy, delete or test for a secret, and the backend
//! reads it only when it opens a connection. Script running in the UI can never
//! read a password back out.
//!
//! Each secret is also bound to the server it was saved for (see
//! `secret_binding.rs`): the backend refuses to send it anywhere else, and
//! moving it to a new server needs a native (non-webview) confirmation.

use crate::secret_binding::{self, Kind, SecretTarget};
use keyring::{Entry, Error};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const SERVICE: &str = "com.redis-manager.app";
const MAX_SECRET_BYTES: usize = 1024;
/// Windows limits a credential blob to 2560 bytes, stored as UTF-16 (secret + binding envelope).
const MAX_STORED_UTF16: usize = 1280;

fn validate_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.len() <= 128
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        Err("Invalid connection id".to_string())
    }
}

/// Every keychain call goes through this lock. Windows' credential store is not
/// safe for concurrent use from one process: parallel CredRead / CredWrite /
/// CredDelete calls intermittently answer "not found", so a saved password
/// looked missing (connect failed with NOAUTH) and a deleted one stayed behind.
static KEYCHAIN: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn locked<T>(f: impl FnOnce() -> T) -> T {
    let _guard = KEYCHAIN.lock().unwrap_or_else(|p| p.into_inner());
    f()
}

fn entry(id: &str) -> Result<Entry, String> {
    validate_id(id)?;
    Entry::new(SERVICE, &format!("connection:{}", id)).map_err(|e| format!("Keychain error: {}", e))
}

/// Raw keychain value (secret + binding envelope).
fn read_raw(id: &str) -> Result<Option<String>, String> {
    let entry = entry(id)?;
    match locked(|| entry.get_password()) {
        Ok(p) => Ok(Some(p)),
        Err(Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("Could not read password from the system keychain: {}", e)),
    }
}

fn write_raw(id: &str, value: &str) -> Result<(), String> {
    if value.encode_utf16().count() > MAX_STORED_UTF16 {
        return Err("Password is too long".to_string());
    }
    let entry = entry(id)?;
    locked(|| entry.set_password(value)).map_err(|e| format!("Could not save password to the system keychain: {}", e))
}

fn delete(id: &str) -> Result<(), String> {
    let entry = entry(id)?;
    match locked(|| entry.delete_credential()) {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("Could not remove password from the system keychain: {}", e)),
    }
}

/// Keychain value: the secret and the fingerprint of the target it belongs to.
#[derive(Serialize, Deserialize)]
struct Envelope {
    /// Format marker.
    rm: u8,
    /// `secret_binding::fingerprint` of the target; None = bound to nothing (unusable).
    t: Option<String>,
    s: String,
}

enum Stored {
    /// Plain string written before bindings existed: unusable until bound.
    Legacy(String),
    Bound { secret: String, target: Option<String> },
}

fn decode(raw: String) -> Stored {
    match serde_json::from_str::<Envelope>(&raw) {
        Ok(e) if e.rm == 1 => Stored::Bound { secret: e.s, target: e.t },
        _ => Stored::Legacy(raw),
    }
}

fn encode(secret: &str, target: Option<&str>) -> String {
    serde_json::to_string(&Envelope { rm: 1, t: target.map(String::from), s: secret.to_string() }).unwrap_or_default()
}

fn store(id: &str, secret: &str, target: Option<&str>) -> Result<(), String> {
    if secret.len() > MAX_SECRET_BYTES {
        return Err("Password is too long".to_string());
    }
    write_raw(id, &encode(secret, target))
}

/// The secret saved under `id`, only if it belongs to `target`.
pub fn read_for(id: &str, target: &SecretTarget) -> Result<Option<String>, String> {
    let kind = Kind::of(id);
    let Some(raw) = read_raw(id)? else { return Ok(None) };
    match decode(raw) {
        Stored::Bound { secret, target: Some(t) } if t == secret_binding::fingerprint(kind, target)? => Ok(Some(secret)),
        // Saved by an older version and not bound at start-up (see `secret_bind_legacy`).
        Stored::Legacy(_) => Err(format!("The saved {} is not linked to a server yet — re-enter it", kind.label())),
        Stored::Bound { .. } => Err(kind.mismatch().to_string()),
    }
}

pub async fn read_for_async(id: String, target: SecretTarget) -> Result<Option<String>, String> {
    blocking(move || read_for(&id, &target)).await
}

/// Bind a pre-binding (legacy) secret to `target`. Bound secrets are left alone.
pub fn bind_legacy(id: &str, target: &SecretTarget) -> Result<bool, String> {
    let fp = secret_binding::fingerprint(Kind::of(id), target)?;
    match read_raw(id)?.map(decode) {
        Some(Stored::Legacy(secret)) => store(id, &secret, Some(&fp)).map(|_| true),
        _ => Ok(false),
    }
}

/// Keychain APIs are blocking (D-Bus on Linux); keep them off the async runtime.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

/// Store (or, with an empty string, remove) a secret of a saved connection,
/// bound to `target` (the connection it is typed for). Without a target the
/// secret is stored but can never be used.
#[tauri::command]
pub async fn secret_store(id: String, secret: String, target: Option<SecretTarget>) -> Result<(), String> {
    blocking(move || {
        if secret.is_empty() {
            return delete(&id);
        }
        validate_id(&id)?;
        let fp = target.map(|t| secret_binding::fingerprint(Kind::of(&id), &t)).transpose()?;
        store(&id, &secret, fp.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn secret_delete(id: String) -> Result<(), String> {
    blocking(move || delete(&id)).await
}

/// Duplicate a connection's secret (with its binding) without it ever leaving the backend.
#[tauri::command]
pub async fn secret_copy(from: String, to: String) -> Result<bool, String> {
    blocking(move || match read_raw(&from)? {
        Some(raw) => {
            validate_id(&to)?;
            write_raw(&to, &raw).map(|_| true)
        }
        None => Ok(false),
    })
    .await
}

#[tauri::command]
pub async fn secret_exists(id: String) -> Result<bool, String> {
    blocking(move || read_raw(&id).map(|p| p.is_some())).await
}

/// One-time upgrade, run by the UI at start-up: bind a secret saved before
/// bindings existed to the connection it was saved with. Already-bound secrets
/// are never changed, so after the first start this can move nothing.
#[tauri::command]
pub async fn secret_bind_legacy(id: String, target: SecretTarget) -> Result<bool, String> {
    blocking(move || bind_legacy(&id, &target)).await
}

/// Asks the user — outside the webview — whether saved secrets may move to a
/// new server. Installed by `run()` (native dialog); absent = always refuse.
#[derive(Clone)]
pub struct RebindConfirmer(pub Arc<dyn Fn(String) -> bool + Send + Sync>);

impl RebindConfirmer {
    pub fn new(f: impl Fn(String) -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RebindItem {
    pub id: String,
    pub target: SecretTarget,
}

/// The host / SSH server / sentinels of a saved connection changed but its
/// secrets were not re-typed: move them to the new target. The webview cannot
/// approve this itself; a native dialog asks the user. Returns whether
/// anything was moved (false: nothing stored, or already bound to the target).
#[tauri::command]
pub async fn secret_rebind<R: tauri::Runtime>(app: tauri::AppHandle<R>, items: Vec<RebindItem>) -> Result<bool, String> {
    use tauri::Manager;
    // One target per secret: a list naming a secret twice would show two
    // destinations in the dialog while only the last one is kept.
    let mut ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
    ids.sort_unstable();
    if ids.windows(2).any(|w| w[0] == w[1]) {
        return Err("Each saved secret can be moved to one server only".into());
    }
    // Secrets whose binding would change.
    let pending = blocking(move || {
        let mut out = Vec::new();
        for item in items {
            let kind = Kind::of(&item.id);
            let fp = secret_binding::fingerprint(kind, &item.target)?;
            let Some(raw) = read_raw(&item.id)? else { continue };
            let secret = match decode(raw) {
                Stored::Bound { target: Some(t), .. } if t == fp => continue,
                Stored::Bound { secret, .. } | Stored::Legacy(secret) => secret,
            };
            out.push((item, kind, fp, secret));
        }
        Ok(out)
    })
    .await?;
    if pending.is_empty() {
        return Ok(false);
    }
    let lines: Vec<String> = pending
        .iter()
        .map(|(item, kind, _, _)| format!("• {} → {}", kind.label(), secret_binding::describe(*kind, &item.target)))
        .collect();
    let message = format!(
        "The connection settings changed. Use the saved secrets for the new server?\n\n{}\n\n\
         Only continue if you just edited this connection yourself. Otherwise choose Cancel and re-enter the password.",
        lines.join("\n")
    );
    let Some(confirm) = app.try_state::<RebindConfirmer>().map(|c| c.inner().clone()) else {
        return Err("The saved password cannot be moved to a different server here — re-enter it".into());
    };
    let approved = tokio::task::spawn_blocking(move || (confirm.0)(message)).await.map_err(|e| e.to_string())?;
    if !approved {
        return Err("The saved password was kept for the previous server — re-enter it to use it with the new one".into());
    }
    blocking(move || {
        for (item, _, fp, secret) in pending {
            store(&item.id, &secret, Some(&fp))?;
        }
        Ok(true)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_roundtrip() {
        let raw = encode("p\"w\\d", Some("abc"));
        match decode(raw) {
            Stored::Bound { secret, target } => assert_eq!((secret.as_str(), target.as_deref()), ("p\"w\\d", Some("abc"))),
            Stored::Legacy(_) => panic!("envelope not recognised"),
        }
        assert!(matches!(decode("plain-old-password".into()), Stored::Legacy(_)));
        assert!(matches!(decode("{\"looks\":\"like json\"}".into()), Stored::Legacy(_)));
        // The longest accepted password fits the Windows credential blob with its binding.
        assert!(encode(&"p".repeat(MAX_SECRET_BYTES), Some(&"f".repeat(64))).encode_utf16().count() <= MAX_STORED_UTF16);
    }

    #[test]
    fn rejects_odd_ids() {
        assert!(validate_id("abc-123_x").is_ok());
        // Extra secrets of a connection (SSH, sentinel) use suffixed ids.
        assert!(validate_id("mjx1k2abc123__ssh").is_ok());
        assert!(validate_id("mjx1k2abc123__sentinel").is_ok());
        assert!(validate_id("").is_err());
        assert!(validate_id("a/b").is_err());
        assert!(validate_id(&"x".repeat(200)).is_err());
    }

    /// Touches the real OS keychain; run with REDIS_MANAGER_KEYCHAIN_TEST=1.
    #[test]
    fn roundtrip_real_keychain() {
        if std::env::var("REDIS_MANAGER_KEYCHAIN_TEST").is_err() {
            return;
        }
        let id = "selftest_roundtrip";
        let here = SecretTarget { url: "127.0.0.1:6379".into(), ..Default::default() };
        let there = SecretTarget { url: "10.9.9.9:6379".into(), ..Default::default() };
        // Legacy (pre-binding) value: refused until bound, then only for its target.
        write_raw(id, "p@ss:w0rd/ü").unwrap();
        assert!(read_for(id, &here).err().unwrap().contains("not linked"));
        assert!(bind_legacy(id, &here).unwrap());
        assert!(!bind_legacy(id, &there).unwrap(), "a bound secret is never re-bound this way");
        assert_eq!(read_for(id, &here).unwrap().as_deref(), Some("p@ss:w0rd/ü"));
        assert!(read_for(id, &there).err().unwrap().contains("different server"));
        // Stored without a target: never released.
        store(id, "x", None).unwrap();
        assert!(read_for(id, &here).is_err());
        delete(id).unwrap();
        assert!(read_for(id, &here).unwrap().is_none());
        delete(id).unwrap(); // idempotent
    }
}
