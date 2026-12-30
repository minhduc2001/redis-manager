//! Cross-feature QA tests. They drive the real command handler
//! (`redis_manager_lib::with_commands`) through Tauri's mock IPC, exactly as the
//! webview does: camelCase arguments, managed state, events.
//!
//! Gated on disposable servers (all bound to 127.0.0.1):
//! - `RM_IT_QA=127.0.0.1:<6500-6599>`: a Redis 8 the tests FLUSHALL (read-only
//!   audit, analyzer stop conditions, BullMQ on DB != 0).
//! - `RM_IT_QA_STREAMS="url;url;…"`: servers for the stream round trip (a
//!   cluster seed list may contain commas). Only `qa:stream:*` keys are touched.
//! - Senior env (`RM_IT_TLS`, `RM_IT_TLS_DIR`, `RM_IT_TLS_CLUSTER`, `RM_IT_SSH*`,
//!   `RM_IT_CLUSTER`): analyzer and BullMQ over TLS / SSH / cluster; only `qa:*`
//!   keys are written there.
//! - `REDIS_MANAGER_KEYCHAIN_TEST=1` (+ `RM_IT_SENTINEL_MASTER_PASSWORD`): secrets,
//!   only keychain ids created and deleted by the test.

use redis::aio::MultiplexedConnection;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime, INVOKE_KEY};
use tauri::webview::InvokeRequest;
use tauri::Listener;

/// `redis_client::READ_ONLY_ERROR`.
const READ_ONLY_ERROR: &str = "Connection is in read-only mode";
/// `analysis::EVENT`.
const ANALYSIS_EVENT: &str = "memory-analysis";

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tauri::async_runtime::block_on(f)
}

/// Serialises the tests that FLUSHALL the `RM_IT_QA` server.
static QA_SERVER: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn qa_lock() -> std::sync::MutexGuard<'static, ()> {
    QA_SERVER.lock().unwrap_or_else(|p| p.into_inner())
}

/// Serialises the keychain tests. The app serialises its own keychain calls
/// (`secrets.rs`), but the upgrade test writes a v0.2.0-style value directly;
/// a credential-store call running beside the app's ones can undo their
/// changes (Windows), which is exactly what the app's lock prevents.
static KEYCHAIN_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn keychain_lock() -> std::sync::MutexGuard<'static, ()> {
    KEYCHAIN_TESTS.lock().unwrap_or_else(|p| p.into_inner())
}

fn host_port(s: &str) -> (String, u16) {
    let (h, p) = s.rsplit_once(':').expect("host:port");
    (h.to_string(), p.parse().expect("port"))
}

fn qa_url() -> Option<String> {
    let url = env("RM_IT_QA")?;
    let (host, port) = host_port(&url);
    assert!(host == "127.0.0.1" && (6500..=6599).contains(&port), "RM_IT_QA must be a local rm-qa container (6500-6599)");
    Some(url)
}

// ─── Mock webview ───────────────────────────────────────────────────────────

struct Ui {
    app: tauri::App<MockRuntime>,
    wv: tauri::WebviewWindow<MockRuntime>,
}

fn ui() -> Ui {
    ui_with(|b| b)
}

fn ui_with(setup: impl FnOnce(tauri::Builder<MockRuntime>) -> tauri::Builder<MockRuntime>) -> Ui {
    let app = setup(redis_manager_lib::with_commands(mock_builder()))
        .build(mock_context(noop_assets()))
        .expect("mock app");
    let wv = tauri::WebviewWindowBuilder::new(&app, "main", Default::default()).build().expect("mock webview");
    Ui { app, wv }
}

impl Ui {
    fn call(&self, cmd: &str, args: Value) -> Result<Value, String> {
        let req = InvokeRequest {
            cmd: cmd.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: InvokeBody::Json(args),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.to_string(),
        };
        tauri::test::get_ipc_response(&self.wv, req)
            .map(|b| b.deserialize::<Value>().expect("JSON reply"))
            .map_err(|e| match e {
                Value::String(s) => s,
                other => other.to_string(),
            })
    }

    fn ok(&self, cmd: &str, args: Value) -> Value {
        let shown = args.to_string();
        self.call(cmd, args).unwrap_or_else(|e| panic!("{} {} failed: {}", cmd, shown, e))
    }

    fn connect(&self, id: &str, url: &str, options: Value) -> Value {
        self.ok("connect_redis", json!({ "id": id, "name": id, "url": url, "options": options }))
    }

    fn cli(&self, line: &str) -> Result<Value, String> {
        self.call("execute_command", json!({ "command": line }))
    }

    /// Collects `memory-analysis` events.
    fn analysis_events(&self) -> mpsc::Receiver<Value> {
        let (tx, rx) = mpsc::channel();
        self.app.listen_any(ANALYSIS_EVENT, move |e| {
            let _ = tx.send(serde_json::from_str::<Value>(e.payload()).unwrap());
        });
        rx
    }
}

/// The final (`done`) event of `job`.
fn wait_done(rx: &mpsc::Receiver<Value>, job: u64, timeout: Duration) -> Value {
    let end = Instant::now() + timeout;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let p = rx.recv_timeout(left).unwrap_or_else(|_| panic!("analysis job {} did not finish in {:?}", job, timeout));
        assert!(p["job"].is_u64() && p["scanned"].is_u64() && p["nodes_total"].is_u64(), "progress payload shape: {}", p);
        if p["job"] == job && p["done"] == true {
            return p;
        }
    }
}

fn run_analysis(ui: &Ui, rx: &mpsc::Receiver<Value>, options: Value) -> Value {
    let job = ui.ok("start_memory_analysis", json!({ "options": options })).as_u64().unwrap();
    let done = wait_done(rx, job, Duration::from_secs(60));
    assert!(done["error"].is_null(), "analysis failed: {}", done);
    ui.ok("get_memory_analysis_result", json!({ "job": job }))
}

// ─── Direct (test-side) connections ─────────────────────────────────────────

async fn direct(url: &str, db: i64) -> MultiplexedConnection {
    let client = redis::Client::open(format!("redis://{}/{}", url, db)).unwrap();
    client.get_multiplexed_async_connection().await.unwrap()
}

async fn run_cmds(con: &MultiplexedConnection, cmds: &[redis::Cmd]) {
    let mut con = con.clone();
    for c in cmds {
        c.query_async::<redis::Value>(&mut con).await.unwrap();
    }
}

/// Runs commands through the app's console (for servers the test cannot reach
/// directly: TLS, behind SSH). Arguments must not contain spaces.
fn run_cli(ui: &Ui, cmds: &[redis::Cmd]) {
    for c in cmds {
        let line = c.args_iter().map(|a| match a {
            redis::Arg::Simple(b) => String::from_utf8_lossy(b).into_owned(),
            redis::Arg::Cursor => "0".into(),
        }).collect::<Vec<_>>().join(" ");
        ui.cli(&line).unwrap_or_else(|e| panic!("{}: {}", line, e));
    }
}

/// `count` string keys `<prefix><i>` (standalone: one EVAL; cluster: one SET per key).
fn seed_keys(ui: &Ui, prefix: &str, count: usize, cluster: bool) {
    if cluster {
        for i in 0..count {
            ui.cli(&format!("SET {}{} v EX 600", prefix, i)).unwrap();
        }
    } else {
        ui.cli(&format!(
            "EVAL \"for i=0,tonumber(ARGV[2])-1 do redis.call('SET', ARGV[1]..i, 'v', 'EX', 600) end return 1\" 0 {} {}",
            prefix, count
        ))
        .unwrap();
    }
}

fn cmd(parts: &[&str]) -> redis::Cmd {
    let mut c = redis::cmd(parts[0]);
    for p in &parts[1..] {
        c.arg(*p);
    }
    c
}

