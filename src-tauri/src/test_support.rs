//! Shared helpers for the gated integration tests.

/// Several tests write to (and FLUSHDB) the server behind `REDIS_TEST_URL`
/// (keys, streams, analysis, QA). Cargo runs tests in parallel, so each of them
/// holds this guard for its whole run. A tokio mutex: no poisoning when a test panics.
pub static REDIS_TEST_URL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Tests that use the shared SSH known-hosts file (some of them pin a wrong key
/// on purpose to check the "CHANGED" refusal) must not overlap.
pub static SSH_HOST_KEYS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Same known-hosts file for every test of this process (the path can be set only once).
pub fn it_known_hosts() -> std::path::PathBuf {
    crate::ssh_tunnel::set_known_hosts_path(std::env::temp_dir().join(format!("rm-it-known-{}.json", std::process::id())));
    crate::ssh_tunnel::known_hosts_file()
}
