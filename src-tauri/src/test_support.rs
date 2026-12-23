//! Shared helpers for the gated integration tests.

/// Several tests write to (and FLUSHDB) the server behind `REDIS_TEST_URL`
/// (keys, streams, analysis, QA). Cargo runs tests in parallel, so each of them
/// holds this guard for its whole run. A tokio mutex: no poisoning when a test panics.
pub static REDIS_TEST_URL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