/// Every key with its DUMP: equal snapshots = no data changed.
async fn snapshot(con: &mut MultiplexedConnection) -> BTreeMap<Vec<u8>, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut cur = 0u64;
    loop {
        let (next, keys): (u64, Vec<Vec<u8>>) = redis::cmd("SCAN").arg(cur).arg("COUNT").arg(1000).query_async(con).await.unwrap();
        for k in keys {
            let d: Option<Vec<u8>> = redis::cmd("DUMP").arg(&k).query_async(con).await.unwrap();
            out.insert(k, d.unwrap_or_default());
        }
        if next == 0 {
            return out;
        }
        cur = next;
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

/// A BullMQ 5 queue `<prefix>:<name>` written in BullMQ's layout: job 1 failed,
/// job 2 delayed, job 3 completed long ago.
fn bullmq_queue(prefix: &str, name: &str) -> Vec<redis::Cmd> {
    let now = now_ms();
    let k = |s: &str| format!("{}:{}:{}", prefix, name, s);
    let mut v = Vec::new();
    v.push(redis::cmd("HSET").arg(k("meta")).arg("version").arg("bullmq:5.81.6").arg("opts.maxLenEvents").arg(10000).clone());
    v.push(redis::cmd("HSET").arg(k("1")).arg("name").arg("a").arg("timestamp").arg(now).arg("data").arg("{}").arg("opts").arg("{}").arg("failedReason").arg("boom").arg("finishedOn").arg(now).arg("atm").arg(1).clone());
    v.push(redis::cmd("ZADD").arg(k("failed")).arg(now).arg("1").clone());
    v.push(redis::cmd("HSET").arg(k("2")).arg("name").arg("b").arg("timestamp").arg(now).arg("data").arg("{}").arg("opts").arg("{}").arg("delay").arg(3_600_000).clone());
    v.push(redis::cmd("ZADD").arg(k("delayed")).arg((now + 3_600_000) * 4096).arg("2").clone());
    v.push(redis::cmd("HSET").arg(k("3")).arg("name").arg("c").arg("timestamp").arg(now - 60_000).arg("data").arg("{}").arg("opts").arg("{}").arg("finishedOn").arg(now - 60_000).arg("returnvalue").arg("null").clone());
    v.push(redis::cmd("ZADD").arg(k("completed")).arg(now - 60_000).arg("3").clone());
    v.push(redis::cmd("SET").arg(k("id")).arg(3).clone());
    v
}

/// Runs discovery to the end and returns the queues found.
fn discover_all(ui: &Ui) -> Vec<Value> {
    let mut found = Vec::new();
    let mut cursor = "0".to_string();
    loop {
        let r = ui.ok("bullmq_discover", json!({ "cursor": cursor }));
        found.extend(r["queues"].as_array().unwrap().iter().cloned());
        cursor = r["cursor"].as_str().unwrap().to_string();
        if cursor == "0" {
            return found;
        }
    }
}

fn has_queue(found: &[Value], prefix: &str, name: &str) -> bool {
    found.iter().any(|q| q["prefix"] == prefix && q["name"] == name)
}

// ─── Command audit ──────────────────────────────────────────────────────────

/// Commands that modify data or server state: each must be refused on a
/// read-only connection (exercised one by one in `read_only_blocks_every_write_path`).
const WRITE_COMMANDS: [&str; 23] = [
    "set_key_value", "set_hash_field", "rename_hash_field", "delete_keys", "rename_key", "set_key_ttl",
    "delete_hash_field", "add_list_item", "set_list_item", "delete_list_item", "add_set_member",
    "delete_set_member", "add_zset_member", "delete_zset_member", "create_key", "execute_command",
    "bullmq_retry_job", "bullmq_promote_job", "bullmq_remove_job", "bullmq_set_paused", "bullmq_clean",
    "stream_add", "stream_delete",
];

/// Commands that only read from Redis.
const READ_COMMANDS: [&str; 15] = [
    "get_connections", "get_server_info", "scan_keys", "search_keys", "get_key_detail", "bullmq_discover",
    "bullmq_queue_counts", "bullmq_list_jobs", "bullmq_get_job", "get_stream_entries", "start_memory_analysis",
    "cancel_memory_analysis", "get_memory_analysis_result", "get_keyspace", "export_key",
];

/// Commands that manage the app's own connections / keychain, never Redis data.
const LOCAL_COMMANDS: [&str; 16] = [
    "connect_redis", "disconnect_redis", "set_active_connection", "rename_connection", "set_read_only",
    "test_connection", "select_db", "ssh_forget_host_key", "secret_store", "secret_delete", "secret_copy",
    "secret_exists", "secret_bind_legacy", "secret_rebind", "cancel_export", "reveal_last_export",
];

/// Every command of the handler is classified above: a new command fails this
/// test until someone decides whether it writes.
#[test]
fn every_command_is_audited() {
    let src = include_str!("../src/lib.rs");
    let start = src.find("generate_handler![").expect("handler list") + "generate_handler![".len();
    let end = start + src[start..].find(']').unwrap();
    let listed: HashSet<String> = src[start..end]
        .lines()
        .map(|l| l.split("//").next().unwrap().trim().trim_end_matches(','))
        .filter(|l| !l.is_empty())
        .map(|l| l.rsplit("::").next().unwrap().to_string())
        .collect();
    let classified: HashSet<String> =
        WRITE_COMMANDS.iter().chain(&READ_COMMANDS).chain(&LOCAL_COMMANDS).map(|s| s.to_string()).collect();
    let unclassified: Vec<_> = listed.difference(&classified).collect();
    let stale: Vec<_> = classified.difference(&listed).collect();
    assert!(unclassified.is_empty(), "commands not audited for read-only: {:?}", unclassified);
    assert!(stale.is_empty(), "audited commands that no longer exist: {:?}", stale);
    // No command may hand a stored secret back to the webview.
    assert!(!listed.iter().any(|c| c.contains("secret") && (c.contains("get") || c.contains("read") || c.contains("load"))));
}

// ─── Read-only enforcement ──────────────────────────────────────────────────

const Q: &str = r#"{"prefix":"bull","name":"qa"}"#;

/// Every write path of the UI, with arguments that succeed in this order on
/// the seeded data once writes are allowed.
fn ui_writes() -> Vec<(&'static str, Value)> {
    let q: Value = serde_json::from_str(Q).unwrap();
    vec![
        ("set_key_value", json!({ "key": "qa:str", "value": "v2", "ttl": null })),
        ("set_hash_field", json!({ "key": "qa:hash", "field": "f", "value": "x" })),
        ("rename_hash_field", json!({ "key": "qa:hash", "oldField": "old", "newField": "new", "value": "v2" })),
        ("set_key_ttl", json!({ "key": "qa:str", "ttl": 1000 })),
        ("delete_hash_field", json!({ "key": "qa:hash", "field": "f" })),
        ("add_list_item", json!({ "key": "qa:list", "value": "c" })),
        ("set_list_item", json!({ "key": "qa:list", "index": 0, "value": "z" })),
        ("delete_list_item", json!({ "key": "qa:list", "value": "b", "count": 1 })),
        ("add_set_member", json!({ "key": "qa:set", "value": "m3" })),
        ("delete_set_member", json!({ "key": "qa:set", "member": "m1" })),
        ("add_zset_member", json!({ "key": "qa:zset", "score": 3.0, "member": "m3" })),
        ("delete_zset_member", json!({ "key": "qa:zset", "member": "m1" })),
        ("create_key", json!({ "key": "qa:new", "keyType": "hash", "value": "{\"a\":\"1\"}", "ttl": 100 })),
        ("rename_key", json!({ "oldKey": "qa:new", "newKey": "qa:new2" })),
        ("stream_add", json!({ "key": "qa:stream", "fields": [["f", "v3"]], "maxlen": 1000 })),
        ("stream_delete", json!({ "key": "qa:stream", "ids": ["1-1"] })),
        ("bullmq_retry_job", json!({ "queue": q, "id": "1" })),
        ("bullmq_promote_job", json!({ "queue": q, "id": "2" })),
        ("bullmq_set_paused", json!({ "queue": q, "paused": true })),
        ("bullmq_set_paused", json!({ "queue": q, "paused": false })),
        ("bullmq_clean", json!({ "queue": q, "jobState": "completed", "graceMs": 0, "limit": 10 })),
        ("bullmq_remove_job", json!({ "queue": q, "id": "1" })),
        ("delete_keys", json!({ "keys": ["qa:new2", "qa:set"] })),
    ]
}

/// Console writes, including the tricky ones. FLUSHALL last.
const CLI_WRITES: [&str; 33] = [
    "set qa:cli 1",
    "SeT qa:cli 2",
    "\"set\" qa:cli 3",
    "EVAL \"return redis.call('set','qa:cli','4')\" 0",
    "SORT qa:list ALPHA STORE qa:sorted",
    "XGROUP CREATE qa:stream grp $",
    "XGROUP CREATECONSUMER qa:stream grp c1",
    "CONFIG SET maxmemory-samples 6",
    "JSON.SET qa:json $ 1",
    "JSON.NUMMULTBY qa:json $ 2",
    "JSON.FORGET qa:json",
    "TS.CREATE qa:ts",
    "TS.ADD qa:ts 1 1",
    "TS.DECRBY qa:ts 1 TIMESTAMP 2",
    "BF.ADD qa:bf a",
    "VADD qa:vec VALUES 2 1 1 a",
    "VSETATTR qa:vec a {}",
    "VREM qa:vec a",
    "MSETEX 1 qa:m v EX 100",
    "DELEX qa:m",
    "XACKDEL qa:stream grp IDS 1 1-2",
    "PFADD qa:hll a",
    "SETBIT qa:bits 1 1",
    "GEOADD qa:geo 13.36 38.11 p",
    "COPY qa:cli qa:cli2",
    "PUBLISH qa:ch hello",
    "SCRIPT FLUSH",
    "FUNCTION FLUSH",
    "FT.CONFIG SET TIMEOUT 600",
    "FT.CREATE qa:idx ON HASH PREFIX 1 qa:doc: SCHEMA t TEXT",
    "FT.DROPINDEX qa:idx",
    "SLOWLOG RESET",
    "FLUSHALL",
];

/// Refused on every connection (they would break the shared connection).
const CLI_CONNECTION_STATE: [&str; 6] = ["SELECT 1", "select 0", "MULTI", "EXEC", "SUBSCRIBE qa:ch", "CLIENT REPLY OFF"];

const CLI_READS: [&str; 10] = [
    "GET qa:str",
    "get qa:str",
    "HGETALL qa:hash",
    "CONFIG GET maxmemory-samples",
    "SORT qa:list ALPHA LIMIT 0 2",
    "XINFO STREAM qa:stream",
    "JSON.GET qa:nojson",
    "FT.CONFIG GET TIMEOUT",
    "COMMAND INFO set",
    "EVAL_RO \"return redis.call('get','qa:str')\" 0",
];

fn seed_readonly_data() -> Vec<redis::Cmd> {
    let mut v = vec![
        cmd(&["SET", "qa:str", "v"]),
        cmd(&["HSET", "qa:hash", "f", "v", "old", "v2"]),
        cmd(&["RPUSH", "qa:list", "a", "b", "a"]),
        cmd(&["SADD", "qa:set", "m1", "m2"]),
        cmd(&["ZADD", "qa:zset", "1", "m1", "2", "m2"]),
        cmd(&["XADD", "qa:stream", "1-1", "f", "v"]),
        cmd(&["XADD", "qa:stream", "1-2", "f", "v2"]),
    ];
    v.extend(bullmq_queue("bull", "qa"));
    v
}

#[test]
fn read_only_blocks_every_write_path() {
    let Some(url) = qa_url() else { return };
    let _g = qa_lock();
    let mut con = block_on(direct(&url, 0));
    block_on(async {
        redis::cmd("FLUSHALL").query_async::<()>(&mut con).await.unwrap();
        run_cmds(&con, &seed_readonly_data()).await;
    });
    let before = block_on(snapshot(&mut con));
    let samples_before: Vec<String> = block_on(redis::cmd("CONFIG").arg("GET").arg("maxmemory-samples").query_async(&mut con)).unwrap();

    let ui = ui();
    ui.connect("qa", &url, json!({ "db": 0, "readOnly": true }));
    let tabs = ui.ok("get_connections", json!({}));
    assert_eq!(tabs[0]["read_only"], true, "{}", tabs);

    // Every UI write path is refused...
    let writes = ui_writes();
    let exercised: HashSet<&str> = writes.iter().map(|(c, _)| *c).chain(["execute_command"]).collect();
    assert_eq!(exercised, WRITE_COMMANDS.iter().copied().collect::<HashSet<_>>(), "every write command must be exercised");
    for (c, args) in &writes {
        let err = ui.call(c, args.clone()).expect_err(&format!("{} must be refused on a read-only connection", c));
        assert!(err.contains(READ_ONLY_ERROR), "{}: {}", c, err);
    }
    // ...and so is every console write, whatever its spelling.
    for line in CLI_WRITES {
        let err = ui.cli(line).expect_err(&format!("'{}' must be refused on a read-only connection", line));
        assert!(err.contains(READ_ONLY_ERROR), "'{}': {}", line, err);
    }
    for line in CLI_CONNECTION_STATE {
        let err = ui.cli(line).expect_err(line);
        assert!(err.contains("cannot be used in the console"), "'{}': {}", line, err);
    }
    // Reads keep working.
    for line in CLI_READS {
        if let Err(e) = ui.cli(line) {
            assert!(!e.contains(READ_ONLY_ERROR), "'{}' is a read: {}", line, e);
        }
    }
    let q: Value = serde_json::from_str(Q).unwrap();
    assert!(ui.ok("scan_keys", json!({ "pattern": "qa:*", "cursor": "0", "count": 100 }))["keys"].as_array().unwrap().len() >= 6);
    assert_eq!(ui.ok("search_keys", json!({ "pattern": "qa:str" }))["keys"][0]["key_type"], "string");
    let detail = ui.ok("get_key_detail", json!({ "key": "qa:stream" }));
    assert_eq!((detail["key_type"].as_str(), detail["value"]["type"].as_str()), (Some("stream"), Some("Stream")));
    assert_eq!(ui.ok("get_stream_entries", json!({ "key": "qa:stream", "before": "1-2" }))["entries"][0]["id"], "1-1");
    assert!(has_queue(&discover_all(&ui), "bull", "qa"));
    assert_eq!(ui.ok("bullmq_queue_counts", json!({ "queues": [q] }))[0]["failed"], 1);
    assert_eq!(ui.ok("bullmq_list_jobs", json!({ "queue": q, "jobState": "delayed", "start": 0, "count": 10 }))["jobs"][0]["id"], "2");
    assert_eq!(ui.ok("bullmq_get_job", json!({ "queue": q, "id": "1" }))["state"], "failed");
    ui.ok("get_server_info", json!({}));
    ui.ok("get_keyspace", json!({}));

    // Nothing changed.
    assert_eq!(block_on(snapshot(&mut con)), before, "a read-only connection modified data");
    let samples_after: Vec<String> = block_on(redis::cmd("CONFIG").arg("GET").arg("maxmemory-samples").query_async(&mut con)).unwrap();
    assert_eq!(samples_before, samples_after);

    // Writable again: the same calls go through.
    ui.ok("set_read_only", json!({ "id": "qa", "readOnly": false }));
    assert_eq!(ui.ok("get_connections", json!({}))[0]["read_only"], false);
    for (c, args) in &writes {
        ui.ok(c, args.clone());
    }
    let mut c2 = con.clone();
    block_on(async {
        let v: String = redis::cmd("GET").arg("qa:str").query_async(&mut c2).await.unwrap();
        assert_eq!(v, "v2");
        let ttl: i64 = redis::cmd("TTL").arg("qa:str").query_async(&mut c2).await.unwrap();
        assert!(ttl > 900);
        let wait: u64 = redis::cmd("LLEN").arg("bull:qa:wait").query_async(&mut c2).await.unwrap();
        assert_eq!(wait, 1, "job 2 promoted; job 1 retried then removed");
        let completed: u64 = redis::cmd("ZCARD").arg("bull:qa:completed").query_async(&mut c2).await.unwrap();
        assert_eq!(completed, 0, "cleaned");
        let exists: u64 = redis::cmd("EXISTS").arg("qa:set").arg("qa:new2").query_async(&mut c2).await.unwrap();
        assert_eq!(exists, 0);
    });
    for line in CLI_CONNECTION_STATE {
        assert!(ui.cli(line).unwrap_err().contains("cannot be used in the console"), "{}", line);
    }
    for line in CLI_WRITES {
        ui.cli(line).unwrap_or_else(|e| panic!("'{}' should run on a writable connection: {}", line, e));
    }
    let n: u64 = block_on(redis::cmd("DBSIZE").query_async(&mut con)).unwrap();
    assert_eq!(n, 0, "FLUSHALL ran");
    block_on(redis::cmd("CONFIG").arg("SET").arg("maxmemory-samples").arg(&samples_before[1]).query_async::<()>(&mut con)).unwrap();

    // Read-only from the start (ConnectOptions.readOnly) also covers a re-connect.
    ui.connect("qa", &url, json!({ "readOnly": true }));
    assert!(ui.cli("SET qa:x 1").unwrap_err().contains(READ_ONLY_ERROR));
    ui.ok("disconnect_redis", json!({ "id": "qa" }));
}

// ─── Analyzer ───────────────────────────────────────────────────────────────

/// A running analysis stops (with an error event, quickly) when the active
/// connection switches, is closed, or changes database.
#[test]
fn analysis_stops_when_connection_changes() {
    let Some(url) = qa_url() else { return };
    let _g = qa_lock();
    let n = 300_000;
    let con = block_on(direct(&url, 0));
    block_on(async {
        let mut c = con.clone();
        redis::cmd("FLUSHALL").query_async::<()>(&mut c).await.unwrap();
        for chunk in (0..n).collect::<Vec<_>>().chunks(10_000) {
            let mut p = redis::pipe();
            for i in chunk {
                p.cmd("SET").arg(format!("an:{}:v", i)).arg("x").ignore();
            }
            p.query_async::<()>(&mut c).await.unwrap();
        }
        let mut p = redis::pipe();
        for i in 0..50 {
            p.cmd("SET").arg(format!("small:{}", i)).arg("y").ignore();
        }
        p.query_async::<()>(&mut c).await.unwrap();
    });

    let ui = ui();
    let rx = ui.analysis_events();
    // Read-only connections can analyse (it only reads).
    ui.connect("qa", &url, json!({ "readOnly": true }));

    // Control: a small run completes and its result is served.
    let r = run_analysis(&ui, &rx, json!({ "pattern": "small:*" }));
    assert_eq!((r["analysed"].as_u64(), r["complete"].as_bool()), (Some(50), Some(true)), "{}", r["errors"]);

    let gentle = json!({ "gentle": true });
    let stops_after = |what: &str, trigger: &dyn Fn()| {
        let job = ui.ok("start_memory_analysis", json!({ "options": gentle })).as_u64().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        trigger();
        let t = Instant::now();
        let done = wait_done(&rx, job, Duration::from_secs(30));
        let took = t.elapsed();
        assert!(
            done["error"].as_str().is_some_and(|e| e.contains("connection changed")),
            "{}: job should stop with an error, got {}",
            what,
            done
        );
        assert!(took < Duration::from_secs(3), "{}: stopped only after {:?}", what, took);
        assert!(done["scanned"].as_u64().unwrap_or(0) < n as u64);
        assert!(ui.call("get_memory_analysis_result", json!({ "job": job })).is_err());
    };

    stops_after("select_db", &|| {
        ui.ok("select_db", json!({ "id": "qa", "db": 1 }));
    });
    ui.ok("select_db", json!({ "id": "qa", "db": 0 }));

    ui.connect("qa2", &url, json!({}));
    stops_after("switch active connection", &|| {
        ui.ok("set_active_connection", json!({ "id": "qa2" }));
    });
    ui.ok("set_active_connection", json!({ "id": "qa" }));

    stops_after("disconnect", &|| {
        ui.ok("disconnect_redis", json!({ "id": "qa" }));
    });

    // A new job supersedes a running one; the old one reports cancelled.
    let first = ui.ok("start_memory_analysis", json!({ "options": gentle })).as_u64().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let second = ui.ok("start_memory_analysis", json!({ "options": { "pattern": "small:*" } })).as_u64().unwrap();
    let mut done_first = None;
    let mut done_second = None;
    let end = Instant::now() + Duration::from_secs(30);
    while (done_first.is_none() || done_second.is_none()) && Instant::now() < end {
        if let Ok(p) = rx.recv_timeout(Duration::from_secs(1)) {
            if p["done"] == true && p["job"] == first {
                done_first = Some(p);
            } else if p["done"] == true && p["job"] == second {
                done_second = Some(p);
            }
        }
    }
    assert_eq!(done_first.expect("first job finished")["cancelled"], true);
    assert!(done_second.expect("second job finished")["error"].is_null());
    assert_eq!(ui.ok("get_memory_analysis_result", json!({ "job": second }))["analysed"], 50);
    // Cancel through the command.
    let job = ui.ok("start_memory_analysis", json!({ "options": gentle })).as_u64().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(ui.ok("cancel_memory_analysis", json!({ "job": job })), true);
    let done = wait_done(&rx, job, Duration::from_secs(10));
    assert_eq!(done["cancelled"], true);
    let partial = ui.ok("get_memory_analysis_result", json!({ "job": job }));
    assert_eq!((partial["cancelled"].as_bool(), partial["complete"].as_bool()), (Some(true), Some(false)));
    block_on(redis::cmd("FLUSHALL").query_async::<()>(&mut con.clone())).unwrap();
}

/// Analyzer and BullMQ discovery over TLS (standalone and cluster), over an
/// SSH tunnel, and on a plain cluster.
#[test]
fn analysis_and_bullmq_over_tls_ssh_cluster() {
    let pid = std::process::id();
    let mut ran = Vec::new();
    if let (Some(addr), Some(dir)) = (env("RM_IT_TLS"), env("RM_IT_TLS_DIR")) {
        let tls = json!({ "tls": { "caFile": format!("{}/ca.crt", dir) } });
        let prefix = format!("qa:an:tls:{}:", pid);
        let queue = format!("qatls{}", pid);
        let ui = ui();
        let rx = ui.analysis_events();
        ui.connect("tls", &addr, tls.clone());
        let tab = &ui.ok("get_connections", json!({}))[0];
        assert_eq!((tab["tls"].as_bool(), tab["mode"].as_str()), (Some(true), Some("standalone")));
        seed_keys(&ui, &prefix, 2_000, false);
        run_cli(&ui, &bullmq_queue(&queue, "q"));
        let r = run_analysis(&ui, &rx, json!({ "pattern": format!("{}*", prefix) }));
        assert_eq!(r["analysed"], 2_000, "TLS analysis: {}", r["errors"]);
        let found = discover_all(&ui);
        assert!(has_queue(&found, &queue, "q"), "TLS discovery: {:?}", found);
        let c = &ui.ok("bullmq_queue_counts", json!({ "queues": [{ "prefix": queue, "name": "q" }] }))[0];
        assert_eq!((c["failed"].as_u64(), c["delayed"].as_u64(), c["completed"].as_u64()), (Some(1), Some(1), Some(1)));
        // BullMQ on a TLS connection with DB != 0.
        ui.connect("tls5", &addr, json!({ "tls": { "caFile": format!("{}/ca.crt", dir) }, "db": 5 }));
        ui.ok("set_active_connection", json!({ "id": "tls5" }));
        run_cli(&ui, &bullmq_queue(&queue, "db5"));
        let found = discover_all(&ui);
        assert!(has_queue(&found, &queue, "db5") && !has_queue(&found, &queue, "q"), "TLS DB 5 discovery: {:?}", found);
        ui.cli(&format!("EVAL \"for _,k in ipairs(redis.call('KEYS', ARGV[1])) do redis.call('DEL', k) end return 1\" 0 {}:*", queue)).unwrap();
        ui.ok("set_active_connection", json!({ "id": "tls" }));
        ui.cli(&format!("EVAL \"for _,k in ipairs(redis.call('KEYS', ARGV[1])) do redis.call('DEL', k) end return 1\" 0 {}:*", queue)).unwrap();
        ran.push("tls");

        if let Some(seed) = env("RM_IT_TLS_CLUSTER") {
            let prefix = format!("qa:an:tlsc:{}:", pid);
            ui.connect("tlsc", &seed, tls.clone());
            ui.ok("set_active_connection", json!({ "id": "tlsc" }));
            assert_eq!(ui.ok("get_connections", json!({})).as_array().unwrap().iter().find(|t| t["id"] == "tlsc").unwrap()["mode"], "cluster");
            seed_keys(&ui, &prefix, 3_000, true);
            let r = run_analysis(&ui, &rx, json!({ "pattern": format!("{}*", prefix) }));
            assert_eq!(r["analysed"], 3_000, "TLS cluster analysis: {}", r["errors"]);
            assert_eq!(r["nodes"].as_array().unwrap().len(), 3);
            ran.push("tls-cluster");
        }
    }

    if let (Some(ssh), Some(target), Some(user), Some(key)) =
        (env("RM_IT_SSH"), env("RM_IT_SSH_TARGET"), env("RM_IT_SSH_USER"), env("RM_IT_SSH_KEY"))
    {
        let (host, port) = host_port(&ssh);
        let prefix = format!("qa:an:ssh:{}:", pid);
        let ui = ui();
        let rx = ui.analysis_events();
        // Host key: trust on first use (this process has its own known-hosts file).
        let _ = ui.call("ssh_forget_host_key", json!({ "host": host, "port": port }));
        ui.connect("ssh", &target, json!({ "ssh": { "host": host, "port": port, "username": user, "privateKeyPath": key }, "db": 2 }));
        let tab = &ui.ok("get_connections", json!({}))[0];
        assert_eq!((tab["ssh"].as_bool(), tab["db"].as_i64()), (Some(true), Some(2)));
        ui.ok("select_db", json!({ "id": "ssh", "db": 0 }));
        seed_keys(&ui, &prefix, 2_000, false);
        let r = run_analysis(&ui, &rx, json!({ "pattern": format!("{}*", prefix) }));
        assert_eq!(r["analysed"], 2_000, "SSH analysis: {}", r["errors"]);
        // A job running through the tunnel stops when the connection is closed.
        seed_keys(&ui, &format!("{}big:", prefix), 100_000, false);
        let job = ui.ok("start_memory_analysis", json!({ "options": { "gentle": true } })).as_u64().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        ui.ok("disconnect_redis", json!({ "id": "ssh" }));
        let t = Instant::now();
        let done = wait_done(&rx, job, Duration::from_secs(30));
        assert!(done["error"].as_str().is_some_and(|e| e.contains("connection changed")), "{}", done);
        assert!(t.elapsed() < Duration::from_secs(3), "SSH job stopped after {:?}", t.elapsed());
        // Clean up through a fresh tunnel.
        ui.connect("ssh", &target, json!({ "ssh": { "host": host, "port": port, "username": user, "privateKeyPath": key } }));
        ui.cli(&format!("EVAL \"local c='0' repeat local r=redis.call('SCAN', c, 'MATCH', ARGV[1], 'COUNT', 1000) c=r[1] for _,k in ipairs(r[2]) do redis.call('DEL', k) end until c=='0' return 1\" 0 {}*", prefix)).unwrap();
        ran.push("ssh");
    }

    if let Some(seed) = env("RM_IT_CLUSTER") {
        let prefix = format!("qa:an:cl:{}:", pid);
        let ui = ui();
        let rx = ui.analysis_events();
        ui.connect("cl", &seed, json!({}));
        seed_keys(&ui, &prefix, 3_000, true);
        let r = run_analysis(&ui, &rx, json!({ "pattern": format!("{}*", prefix) }));
        assert_eq!(r["analysed"], 3_000, "cluster analysis: {}", r["errors"]);
        assert_eq!(r["nodes"].as_array().unwrap().len(), 3);
        // A cluster has only DB 0.
        assert!(ui.call("select_db", json!({ "id": "cl", "db": 1 })).unwrap_err().contains("database 0"));
        ran.push("cluster");
    }
    eprintln!("analysis_and_bullmq_over_tls_ssh_cluster ran: {:?}", ran);
}

// ─── BullMQ on DB != 0 ──────────────────────────────────────────────────────

#[test]
fn bullmq_follows_the_selected_database() {
    let Some(url) = qa_url() else { return };
    let _g = qa_lock();
    block_on(async {
        let mut c0 = direct(&url, 0).await;
        redis::cmd("FLUSHALL").query_async::<()>(&mut c0).await.unwrap();
        run_cmds(&c0, &bullmq_queue("bull", "in-db0")).await;
        run_cmds(&direct(&url, 3).await, &bullmq_queue("bull", "in-db3")).await;
    });
    let ui = ui();
    ui.connect("qa", &url, json!({ "db": 3, "readOnly": true }));
    let found = discover_all(&ui);
    assert!(has_queue(&found, "bull", "in-db3") && !has_queue(&found, "bull", "in-db0"), "{:?}", found);
    let q3 = json!({ "prefix": "bull", "name": "in-db3" });
    let c = &ui.ok("bullmq_queue_counts", json!({ "queues": [q3] }))[0];
    assert_eq!((c["failed"].as_u64(), c["delayed"].as_u64()), (Some(1), Some(1)));
    assert!(ui.call("bullmq_retry_job", json!({ "queue": q3, "id": "1" })).unwrap_err().contains(READ_ONLY_ERROR));
    ui.ok("set_read_only", json!({ "id": "qa", "readOnly": false }));
    ui.ok("bullmq_retry_job", json!({ "queue": q3, "id": "1" }));
    assert_eq!(ui.ok("bullmq_queue_counts", json!({ "queues": [q3] }))[0]["wait"], 1);
    let ks = ui.ok("get_keyspace", json!({}));
    assert_eq!(ks["current"], 3);

    ui.ok("select_db", json!({ "id": "qa", "db": 0 }));
    let found = discover_all(&ui);
    assert!(has_queue(&found, "bull", "in-db0") && !has_queue(&found, "bull", "in-db3"), "{:?}", found);
    // Writes follow the selected DB too.
    ui.ok("bullmq_retry_job", json!({ "queue": { "prefix": "bull", "name": "in-db0" }, "id": "1" }));
    let waits: (u64, u64) = block_on(async {
        let mut c0 = direct(&url, 0).await;
        let mut c3 = direct(&url, 3).await;
        let a: u64 = redis::cmd("LLEN").arg("bull:in-db0:wait").query_async(&mut c0).await.unwrap();
        let b: u64 = redis::cmd("LLEN").arg("bull:in-db3:wait").query_async(&mut c3).await.unwrap();
        (a, b)
    });
    assert_eq!(waits, (1, 1));
    // The console cannot desynchronise the DB shown by the UI.
    assert!(ui.cli("SELECT 3").is_err());
    assert_eq!(ui.ok("get_connections", json!({}))[0]["db"], 0);
    block_on(redis::cmd("FLUSHALL").query_async::<()>(&mut block_on(direct(&url, 0)))).unwrap();
}

// ─── Streams across servers ─────────────────────────────────────────────────

/// Stream view round trip (detail, paging, add with MAXLEN, delete, groups)
/// on every server of `RM_IT_QA_STREAMS` (Redis 6.2 / 7 / 8, cluster).
#[test]
fn streams_round_trip_on_every_server() {
    let Some(list) = env("RM_IT_QA_STREAMS") else { return };
    for url in list.split(';').filter(|s| !s.is_empty()) {
        let ui = ui();
        ui.connect("s", url, json!({}));
        let mode = ui.ok("get_connections", json!({}))[0]["mode"].as_str().unwrap().to_string();
        let info = ui.ok("get_server_info", json!({}));
        let major: u32 = info["version"].as_str().unwrap().split('.').next().unwrap().parse().unwrap();
        // Keys spread over slots on a cluster.
        let keys: Vec<String> = (0..4).map(|i| format!("qa:stream:{}:{}", std::process::id(), i)).collect();
        for key in &keys {
            ui.cli(&format!("DEL {}", key)).unwrap();
            let mut ids = Vec::new();
            for i in 0..130 {
                let id = ui.ok("stream_add", json!({ "key": key, "fields": [["n", i.to_string()], ["dup", "a"], ["dup", "b"]] }));
                ids.push(id.as_str().unwrap().to_string());
            }
            ui.cli(&format!("XGROUP CREATE {} grp 0", key)).unwrap();
            let d = ui.ok("get_key_detail", json!({ "key": key }));
            assert_eq!(d["value"]["type"], "Stream", "{}", url);
            let data = &d["value"]["data"];
            assert_eq!((data["length"].as_u64(), d["size"].as_u64()), (Some(130), Some(130)));
            assert_eq!(data["entries"].as_array().unwrap().len(), 100);
            assert_eq!(data["entries"][0]["id"], ids[129]);
            // Repeated fields are kept in order.
            assert_eq!(data["entries"][0]["fields"], json!([["n", "129"], ["dup", "a"], ["dup", "b"]]));
            let g = &data["groups"][0];
            assert_eq!(g["name"], "grp");
            if major >= 7 {
                assert_eq!(g["lag"], 130, "{} {}", url, g);
            } else {
                assert!(g["lag"].is_null() && g["entries_read"].is_null(), "{} {}", url, g);
            }
            let page = ui.ok("get_stream_entries", json!({ "key": key, "before": data["next_before"], "count": 50 }));
            let older = page["entries"].as_array().unwrap();
            assert_eq!(older.len(), 30);
            assert_eq!(older[0]["id"], ids[29]);
            assert!(page["next_before"].is_null());
            assert_eq!(ui.ok("stream_delete", json!({ "key": key, "ids": [ids[0], ids[1], "0-1"] })), 2);
            ui.ok("stream_add", json!({ "key": key, "fields": [["x", "y"]], "maxlen": 10 }));
            let len = ui.cli(&format!("XLEN {}", key)).unwrap();
            let len: u64 = len.as_str().unwrap().trim_start_matches("(integer) ").parse().unwrap();
            assert!(len < 129, "MAXLEN ~ 10 trims (approximately): {} on {}", len, url);
            ui.cli(&format!("DEL {}", key)).unwrap();
        }
        eprintln!("streams ok on {} ({}, Redis {})", url, mode, major);
    }
}

// ─── Secrets ────────────────────────────────────────────────────────────────

/// Touches the real OS keychain (REDIS_MANAGER_KEYCHAIN_TEST=1), only with ids
/// created here; connects to the password-protected master of the senior env.
#[test]
fn secrets_never_reach_the_webview() {
    if env("REDIS_MANAGER_KEYCHAIN_TEST").is_none() {
        return;
    }
    let _keychain = keychain_lock();
    let ui = ui();
    let id = format!("qasecret{}", std::process::id());
    let copy = format!("{}copy", id);
    let ids = [id.clone(), format!("{}__ssh", id), format!("{}__sentinel", id), copy.clone(), format!("{}__ssh", copy)];
    // Remove the test's keychain entries even when an assertion fails.
    struct Cleanup<'a>(&'a Ui, Vec<String>);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            for i in &self.1 {
                let _ = self.0.call("secret_delete", json!({ "id": i }));
            }
        }
    }
    let _cleanup = Cleanup(&ui, ids.to_vec());
    let secret = env("RM_IT_SENTINEL_MASTER_PASSWORD").unwrap_or_else(|| format!("qa-not-a-password-{}", std::process::id()));
    // Secrets are stored for the connection they belong to.
    let master_target = json!({ "url": "127.0.0.1:6411" });
    let ssh_target = json!({ "url": "127.0.0.1:6411", "options": { "ssh": { "host": "127.0.0.1", "port": 2202, "username": "tester" } } });
    ui.ok("secret_store", json!({ "id": id, "secret": secret, "target": master_target }));
    ui.ok("secret_store", json!({ "id": ids[1], "secret": "ssh-secret-qa", "target": ssh_target }));
    assert_eq!(ui.ok("secret_exists", json!({ "id": id })), true);
    assert_eq!(ui.ok("secret_copy", json!({ "from": id, "to": copy })), true);
    assert_eq!(ui.ok("secret_copy", json!({ "from": ids[1], "to": ids[4] })), true);
    assert_eq!(ui.ok("secret_copy", json!({ "from": ids[2], "to": format!("{}__sentinel", copy) })), false, "nothing to copy");
    // Invalid ids never reach the keychain.
    assert!(ui.call("secret_store", json!({ "id": "../x", "secret": "s" })).is_err());

    let mut replies = Vec::new();
    if let Some(master) = env("RM_IT_SENTINEL").and(Some("127.0.0.1:6411".to_string())).filter(|_| env("RM_IT_SENTINEL_MASTER_PASSWORD").is_some()) {
        // The backend reads the password itself: the webview only says "use the saved one".
        replies.push(ui.ok("connect_redis", json!({ "id": id, "name": "s", "url": master, "useSavedPassword": true })));
        replies.push(ui.ok("test_connection", json!({ "url": master, "savedId": id })));
        for (c, a) in [
            ("get_connections", json!({})),
            ("get_server_info", json!({})),
            ("get_keyspace", json!({})),
            ("scan_keys", json!({ "pattern": "*", "cursor": "0", "count": 100 })),
        ] {
            replies.push(ui.ok(c, a));
        }
        // Without useSavedPassword the backend does not read the keychain, and
        // connecting without the password fails right away (PING after open).
        let err = ui.call("connect_redis", json!({ "id": copy, "name": "c", "url": master })).unwrap_err();
        assert!(err.contains("NOAUTH") && err.contains("requires authentication"), "{}", err);
        assert!(ui.call("test_connection", json!({ "url": master })).unwrap_err().contains("NOAUTH"));
        ui.ok("disconnect_redis", json!({ "id": id }));
    }
    for (c, a) in [("secret_exists", json!({ "id": id })), ("secret_copy", json!({ "from": id, "to": copy }))] {
        replies.push(ui.ok(c, a));
    }
    let all = serde_json::to_string(&replies).unwrap();
    assert!(!all.contains(&secret) && !all.contains("ssh-secret-qa"), "a command returned a stored secret");

    for i in &ids {
        ui.ok("secret_delete", json!({ "id": i }));
        assert_eq!(ui.ok("secret_exists", json!({ "id": i })), false, "{} left in the keychain", i);
    }
}

