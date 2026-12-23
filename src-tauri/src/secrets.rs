//! Connection passwords in the OS credential store
//! (Windows Credential Manager, macOS Keychain, Linux Secret Service).
//!
//! By design there is NO command that returns a stored secret to the webview:
//! the frontend can write, copy, delete or test for a secret, and the backend
//! reads it only when it opens a connection. Script running in the UI can never
//! read a password back out.

use keyring::{Entry, Error};

const SERVICE: &str = "com.redis-manager.app";
/// Windows limits a credential blob to 2560 bytes.
const MAX_SECRET_BYTES: usize = 2048;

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

fn entry(id: &str) -> Result<Entry, String> {
    validate_id(id)?;
    Entry::new(SERVICE, &format!("connection:{}", id)).map_err(|e| format!("Keychain error: {}", e))
}

pub fn read(id: &str) -> Result<Option<String>, String> {
    match entry(id)?.get_password() {
        Ok(p) => Ok(Some(p)),
        Err(Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("Could not read password from the system keychain: {}", e)),
    }
}

fn write(id: &str, secret: &str) -> Result<(), String> {
    if secret.len() > MAX_SECRET_BYTES {
        return Err("Password is too long".to_string());
    }
    entry(id)?
        .set_password(secret)
        .map_err(|e| format!("Could not save password to the system keychain: {}", e))
}

fn delete(id: &str) -> Result<(), String> {
    match entry(id)?.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("Could not remove password from the system keychain: {}", e)),
    }
}

/// Keychain APIs are blocking (D-Bus on Linux); keep them off the async runtime.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

pub async fn read_async(id: String) -> Result<Option<String>, String> {
    blocking(move || read(&id)).await
}

/// Store (or, with an empty string, remove) the password of a saved connection.
#[tauri::command]
pub async fn secret_store(id: String, secret: String) -> Result<(), String> {
    blocking(move || if secret.is_empty() { delete(&id) } else { write(&id, &secret) }).await
}

#[tauri::command]
pub async fn secret_delete(id: String) -> Result<(), String> {
    blocking(move || delete(&id)).await
}

/// Duplicate a connection's password without it ever leaving the backend.
#[tauri::command]
pub async fn secret_copy(from: String, to: String) -> Result<bool, String> {
    blocking(move || match read(&from)? {
        Some(p) => write(&to, &p).map(|_| true),
        None => Ok(false),
    })
    .await
}

#[tauri::command]
pub async fn secret_exists(id: String) -> Result<bool, String> {
    blocking(move || read(&id).map(|p| p.is_some())).await
}

#[cfg(test)]
mod tests {
    use super::*;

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
        write(id, "p@ss:w0rd/ü").unwrap();
        assert_eq!(read(id).unwrap().as_deref(), Some("p@ss:w0rd/ü"));
        delete(id).unwrap();
        assert_eq!(read(id).unwrap(), None);
        delete(id).unwrap(); // idempotent
    }
}