/// A "rogue server" on 127.0.0.1:0 that records every connection and what the
/// client sent first. `finish()` collects them once the IPC calls returned.
struct Rogue {
    listener: std::net::TcpListener,
    addr: std::net::SocketAddr,
}

impl Rogue {
    fn new() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        Rogue { listener, addr }
    }

    /// (connections accepted, bytes received)
    fn finish(&self) -> (usize, String) {
        use std::io::Read;
        let (mut n, mut got) = (0, String::new());
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until {
            match self.listener.accept() {
                Ok((mut s, _)) => {
                    n += 1;
                    s.set_nonblocking(false).unwrap();
                    s.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
                    let mut buf = vec![0u8; 4096];
                    let r = s.read(&mut buf).unwrap_or(0);
                    got.push_str(&String::from_utf8_lossy(&buf[..r]));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        (n, got)
    }
}

/// Saved secrets (Redis password, SSH password / passphrase, sentinel password)
/// are bound to the target they were stored for: a webview script that names a
/// saved id with another host gets a refusal, and the backend opens no socket.
/// Only keychain ids created and deleted here (REDIS_MANAGER_KEYCHAIN_TEST=1).
#[test]
fn saved_password_is_only_sent_to_its_own_server() {
    if env("REDIS_MANAGER_KEYCHAIN_TEST").is_none() {
        return;
    }
    let _keychain = keychain_lock();
    let ui = ui();
    let id = format!("qaexfil{}", std::process::id());
    let (ssh_id, sent_id) = (format!("{}__ssh", id), format!("{}__sentinel", id));
    struct Cleanup<'a>(&'a Ui, Vec<String>);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            for i in &self.1 {
                let _ = self.0.call("secret_delete", json!({ "id": i }));
            }
        }
    }
    let _cleanup = Cleanup(&ui, vec![id.clone(), ssh_id.clone(), sent_id.clone()]);
    let canary = format!("exfil-canary-{}", std::process::id());
    // The real connection (never contacted by this test).
    let bastion = json!({ "host": "bastion.invalid", "port": 22, "username": "ops" });
    let real = json!({ "url": "redis.invalid:6379", "options": { "ssh": bastion, "sentinel": { "masterName": "m" } } });
    for i in [&id, &ssh_id, &sent_id] {
        ui.ok("secret_store", json!({ "id": i, "secret": canary, "target": real }));
    }

    let rogue = Rogue::new();
    let r = rogue.addr.to_string();
    let rogue_ssh = json!({ "host": "127.0.0.1", "port": rogue.addr.port(), "username": "ops" });
    let attempts = [
        // Redis password to another host, through both commands.
        ("test_connection", json!({ "url": r, "savedId": id }), "Saved password belongs to a different server"),
        ("connect_redis", json!({ "id": id, "name": "x", "url": r, "useSavedPassword": true }), "Saved password belongs to a different server"),
        // Same host, but the TLS / user / SSH hop differ (downgrade or detour).
        ("test_connection", json!({ "url": "redis.invalid:6379", "savedId": id, "options": { "tls": { "skipVerify": true } } }), "different server"),
        ("test_connection", json!({ "url": "redis.invalid:6379", "savedId": id, "username": "other" }), "different server"),
        ("test_connection", json!({ "url": "redis.invalid:6379", "savedId": id, "options": { "ssh": rogue_ssh } }), "different"),
        // SSH secret to another SSH server (Redis password typed, so only the SSH one is saved).
        ("test_connection", json!({ "url": "redis.invalid:6379", "password": "typed", "savedId": id, "options": { "ssh": rogue_ssh } }), "different SSH server"),
        // Sentinel secret to other sentinels.
        ("test_connection", json!({ "url": r, "password": "typed", "savedId": id, "options": { "sentinel": { "masterName": "m" } } }), "different sentinels"),
        ("test_connection", json!({ "url": "redis.invalid:6379", "password": "typed", "savedId": id, "options": { "sentinel": { "masterName": "other" } } }), "different sentinels"),
    ];
    for (cmd, args, want) in attempts {
        let shown = args.to_string();
        let err = ui.call(cmd, args).expect_err(&format!("{} {} must be refused", cmd, shown));
        assert!(err.contains(want), "{} {}: {}", cmd, shown, err);
    }
    // Stored without a target: never released.
    ui.ok("secret_store", json!({ "id": id, "secret": canary }));
    assert!(ui.call("test_connection", json!({ "url": r, "savedId": id })).is_err());

    // The webview cannot move a secret by itself: without the native confirmation
    // (absent here) or when the user declines, nothing changes.
    ui.ok("secret_store", json!({ "id": id, "secret": canary, "target": real }));
    let rebind = json!({ "items": [{ "id": id, "target": { "url": r } }] });
    assert!(ui.call("secret_rebind", rebind.clone()).unwrap_err().contains("re-enter"));
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let declining = {
        let asked = asked.clone();
        ui_with(move |b| b.manage(redis_manager_lib::RebindConfirmer::new(move |m| { asked.lock().unwrap().push(m); false })))
    };
    assert!(declining.call("secret_rebind", rebind.clone()).unwrap_err().contains("kept for the previous server"));
    assert!(asked.lock().unwrap()[0].contains(&r), "the dialog names the new server");
    let err = ui.call("test_connection", json!({ "url": r, "savedId": id })).unwrap_err();
    assert!(err.contains("different server"), "{}", err);
    // Legacy binding never re-binds a bound secret.
    assert_eq!(ui.ok("secret_bind_legacy", json!({ "id": id, "target": { "url": r } })), false);

    let (connections, received) = rogue.finish();
    assert!(!received.contains(&canary), "a stored secret was sent to an arbitrary host: {:?}", received);
    assert_eq!(connections, 0, "the backend must refuse before connecting anywhere");

    // Confirmed by the user (native dialog): the secret follows the edited connection.
    let rogue = Rogue::new();
    let moved = json!({ "items": [{ "id": id, "target": { "url": rogue.addr.to_string() } }] });
    let approving = ui_with(|b| b.manage(redis_manager_lib::RebindConfirmer::new(|_| true)));
    assert_eq!(approving.ok("secret_rebind", moved.clone()), true);
    assert_eq!(approving.ok("secret_rebind", moved), false, "already bound there: no second dialog");
    let _ = ui.call("test_connection", json!({ "url": rogue.addr.to_string(), "savedId": id }));
    let (_, received) = rogue.finish();
    assert!(received.contains(&canary), "a re-bound secret is used for its new server: {:?}", received);
}

/// TLS through an SSH tunnel verifies the certificate against the Redis host
/// name (not the local forward address).
/// RM_IT_QA_TLS_VIA_SSH=<redis host:port as seen from the sshd, cert issued for that
/// host name by RM_IT_TLS_DIR/ca.crt>, with the senior SSH env.
#[test]
fn tls_through_ssh_verifies_the_redis_host_name() {
    let (Some(target), Some(dir), Some(ssh), Some(user), Some(key)) =
        (env("RM_IT_QA_TLS_VIA_SSH"), env("RM_IT_TLS_DIR"), env("RM_IT_SSH"), env("RM_IT_SSH_USER"), env("RM_IT_SSH_KEY"))
    else {
        return;
    };
    let (host, port) = host_port(&ssh);
    let ui = ui();
    let _ = ui.call("ssh_forget_host_key", json!({ "host": host, "port": port }));
    let ssh = json!({ "host": host, "port": port, "username": user, "privateKeyPath": key });
    // skip-verify works (the tunnel and TLS are fine)...
    ui.connect("insecure", &target, json!({ "ssh": ssh, "tls": { "skipVerify": true } }));
    // ...but a CA-verified connection to the right host name must work too.
    let verified = ui.call("connect_redis", json!({ "id": "v", "name": "v", "url": target, "options": { "ssh": ssh, "tls": { "caFile": format!("{}/ca.crt", dir) } } }));
    assert!(verified.is_ok(), "{:?}", verified);
}

/// Upgrade from v0.2.0: the keychain holds a plain password (no binding). It is
/// unusable until the start-up pass binds it to its saved connection; then the
/// connection works, and a second (or a crafted) legacy bind moves nothing.
/// Plus the native rebind dialog: it names the host really connected to, and a
/// list naming one secret twice is refused before any dialog.
/// Only keychain ids created and deleted here (REDIS_MANAGER_KEYCHAIN_TEST=1);
/// the upgrade part also needs the senior env's password-protected master
/// (127.0.0.1:6411, RM_IT_SENTINEL_MASTER_PASSWORD).
#[test]
fn legacy_secret_upgrade_and_rebind_dialog() {
    if env("REDIS_MANAGER_KEYCHAIN_TEST").is_none() {
        return;
    }
    let _keychain = keychain_lock();
    let ui = ui();
    let id = format!("qalegacy{}", std::process::id());
    let other = format!("{}b", id);
    struct Cleanup<'a>(&'a Ui, Vec<String>);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            for i in &self.1 {
                let _ = self.0.call("secret_delete", json!({ "id": i }));
            }
        }
    }
    let _cleanup = Cleanup(&ui, vec![id.clone(), other.clone()]);
    // What v0.2.0 wrote: the bare password under the same keychain name.
    let write_plain = |id: &str, pw: &str| {
        keyring::Entry::new("com.redis-manager.app", &format!("connection:{}", id)).unwrap().set_password(pw).unwrap();
    };

    // Rebind dialog: what it shows, and duplicates.
    let canary = format!("dialog-canary-{}", std::process::id());
    ui.ok("secret_store", json!({ "id": id, "secret": canary, "target": { "url": "prod.internal:6379" } }));
    ui.ok("secret_store", json!({ "id": other, "secret": canary, "target": { "url": "prod.internal:6379" } }));
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let declining = {
        let asked = asked.clone();
        ui_with(move |b| b.manage(redis_manager_lib::RebindConfirmer::new(move |m| { asked.lock().unwrap().push(m); false })))
    };
    let spoof = "redis://prod.internal:6379@evil.invalid:6379";
    assert!(declining.call("secret_rebind", json!({ "items": [{ "id": id, "target": { "url": spoof } }] })).is_err());
    let shown = asked.lock().unwrap().pop().expect("dialog shown");
    assert!(shown.contains("evil.invalid:6379") && !shown.contains("prod.internal"), "dialog must name the real host: {}", shown);
    let dup = json!({ "items": [
        { "id": id, "target": { "url": "prod.internal:6380" } },
        { "id": other, "target": { "url": "prod.internal:6380" } },
        { "id": id, "target": { "url": "evil.invalid:6379" } },
    ] });
    let err = declining.call("secret_rebind", dup).unwrap_err();
    assert!(err.contains("one server only"), "{}", err);
    assert!(asked.lock().unwrap().is_empty(), "no dialog for a list naming a secret twice");

    let Some(master_pw) = env("RM_IT_SENTINEL_MASTER_PASSWORD") else { return };
    let master = "127.0.0.1:6411";
    let saved = json!({ "url": master });
    write_plain(&id, &master_pw);
    assert_eq!(ui.ok("secret_exists", json!({ "id": id })), true);
    // Before the start-up pass: refused with a clear message, never sent anywhere.
    let connect = json!({ "id": id, "name": "legacy", "url": master, "useSavedPassword": true });
    let err = ui.call("connect_redis", connect.clone()).unwrap_err();
    assert!(err.contains("not linked to a server yet"), "{}", err);
    // The start-up pass (bindLegacySecrets) binds it to the saved connection's own target...
    assert_eq!(ui.ok("secret_bind_legacy", json!({ "id": id, "target": saved })), true);
    // ...and the saved connection works.
    ui.ok("connect_redis", connect);
    ui.ok("set_active_connection", json!({ "id": id }));
    assert!(ui.cli("DBSIZE").is_ok());
    ui.ok("disconnect_redis", json!({ "id": id }));
    // Repeating it (a second start, or a script with another target) moves nothing.
    let rogue = Rogue::new();
    let r = rogue.addr.to_string();
    assert_eq!(ui.ok("secret_bind_legacy", json!({ "id": id, "target": saved })), false);
    assert_eq!(ui.ok("secret_bind_legacy", json!({ "id": id, "target": { "url": r } })), false);
    let err = ui.call("test_connection", json!({ "url": r, "savedId": id })).unwrap_err();
    assert!(err.contains("different server"), "{}", err);
    let (connections, received) = rogue.finish();
    assert!(connections == 0 && !received.contains(&master_pw), "{} {:?}", connections, received);
    // Still bound to the master after all that.
    assert!(ui.call("test_connection", json!({ "url": master, "savedId": id })).is_ok());
}

/// Keychain calls made at the same time (several connections opening, a save
/// while another connects) must not see "no entry" for a secret that exists, or
/// leave a deleted secret behind. Windows' credential store answers "not found"
/// at random to concurrent calls from one process unless they are serialised.
/// Only keychain ids created and deleted here (REDIS_MANAGER_KEYCHAIN_TEST=1).
#[test]
fn keychain_survives_concurrent_commands() {
    if env("REDIS_MANAGER_KEYCHAIN_TEST").is_none() {
        return;
    }
    let _keychain = keychain_lock();
    let pid = std::process::id();
    let workers: Vec<_> = (0..8)
        .map(|t| {
            std::thread::spawn(move || {
                let ui = ui();
                let mut errors = Vec::new();
                for i in 0..40 {
                    let id = format!("qaconc{}t{}i{}", pid, t, i);
                    let target = json!({ "url": "redis.invalid:6379" });
                    ui.ok("secret_store", json!({ "id": id, "secret": "v", "target": target }));
                    for _ in 0..3 {
                        if ui.ok("secret_exists", json!({ "id": id })) != true {
                            errors.push(format!("{}: saved secret not found", id));
                        }
                    }
                    ui.ok("secret_delete", json!({ "id": id }));
                    if ui.ok("secret_exists", json!({ "id": id })) != false {
                        errors.push(format!("{}: deleted secret still there", id));
                        let _ = ui.call("secret_delete", json!({ "id": id }));
                    }
                }
                errors
            })
        })
        .collect();
    let mut errors: Vec<String> = workers.into_iter().flat_map(|w| w.join().unwrap()).collect();
    // Checked again one at a time (reliable): nothing may be left behind.
    let ui = ui();
    for t in 0..8 {
        for i in 0..40 {
            let id = format!("qaconc{}t{}i{}", pid, t, i);
            if ui.ok("secret_exists", json!({ "id": id })) != false {
                errors.push(format!("{}: left in the keychain after secret_delete", id));
                ui.ok("secret_delete", json!({ "id": id }));
            }
        }
    }
    assert!(errors.is_empty(), "{} keychain errors under concurrency, e.g. {:?}", errors.len(), &errors[..errors.len().min(4)]);
}

// ─── Export ─────────────────────────────────────────────────────────────────

/// CSV rows (RFC 4180, quoted fields may hold line breaks), BOM stripped.
fn parse_csv(path: &std::path::Path) -> Vec<Vec<String>> {
    let body = std::fs::read(path).unwrap();
    assert!(body.starts_with(b"\xEF\xBB\xBF"), "CSV starts with a UTF-8 BOM");
    let s = String::from_utf8(body[3..].to_vec()).unwrap();
    let (mut rows, mut row, mut field) = (Vec::new(), Vec::new(), String::new());
    let (mut quoted, mut chars) = (false, s.chars().peekable());
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => { chars.next(); field.push('"'); }
            (true, '"') => quoted = false,
            (true, c) => field.push(c),
            (false, '"') => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut field)),
            (false, '\r') if chars.peek() == Some(&'\n') => {
                chars.next();
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (false, c) => field.push(c),
        }
    }
    assert!(row.is_empty() && field.is_empty(), "CSV ends with CRLF");
    rows
}

/// Each key type, sized past one read chunk (1000), exported through the
/// handler as the webview does; the save dialog is replaced by a fixed path.
#[test]
fn export_writes_every_type() {
    let Some(url) = qa_url() else { return };
    let _l = qa_lock();
    let dir = std::env::temp_dir().join(format!("rm-qa-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let target: std::sync::Arc<std::sync::Mutex<Option<std::path::PathBuf>>> = Default::default();
    let pick = target.clone();
    let ui = ui_with(move |b| {
        b.manage(redis_manager_lib::SavePathPicker::new(move |_req| pick.lock().unwrap().clone()))
    });
    let mut con = block_on(direct(&url, 0));
    block_on(async {
        redis::cmd("FLUSHALL").query_async::<()>(&mut con).await.unwrap();
        let lua = |script: &str| redis::cmd("EVAL").arg(script).arg(0).clone();
        run_cmds(&con, &[
            lua("for i=0,2499 do redis.call('RPUSH','qa:list','item-'..i) end"),
            lua("for i=0,2499 do redis.call('HSET','qa:hash','f'..i,'v'..i) end"),
            lua("for i=0,1499 do redis.call('SADD','qa:set','m'..i) end"),
            lua("for i=0,1199 do redis.call('ZADD','qa:zset',i,'z'..i) end"),
            cmd(&["ZADD", "qa:zset", "+inf", "top"]),
            lua("for i=1,2100 do if i % 2 == 0 then redis.call('XADD','qa:stream',i..'-0','a',i,'b','x') else redis.call('XADD','qa:stream',i..'-0','a',i,'c','y') end end"),
            cmd(&["SET", "qa:str", "Tiếng Việt, \"quoted\"\nline 2"]),
            cmd(&["SET", "qa:json", r#"[{"id":1,"name":"An"},{"id":2,"name":"Bình","vip":true}]"#]),
            cmd(&["SET", "qa:long", &"x".repeat(40_000)]),
        ]).await;
    });
    let before = block_on(snapshot(&mut con));
    // Export is a read: allowed on a read-only connection.
    ui.connect("qa", &url, json!({ "readOnly": true }));

    let export = |key: &str, format: &str| -> (Value, std::path::PathBuf) {
        let path = dir.join(format!("{}.{}", key.replace(':', "_"), format));
        *target.lock().unwrap() = Some(path.clone());
        let r = ui.ok("export_key", json!({ "key": key, "format": format }));
        assert!(path.exists(), "{} written", path.display());
        assert!(!dir.join(format!("{}.{}.part", key.replace(':', "_"), format)).exists(), "no .part left behind");
        (r, path)
    };

    let (r, p) = export("qa:list", "csv");
    let rows = parse_csv(&p);
    assert_eq!(r["rows"], 2500);
    assert_eq!(rows[0], ["index", "value"]);
    assert_eq!(rows[1], ["0", "item-0"]);
    assert_eq!(rows[2500], ["2499", "item-2499"]);

    let (r, p) = export("qa:hash", "csv");
    let rows = parse_csv(&p);
    assert_eq!((r["rows"].as_u64(), rows.len()), (Some(2500), 2501));
    assert_eq!(rows[0], ["field", "value"]);
    let fields: HashSet<&String> = rows[1..].iter().map(|r| &r[0]).collect();
    assert_eq!(fields.len(), 2500, "every field once");
    assert!(rows[1..].iter().all(|r| r[1] == format!("v{}", &r[0][1..])));

    let (r, p) = export("qa:set", "csv");
    assert_eq!(r["rows"], 1500);
    let rows = parse_csv(&p);
    assert_eq!(rows[0], ["member"]);
    assert_eq!(rows[1..].iter().map(|r| &r[0]).collect::<HashSet<_>>().len(), 1500);

    let (r, p) = export("qa:zset", "csv");
    let rows = parse_csv(&p);
    assert_eq!(r["rows"], 1201);
    assert_eq!(rows[0], ["rank", "member", "score"]);
    assert_eq!(rows[1], ["0", "z0", "0"]);
    assert_eq!(rows[1201], ["1200", "top", "inf"]);

    let (r, p) = export("qa:stream", "csv");
    let rows = parse_csv(&p);
    assert_eq!(r["rows"], 2100);
    assert_eq!(rows[0], ["id", "time (UTC)", "a", "c", "b"]);
    assert_eq!(rows[1], ["1-0", "1970-01-01T00:00:00.001Z", "1", "y", ""]);
    assert_eq!(rows[2100], ["2100-0", "1970-01-01T00:00:02.100Z", "2100", "", "x"]);

    let (_, p) = export("qa:str", "csv");
    assert_eq!(parse_csv(&p), vec![vec!["value".to_string()], vec!["Tiếng Việt, \"quoted\"\nline 2".to_string()]]);

    let (r, p) = export("qa:json", "csv");
    assert_eq!(r["columns"], json!(["id", "name", "vip"]));
    assert_eq!(parse_csv(&p)[2], ["2", "Bình", "true"]);

    // Excel: same layouts; cells past 32,767 characters are cut and counted.
    for key in ["qa:list", "qa:hash", "qa:set", "qa:zset", "qa:stream", "qa:str", "qa:json"] {
        let (r, p) = export(key, "xlsx");
        assert_eq!((r["sheets"].as_u64(), r["truncated_cells"].as_u64()), (Some(1), Some(0)), "{}", key);
        assert!(std::fs::read(&p).unwrap().starts_with(b"PK"));
    }
    let (r, _) = export("qa:long", "xlsx");
    assert_eq!(r["truncated_cells"], 1);
    let (r, p) = export("qa:long", "csv");
    assert_eq!((r["truncated_cells"].as_u64(), parse_csv(&p)[1][0].len()), (Some(0), 40_000));

    // Closing the dialog writes nothing; a missing key fails cleanly.
    *target.lock().unwrap() = None;
    assert!(ui.ok("export_key", json!({ "key": "qa:list", "format": "csv" })).is_null());
    *target.lock().unwrap() = Some(dir.join("x.csv"));
    assert!(ui.call("export_key", json!({ "key": "qa:nope", "format": "csv" })).unwrap_err().contains("does not exist"));
    assert!(!dir.join("x.csv").exists() && !dir.join("x.csv.part").exists());

    // The webview cannot choose the path.
    *target.lock().unwrap() = Some(dir.join("chosen.csv"));
    ui.ok("export_key", json!({ "key": "qa:str", "format": "csv", "path": "C:/Windows/evil.csv" }));
    assert!(dir.join("chosen.csv").exists());

    assert_eq!(block_on(snapshot(&mut con)), before, "export modified data");
    if env("RM_IT_KEEP_EXPORTS").is_none() {
        let _ = std::fs::remove_dir_all(&dir);
    } else {
        eprintln!("exports kept in {}", dir.display());
    }
    block_on(redis::cmd("FLUSHALL").query_async::<()>(&mut con)).unwrap();
}
