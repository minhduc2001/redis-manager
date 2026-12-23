//! BullMQ / Bull queue viewer.
//!
//! Reads (discovery, counts, job lists, job detail) use plain commands, grouped
//! per hash slot so they also work on a cluster whose queue keys are spread
//! over several nodes. Writes reproduce BullMQ's own semantics by running the
//! official BullMQ v5 Lua scripts (vendored in `bullmq_lua/`), and only after
//! the backend has checked, from the queue's own `meta` hash, that the queue
//! is a BullMQ 5.x queue whose keys share one hash slot.

use crate::redis_client::{RedisConnection, RedisState};
use futures::StreamExt;
use redis::aio::MultiplexedConnection;
use redis::{Cmd, Script, Value};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::State;

// ─── Types ──────────────────────────────────────────────────────────────────

/// A queue is identified by its key prefix and name: keys are `<prefix>:<name>:<suffix>`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub struct QueueRef {
    pub prefix: String,
    pub name: String,
}

impl QueueRef {
    /// `<prefix>:<name>:`, what BullMQ calls `queue.toKey('')`.
    fn base(&self) -> String {
        format!("{}:{}:", self.prefix, self.name)
    }
    fn key(&self, suffix: &str) -> String {
        format!("{}:{}:{}", self.prefix, self.name, suffix)
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct QueueInfo {
    pub prefix: String,
    pub name: String,
    /// "bullmq" or "bull" (legacy Bull 3/4, always read-only).
    pub kind: String,
    /// `version` field of the meta hash, e.g. "bullmq:5.12.0".
    pub version: Option<String>,
    /// Whether write actions are available for this queue.
    pub actions: bool,
    /// Why actions are disabled (when they are).
    pub actions_note: Option<String>,
}

#[derive(Serialize)]
pub struct DiscoverResult {
    /// "0" once the whole keyspace has been scanned.
    pub cursor: String,
    /// Queues confirmed in this round (the UI merges rounds).
    pub queues: Vec<QueueInfo>,
}

#[derive(Serialize, Default, Debug, PartialEq)]
pub struct QueueCounts {
    pub prefix: String,
    pub name: String,
    pub wait: u64,
    pub active: u64,
    pub paused: u64,
    pub prioritized: u64,
    pub delayed: u64,
    pub waiting_children: u64,
    pub completed: u64,
    pub failed: u64,
    pub is_paused: bool,
}

#[derive(Serialize, Debug)]
pub struct JobSummary {
    pub id: String,
    /// False when the id is listed but its job hash is gone.
    pub exists: bool,
    pub name: Option<String>,
    pub timestamp: Option<i64>,
    pub processed_on: Option<i64>,
    pub finished_on: Option<i64>,
    pub attempts_made: Option<i64>,
    pub attempts_started: Option<i64>,
    pub progress: Option<String>,
    pub failed_reason: Option<String>,
    pub delay: Option<i64>,
    pub priority: Option<i64>,
    /// Sorted-set score (finish time, due time × 4096, priority score…).
    pub score: Option<f64>,
}

#[derive(Serialize)]
pub struct JobPage {
    pub total: u64,
    pub start: u64,
    pub jobs: Vec<JobSummary>,
}

#[derive(Serialize)]
pub struct JobField {
    pub field: String,
    pub value: String,
}

#[derive(Serialize)]
pub struct JobDetail {
    pub id: String,
    /// Raw key of the job hash.
    pub key: String,
    /// wait / active / paused / prioritized / delayed / waiting-children / completed / failed / unknown
    pub state: String,
    pub fields: Vec<JobField>,
    /// Fields whose value was cut to `MAX_FIELD_BYTES`.
    pub truncated: Vec<String>,
    /// Newest log lines (at most `MAX_LOG_LINES`), oldest first.
    pub logs: Vec<String>,
    pub logs_total: u64,
}

// ─── Tunables ───────────────────────────────────────────────────────────────

/// `*:meta` (BullMQ) and `*:id` (BullMQ and Bull) are matched with one glob;
/// the exact suffix is checked afterwards.
const DISCOVER_MATCH: &str = "*:[im][de]*";
const LUA_SCAN_COUNT: u64 = 1000;
const LUA_SCAN_STEPS: u64 = 10;
const NATIVE_SCAN_COUNT: u64 = 2000;
const SCAN_TIME_BUDGET: Duration = Duration::from_millis(1500);

/// Job list page size limit.
const MAX_PAGE: u64 = 500;
const MAX_FIELD_BYTES: usize = 256 * 1024;
const MAX_FAILED_REASON: usize = 400;
const MAX_LOG_LINES: i64 = 200;
/// Jobs removed per atomic clean call (BullMQ's own client uses up to 10k;
/// smaller calls keep the server responsive).
const CLEAN_BATCH: u64 = 1000;
const MAX_CLEAN_LIMIT: u64 = 100_000;
/// Commands per pipeline.
const PIPE_CHUNK: usize = 1000;

pub const LIST_STATES: [&str; 3] = ["wait", "active", "paused"];
pub const ZSET_STATES: [&str; 5] = ["prioritized", "delayed", "waiting-children", "completed", "failed"];

// ─── Lua ────────────────────────────────────────────────────────────────────

const LUA_DISCOVER: &str = r#"
local cur = ARGV[1]
local pat = ARGV[2]
local hint = tonumber(ARGV[3])
local steps = tonumber(ARGV[4])
local out = {}
local i = 0
repeat
    i = i + 1
    local r = redis.call('SCAN', cur, 'MATCH', pat, 'COUNT', hint)
    cur = tostring(r[1])
    local batch = r[2]
    for j = 1, #batch do
        local k = batch[j]
        if string.sub(k, -5) == ':meta' or string.sub(k, -3) == ':id' then
            out[#out + 1] = k
        end
    end
until cur == '0' or i >= steps
return {cur, out}
"#;

// Official BullMQ 5 scripts (MIT, see bullmq_lua/LICENSE-bullmq.txt).
const LUA_REPROCESS_JOB: &str = include_str!("bullmq_lua/reprocessJob-8.lua");
const LUA_PROMOTE: &str = include_str!("bullmq_lua/promote-9.lua");
const LUA_REMOVE_JOB: &str = include_str!("bullmq_lua/removeJob-2.lua");
const LUA_PAUSE: &str = include_str!("bullmq_lua/pause-7.lua");
const LUA_CLEAN_JOBS_IN_SET: &str = include_str!("bullmq_lua/cleanJobsInSet-3.lua");

/// Prepended to removeJob: never remove a job that sits in the active list,
/// even when its lock has expired (a stalled job is about to be re-queued by
/// the workers' stalled checker). BullMQ itself only checks the lock.
const LUA_REMOVE_ACTIVE_GUARD: &str = r#"
do
    local activeKey = ARGV[3] .. "active"
    local ok, pos = pcall(redis.call, "LPOS", activeKey, ARGV[1])
    if ok then
        if pos then return -9 end
    else
        local items = redis.call("LRANGE", activeKey, 0, -1)
        for _, v in ipairs(items) do
            if v == ARGV[1] then return -9 end
        end
    end
end
"#;

fn script(cell: &'static OnceLock<Script>, src: &'static str) -> &'static Script {
    cell.get_or_init(|| Script::new(src))
}

fn discover_script() -> &'static Script {
    static S: OnceLock<Script> = OnceLock::new();
    script(&S, LUA_DISCOVER)
}
fn reprocess_script() -> &'static Script {
    static S: OnceLock<Script> = OnceLock::new();
    script(&S, LUA_REPROCESS_JOB)
}
fn promote_script() -> &'static Script {
    static S: OnceLock<Script> = OnceLock::new();
    script(&S, LUA_PROMOTE)
}
fn remove_script() -> &'static Script {
    static S: OnceLock<Script> = OnceLock::new();
    S.get_or_init(|| Script::new(&format!("{}\n{}", LUA_REMOVE_ACTIVE_GUARD, LUA_REMOVE_JOB)))
}
fn pause_script() -> &'static Script {
    static S: OnceLock<Script> = OnceLock::new();
    script(&S, LUA_PAUSE)
}
fn clean_script() -> &'static Script {
    static S: OnceLock<Script> = OnceLock::new();
    script(&S, LUA_CLEAN_JOBS_IN_SET)
}

// ─── Helpers ────────────────────────────────────────────────────────────────

fn e2s(e: redis::RedisError) -> String {
    e.to_string()
}

fn is_connection_error(e: &redis::RedisError) -> bool {
    e.is_io_error() || e.is_timeout() || e.is_connection_dropped() || e.is_connection_refusal()
}

fn v_str(v: &Value) -> Option<String> {
    match v {
        Value::BulkString(b) => Some(String::from_utf8_lossy(b).into_owned()),
        Value::SimpleString(s) => Some(s.clone()),
        Value::VerbatimString { text, .. } => Some(text.clone()),
        Value::Int(i) => Some(i.to_string()),
        Value::Double(d) => Some(d.to_string()),
        Value::Okay => Some("OK".to_string()),
        _ => None,
    }
}

fn v_u64(v: &Value) -> u64 {
    match v {
        Value::Int(i) => (*i).max(0) as u64,
        other => v_str(other).and_then(|s| s.parse().ok()).unwrap_or(0),
    }
}

/// Timestamps / counters are stored as decimal strings (sometimes floats).
fn v_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Int(i) => Some(*i),
        other => v_str(other).and_then(|s| {
            let s = s.trim();
            s.parse::<i64>().ok().or_else(|| s.parse::<f64>().ok().map(|f| f as i64))
        }),
    }
}

fn truncate_chars(s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// True when every key starting with `base` hashes to the same cluster slot,
/// i.e. `base` contains a complete, non-empty `{hash tag}` (Redis only looks
/// at the first `{`).
pub fn has_hash_tag(base: &str) -> bool {
    match base.find('{') {
        Some(open) => match base[open + 1..].find('}') {
            Some(len) => len > 0,
            None => false,
        },
        None => false,
    }
}

/// Splits `<prefix>:<name>` (base without the trailing colon). BullMQ queue
/// names cannot contain ':', prefixes can, so split at the last colon.
fn split_base(base: &str) -> Option<QueueRef> {
    let (prefix, name) = base.rsplit_once(':')?;
    if prefix.is_empty() || name.is_empty() {
        return None;
    }
    Some(QueueRef { prefix: prefix.to_string(), name: name.to_string() })
}

/// Parses the meta `version` field ("bullmq:5.12.0", "bullmq-pro:7.3.0").
fn parse_version(v: &str) -> Option<(&str, u32)> {
    let (lib, ver) = v.split_once(':')?;
    let major = ver.trim().trim_start_matches('v').split('.').next()?.parse().ok()?;
    Some((lib, major))
}

/// Whether the write actions (which run BullMQ 5 scripts) may be used.
pub fn action_support(kind: &str, version: Option<&str>, cluster: bool, base: &str) -> Result<(), String> {
    if kind != "bullmq" {
        return Err("Legacy Bull queue: shown read-only.".to_string());
    }
    let Some(v) = version else {
        return Err("Unknown BullMQ version (no 'version' field in the queue meta): actions are disabled so workers cannot be broken.".to_string());
    };
    match parse_version(v) {
        Some(("bullmq", 5)) => {}
        Some(("bullmq", major)) => {
            return Err(format!("{}: actions are only implemented for BullMQ 5.x (major {} detected).", v, major))
        }
        Some((lib, _)) => return Err(format!("{}: actions are not supported for '{}'.", v, lib)),
        None => return Err(format!("Unrecognised version '{}': actions are disabled.", v)),
    }
    if cluster && !has_hash_tag(base) {
        return Err("Cluster mode and the queue prefix has no {hash tag}: its keys live in different slots, so BullMQ's atomic scripts cannot run on it.".to_string());
    }
    Ok(())
}

/// Runs read commands, each tagged with the key it touches. Standalone: one
/// pipeline per chunk. Cluster: one pipeline per hash slot, run concurrently,
/// so keys of a queue spread over several nodes still work. A failing
/// command (e.g. WRONGTYPE) yields `Value::Nil` instead of failing the batch.
async fn run_keyed(conn: &RedisConnection, cmds: Vec<(String, Cmd)>) -> Result<Vec<Value>, String> {
    let n = cmds.len();
    let mut out = vec![Value::Nil; n];
    if n == 0 {
        return Ok(out);
    }
    let groups: Vec<Vec<usize>> = match conn {
        RedisConnection::Standalone(_) => (0..n).collect::<Vec<_>>().chunks(PIPE_CHUNK).map(|c| c.to_vec()).collect(),
        RedisConnection::Cluster { .. } => {
            let mut by_slot: HashMap<u16, Vec<usize>> = HashMap::new();
            for (i, (k, _)) in cmds.iter().enumerate() {
                by_slot.entry(redis::cluster_routing::get_slot(k.as_bytes())).or_default().push(i);
            }
            by_slot.into_values().flat_map(|v| v.chunks(PIPE_CHUNK).map(|c| c.to_vec()).collect::<Vec<_>>()).collect()
        }
    };

    let cmds = &cmds;
    let results: Vec<Result<Vec<(usize, Value)>, String>> = futures::stream::iter(groups.into_iter().map(|idxs| async move {
        let mut pipe = redis::pipe();
        for &i in &idxs {
            pipe.add_command(cmds[i].1.clone());
        }
        match conn.query_pipe::<Vec<Value>>(&pipe).await {
            Ok(vals) => Ok(idxs.into_iter().zip(vals).collect()),
            Err(e) if is_connection_error(&e) => Err(e.to_string()),
            Err(_) => {
                // One command failed: redo them one by one so the others still count.
                let mut v = Vec::with_capacity(idxs.len());
                for i in idxs {
                    match conn.query::<Value>(&cmds[i].1).await {
                        Ok(val) => v.push((i, val)),
                        Err(e) if is_connection_error(&e) => return Err(e.to_string()),
                        Err(_) => v.push((i, Value::Nil)),
                    }
                }
                Ok(v)
            }
        }
    }))
    .buffer_unordered(16)
    .collect()
    .await;

    for r in results {
        for (i, v) in r? {
            out[i] = v;
        }
    }
    Ok(out)
}

fn cmd1(name: &str, key: &str) -> (String, Cmd) {
    let mut c = redis::cmd(name);
    c.arg(key);
    (key.to_string(), c)
}

fn is_cluster(conn: &RedisConnection) -> bool {
    matches!(conn, RedisConnection::Cluster { .. })
}

// ─── Discovery ──────────────────────────────────────────────────────────────

fn bytes_keys(raw: Vec<Vec<u8>>) -> Vec<String> {
    raw.into_iter().filter_map(|b| String::from_utf8(b).ok()).collect()
}

fn is_candidate(k: &str) -> bool {
    k.ends_with(":meta") || k.ends_with(":id")
}

/// Scan one node for `*:meta` / `*:id` keys within the time budget.
async fn discover_node(con: &mut MultiplexedConnection, cursor: u64) -> Result<(u64, Vec<String>), String> {
    let deadline = Instant::now() + SCAN_TIME_BUDGET;
    let mut cur = cursor;
    let mut out = Vec::new();
    let mut use_lua = true;
    loop {
        if use_lua {
            let res: redis::RedisResult<(String, Vec<Vec<u8>>)> = discover_script()
                .arg(cur.to_string())
                .arg(DISCOVER_MATCH)
                .arg(LUA_SCAN_COUNT)
                .arg(LUA_SCAN_STEPS)
                .invoke_async(con)
                .await;
            match res {
                Ok((next, keys)) => {
                    cur = next.parse().unwrap_or(0);
                    out.extend(bytes_keys(keys));
                }
                Err(e) if is_connection_error(&e) => return Err(e.to_string()),
                Err(_) => {
                    use_lua = false; // scripting disabled / NOPERM: plain SCAN
                    continue;
                }
            }
        } else {
            let (next, keys): (u64, Vec<Vec<u8>>) = redis::cmd("SCAN")
                .arg(cur)
                .arg("MATCH")
                .arg(DISCOVER_MATCH)
                .arg("COUNT")
                .arg(NATIVE_SCAN_COUNT)
                .query_async(con)
                .await
                .map_err(e2s)?;
            cur = next;
            out.extend(bytes_keys(keys).into_iter().filter(|k| is_candidate(k)));
        }
        if cur == 0 || Instant::now() >= deadline {
            break;
        }
    }
    Ok((cur, out))
}

const SIBLINGS: [&str; 13] = [
    "wait",
    "active",
    "paused",
    "completed",
    "failed",
    "delayed",
    "prioritized",
    "waiting-children",
    "events",
    "marker",
    "stalled-check",
    "priority",
    "meta-paused",
];
/// Sibling keys only BullMQ creates.
const BULLMQ_ONLY: [&str; 4] = ["prioritized", "waiting-children", "events", "marker"];
/// Sibling keys Bull (legacy) creates.
const BULL_SIBLINGS: [&str; 9] = ["wait", "active", "paused", "completed", "failed", "delayed", "priority", "meta-paused", "stalled-check"];

/// Confirms candidate keys (`…:meta`, `…:id`) as queues by looking at their siblings.
pub async fn confirm_queues(conn: &RedisConnection, candidates: &[String]) -> Result<Vec<QueueInfo>, String> {
    let mut bases: Vec<QueueRef> = Vec::new();
    let mut seen = HashSet::new();
    for k in candidates {
        let base = k.strip_suffix(":meta").or_else(|| k.strip_suffix(":id"));
        if let Some(q) = base.and_then(split_base) {
            if seen.insert(q.clone()) {
                bases.push(q);
            }
        }
    }
    if bases.is_empty() {
        return Ok(Vec::new());
    }

    let per = 2 + SIBLINGS.len();
    let mut cmds = Vec::with_capacity(bases.len() * per);
    for q in &bases {
        cmds.push(cmd1("TYPE", &q.key("meta")));
        cmds.push(cmd1("TYPE", &q.key("id")));
        for s in SIBLINGS {
            cmds.push(cmd1("EXISTS", &q.key(s)));
        }
    }
    let res = run_keyed(conn, cmds).await?;

    // Second round: meta fields of the bases whose meta is a hash.
    let mut meta_idx = Vec::new();
    let mut meta_cmds = Vec::new();
    for (bi, q) in bases.iter().enumerate() {
        if v_str(&res[bi * per]).as_deref() == Some("hash") {
            let key = q.key("meta");
            let mut c = redis::cmd("HMGET");
            c.arg(&key).arg("version").arg("opts.maxLenEvents");
            meta_idx.push(bi);
            meta_cmds.push((key, c));
        }
    }
    let meta_res = run_keyed(conn, meta_cmds).await?;
    let meta: HashMap<usize, (Option<String>, bool)> = meta_idx
        .into_iter()
        .zip(meta_res)
        .map(|(bi, v)| {
            let fields: Vec<Option<String>> = match v {
                Value::Array(items) => items.iter().map(v_str).collect(),
                _ => Vec::new(),
            };
            let version = fields.first().cloned().flatten();
            let has_max_len = fields.get(1).map(|f| f.is_some()).unwrap_or(false);
            (bi, (version, has_max_len))
        })
        .collect();

    let cluster = is_cluster(conn);
    let mut out = Vec::new();
    for (bi, q) in bases.into_iter().enumerate() {
        let row = &res[bi * per..(bi + 1) * per];
        let id_is_string = v_str(&row[1]).as_deref() == Some("string");
        let exists = |name: &str| {
            SIBLINGS.iter().position(|s| *s == name).map(|i| v_u64(&row[2 + i]) > 0).unwrap_or(false)
        };
        let bullmq_sibling = BULLMQ_ONLY.iter().any(|s| exists(s));
        let any_sibling = SIBLINGS.iter().any(|s| exists(s));

        let (kind, version) = if let Some((version, has_max_len)) = meta.get(&bi) {
            let is_bullmq_version = version.as_deref().map(|v| v.starts_with("bullmq")).unwrap_or(false);
            if is_bullmq_version || *has_max_len || any_sibling {
                ("bullmq", version.clone())
            } else {
                continue; // some unrelated `…:meta` hash
            }
        } else if bullmq_sibling {
            ("bullmq", None) // BullMQ queue whose meta hash is missing
        } else if id_is_string && BULL_SIBLINGS.iter().any(|s| exists(s)) {
            ("bull", None)
        } else {
            continue;
        };
        let support = action_support(kind, version.as_deref(), cluster, &q.base());
        out.push(QueueInfo {
            prefix: q.prefix,
            name: q.name,
            kind: kind.to_string(),
            version,
            actions: support.is_ok(),
            actions_note: support.err(),
        });
    }
    out.sort_by(|a, b| (&a.prefix, &a.name).cmp(&(&b.prefix, &b.name)));
    Ok(out)
}

/// One discovery round over every master. Cursor format matches `scan_keys`:
/// a plain number for one node, "idx:cur;idx:cur…" for a cluster.
pub async fn discover(st: &RedisState, cursor: &str) -> Result<DiscoverResult, String> {
    let conn = st.get_active_connection().await?;
    let masters = st.get_master_connections().await?;
    let is_first = cursor.trim().is_empty() || cursor == "0";

    let (next_cursor, candidates) = if masters.len() <= 1 {
        let (_, mut con) = masters.into_iter().next().ok_or("No connection")?;
        let (next, keys) = discover_node(&mut con, cursor.parse().unwrap_or(0)).await?;
        (next.to_string(), keys)
    } else {
        let n = masters.len();
        let mut cursors = vec![0u64; n];
        if !is_first {
            for part in cursor.split(';') {
                if let Some((i, c)) = part.split_once(':') {
                    if let (Ok(i), Ok(c)) = (i.parse::<usize>(), c.parse::<u64>()) {
                        if i < n {
                            cursors[i] = c;
                        }
                    }
                }
            }
        }
        let tasks = masters.into_iter().enumerate().map(|(i, (_, mut con))| {
            let cur = cursors[i];
            async move {
                if !is_first && cur == 0 {
                    return (i, Ok((0u64, Vec::new())));
                }
                (i, discover_node(&mut con, cur).await)
            }
        });
        let mut keys = Vec::new();
        let mut errors = Vec::new();
        for (i, r) in futures::future::join_all(tasks).await {
            match r {
                Ok((next, k)) => {
                    cursors[i] = next;
                    keys.extend(k);
                }
                Err(e) => errors.push(e),
            }
        }
        if !errors.is_empty() {
            st.invalidate_master_connections().await;
            if keys.is_empty() {
                return Err(errors.remove(0));
            }
        }
        let next = if cursors.iter().all(|&c| c == 0) && errors.is_empty() {
            "0".to_string()
        } else {
            cursors.iter().enumerate().map(|(i, c)| format!("{}:{}", i, c)).collect::<Vec<_>>().join(";")
        };
        (next, keys)
    };

    let queues = confirm_queues(&conn, &candidates).await?;
    Ok(DiscoverResult { cursor: next_cursor, queues })
}

// ─── Counts ─────────────────────────────────────────────────────────────────

const COUNT_CMDS: usize = 12;

fn count_cmds(q: &QueueRef) -> Vec<(String, Cmd)> {
    let mut v = Vec::with_capacity(COUNT_CMDS);
    v.push(cmd1("LLEN", &q.key("wait")));
    let mut c = redis::cmd("LINDEX");
    c.arg(q.key("wait")).arg(-1);
    v.push((q.key("wait"), c));
    v.push(cmd1("LLEN", &q.key("active")));
    v.push(cmd1("LLEN", &q.key("paused")));
    let mut c = redis::cmd("LINDEX");
    c.arg(q.key("paused")).arg(-1);
    v.push((q.key("paused"), c));
    for s in ZSET_STATES {
        v.push(cmd1("ZCARD", &q.key(s)));
    }
    let mut c = redis::cmd("HGET");
    c.arg(q.key("meta")).arg("paused");
    v.push((q.key("meta"), c));
    v.push(cmd1("EXISTS", &q.key("meta-paused")));
    v
}

/// Pre-v5 BullMQ left "0:<ts>" delay markers at the tail of the wait list;
/// BullMQ's getCounts does not count them either.
fn list_count(len: &Value, tail: &Value) -> u64 {
    let n = v_u64(len);
    match v_str(tail) {
        Some(t) if t.starts_with("0:") => n.saturating_sub(1),
        _ => n,
    }
}

pub async fn queue_counts(conn: &RedisConnection, queues: &[QueueRef]) -> Result<Vec<QueueCounts>, String> {
    let cmds: Vec<_> = queues.iter().flat_map(count_cmds).collect();
    let res = run_keyed(conn, cmds).await?;
    Ok(queues
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let r = &res[i * COUNT_CMDS..(i + 1) * COUNT_CMDS];
            QueueCounts {
                prefix: q.prefix.clone(),
                name: q.name.clone(),
                wait: list_count(&r[0], &r[1]),
                active: v_u64(&r[2]),
                paused: list_count(&r[3], &r[4]),
                prioritized: v_u64(&r[5]),
                delayed: v_u64(&r[6]),
                waiting_children: v_u64(&r[7]),
                completed: v_u64(&r[8]),
                failed: v_u64(&r[9]),
                is_paused: v_str(&r[10]).is_some() || v_u64(&r[11]) > 0,
            }
        })
        .collect())
}

// ─── Jobs ───────────────────────────────────────────────────────────────────

fn check_state(state: &str) -> Result<(), String> {
    if LIST_STATES.contains(&state) || ZSET_STATES.contains(&state) {
        Ok(())
    } else {
        Err(format!("Unknown job state '{}'", state))
    }
}

/// Fields read for list rows (HMGET, not HGETALL: `data`, `stacktrace` and
/// `returnvalue` bodies can be megabytes and are only loaded in the detail view).
const SUMMARY_FIELDS: [&str; 11] = [
    "name",
    "timestamp",
    "processedOn",
    "finishedOn",
    "atm",
    "attemptsMade",
    "ats",
    "progress",
    "failedReason",
    "delay",
    "priority",
];

fn summary_from(id: String, score: Option<f64>, v: &Value) -> JobSummary {
    let f: Vec<&Value> = match v {
        Value::Array(items) => items.iter().collect(),
        _ => Vec::new(),
    };
    let get = |i: usize| f.get(i).copied().unwrap_or(&Value::Nil);
    let exists = f.iter().any(|x| !matches!(x, Value::Nil));
    JobSummary {
        id,
        exists,
        name: v_str(get(0)),
        timestamp: v_i64(get(1)),
        processed_on: v_i64(get(2)),
        finished_on: v_i64(get(3)),
        // BullMQ 5 stores "atm"; BullMQ < 5 and Bull use "attemptsMade".
        attempts_made: v_i64(get(4)).or_else(|| v_i64(get(5))),
        attempts_started: v_i64(get(6)),
        progress: v_str(get(7)),
        failed_reason: v_str(get(8)).map(|s| truncate_chars(s, MAX_FAILED_REASON)),
        delay: v_i64(get(9)),
        priority: v_i64(get(10)),
        score,
    }
}

pub async fn list_jobs(conn: &RedisConnection, q: &QueueRef, state: &str, start: u64, count: u64) -> Result<JobPage, String> {
    check_state(state)?;
    let count = count.clamp(1, MAX_PAGE);
    let key = q.key(state);
    let end = (start + count - 1) as i64;
    let is_list = LIST_STATES.contains(&state);

    let mut pipe = redis::pipe();
    if is_list {
        pipe.cmd("LLEN").arg(&key).cmd("LRANGE").arg(&key).arg(start).arg(end);
    } else {
        // Newest first, except "prioritized": its score is the processing order.
        let range = if state == "prioritized" { "ZRANGE" } else { "ZREVRANGE" };
        pipe.cmd("ZCARD").arg(&key).cmd(range).arg(&key).arg(start).arg(end).arg("WITHSCORES");
    }
    let (total, raw): (u64, Vec<Vec<u8>>) = conn.query_pipe(&pipe).await.map_err(e2s)?;

    let mut ids: Vec<(String, Option<f64>)> = Vec::new();
    if is_list {
        for b in raw {
            let id = String::from_utf8_lossy(&b).into_owned();
            if !id.starts_with("0:") {
                ids.push((id, None));
            }
        }
    } else {
        let mut it = raw.into_iter();
        while let (Some(m), Some(s)) = (it.next(), it.next()) {
            let score = String::from_utf8_lossy(&s).parse::<f64>().ok();
            ids.push((String::from_utf8_lossy(&m).into_owned(), score));
        }
    }

    let cmds: Vec<_> = ids
        .iter()
        .map(|(id, _)| {
            let jk = q.key(id);
            let mut c = redis::cmd("HMGET");
            c.arg(&jk).arg(&SUMMARY_FIELDS[..]);
            (jk, c)
        })
        .collect();
    let vals = run_keyed(conn, cmds).await?;
    let jobs = ids.into_iter().zip(vals.iter()).map(|((id, score), v)| summary_from(id, score, v)).collect();
    Ok(JobPage { total, start, jobs })
}

/// Finds which state list / set holds the job.
async fn job_state(conn: &RedisConnection, q: &QueueRef, id: &str) -> Result<String, String> {
    let cmds: Vec<_> = ZSET_STATES
        .iter()
        .map(|s| {
            let k = q.key(s);
            let mut c = redis::cmd("ZSCORE");
            c.arg(&k).arg(id);
            (k, c)
        })
        .collect();
    let res = run_keyed(conn, cmds).await?;
    if let Some(i) = res.iter().position(|v| !matches!(v, Value::Nil)) {
        return Ok(ZSET_STATES[i].to_string());
    }
    // LPOS (Redis >= 6.0.6), bounded so a huge wait list stays cheap.
    let cmds: Vec<_> = LIST_STATES
        .iter()
        .map(|s| {
            let k = q.key(s);
            let mut c = redis::cmd("LPOS");
            c.arg(&k).arg(id).arg("MAXLEN").arg(200_000);
            (k, c)
        })
        .collect();
    let res = run_keyed(conn, cmds).await?;
    Ok(res
        .iter()
        .position(|v| matches!(v, Value::Int(_)))
        .map(|i| LIST_STATES[i].to_string())
        .unwrap_or_else(|| "unknown".to_string()))
}

pub async fn get_job(conn: &RedisConnection, q: &QueueRef, id: &str) -> Result<Option<JobDetail>, String> {
    let key = q.key(id);
    let logs_key = format!("{}:logs", key);
    let raw: Vec<Vec<u8>> = conn.query(redis::cmd("HGETALL").arg(&key)).await.map_err(e2s)?;
    if raw.is_empty() {
        return Ok(None);
    }
    let mut fields = Vec::with_capacity(raw.len() / 2);
    let mut truncated = Vec::new();
    let mut it = raw.into_iter();
    while let (Some(f), Some(v)) = (it.next(), it.next()) {
        let field = String::from_utf8_lossy(&f).into_owned();
        let mut value = String::from_utf8_lossy(&v).into_owned();
        if value.len() > MAX_FIELD_BYTES {
            value = truncate_chars(value, MAX_FIELD_BYTES);
            truncated.push(field.clone());
        }
        fields.push(JobField { field, value });
    }
    let mut pipe = redis::pipe();
    pipe.cmd("LLEN").arg(&logs_key).cmd("LRANGE").arg(&logs_key).arg(-MAX_LOG_LINES).arg(-1);
    let (logs_total, logs): (u64, Vec<Vec<u8>>) = conn.query_pipe(&pipe).await.unwrap_or((0, Vec::new()));
    let state = job_state(conn, q, id).await?;
    Ok(Some(JobDetail {
        id: id.to_string(),
        key,
        state,
        fields,
        truncated,
        logs: logs.into_iter().map(|b| String::from_utf8_lossy(&b).into_owned()).collect(),
        logs_total,
    }))
}

// ─── Actions (BullMQ 5 only) ────────────────────────────────────────────────

/// Writable connection + re-check, from Redis itself, that the queue supports actions.
async fn action_conn(st: &RedisState, q: &QueueRef) -> Result<RedisConnection, String> {
    let conn = st.writable_connection().await?;
    let version: Option<String> = conn
        .query(redis::cmd("HGET").arg(q.key("meta")).arg("version"))
        .await
        .map_err(e2s)?;
    action_support("bullmq", version.as_deref(), is_cluster(&conn), &q.base())?;
    Ok(conn)
}

fn check_job_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.starts_with("0:") {
        return Err("Invalid job id".to_string());
    }
    Ok(())
}

/// `job.retry('failed')`: failed → wait (or paused), like BullMQ's reprocessJob.
pub async fn retry_job(st: &RedisState, q: &QueueRef, id: &str) -> Result<(), String> {
    check_job_id(id)?;
    let conn = action_conn(st, q).await?;
    let job_key = q.key(id);
    let opts: Option<String> = conn.query(redis::cmd("HGET").arg(&job_key).arg("opts")).await.map_err(e2s)?;
    let lifo = opts
        .and_then(|o| serde_json::from_str::<serde_json::Value>(&o).ok())
        .and_then(|o| o.get("lifo").and_then(|l| l.as_bool()))
        .unwrap_or(false);
    let keys = [
        job_key.clone(),
        q.key("events"),
        q.key("failed"),
        q.key("wait"),
        q.key("meta"),
        q.key("paused"),
        q.key("active"),
        q.key("marker"),
    ];
    let args = [
        id.to_string(),
        if lifo { "RPUSH" } else { "LPUSH" }.to_string(),
        "failedReason".to_string(),
        "failed".to_string(),
        "0".to_string(),
        "0".to_string(),
    ];
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let code: i64 = conn.invoke_script(reprocess_script(), &key_refs, &args).await.map_err(e2s)?;
    match code {
        1 => Ok(()),
        -1 => Err(format!("Job {} does not exist", id)),
        -3 => Err(format!("Job {} is not in the failed set anymore", id)),
        c => Err(format!("Retry of job {} failed (code {})", id, c)),
    }
}

/// `job.promote()`: delayed → wait / prioritized now.
pub async fn promote_job(st: &RedisState, q: &QueueRef, id: &str) -> Result<(), String> {
    check_job_id(id)?;
    let conn = action_conn(st, q).await?;
    let keys = [
        q.key("delayed"),
        q.key("wait"),
        q.key("paused"),
        q.key("meta"),
        q.key("prioritized"),
        q.key("active"),
        q.key("pc"),
        q.key("events"),
        q.key("marker"),
    ];
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let code: i64 = conn
        .invoke_script(promote_script(), &key_refs, &[q.base(), id.to_string()])
        .await
        .map_err(e2s)?;
    match code {
        0 => Ok(()),
        -3 => Err(format!("Job {} is not delayed anymore", id)),
        c => Err(format!("Promote of job {} failed (code {})", id, c)),
    }
}

/// `job.remove()` (children included, as BullMQ's default). Refused for active jobs.
pub async fn remove_job(st: &RedisState, q: &QueueRef, id: &str) -> Result<(), String> {
    check_job_id(id)?;
    let conn = action_conn(st, q).await?;
    let job_key = q.key(id);
    let repeat_key = q.key("repeat");
    let code: i64 = conn
        .invoke_script(remove_script(), &[&job_key, &repeat_key], &[id.to_string(), "1".to_string(), q.base()])
        .await
        .map_err(e2s)?;
    match code {
        1 => Ok(()),
        0 => Err(format!("Job {} (or one of its children) is locked by a worker and cannot be removed", id)),
        -8 => Err(format!("Job {} is the next iteration of a job scheduler; remove the scheduler instead", id)),
        -9 => Err(format!("Job {} is active: it cannot be removed while a worker processes it", id)),
        c => Err(format!("Remove of job {} failed (code {})", id, c)),
    }
}

/// `queue.pause()` / `queue.resume()`.
pub async fn set_paused(st: &RedisState, q: &QueueRef, paused: bool) -> Result<(), String> {
    let conn = action_conn(st, q).await?;
    let (src, dst) = if paused { ("wait", "paused") } else { ("paused", "wait") };
    let keys = [
        q.key(src),
        q.key(dst),
        q.key("meta"),
        q.key("prioritized"),
        q.key("events"),
        q.key("delayed"),
        q.key("marker"),
    ];
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    conn.invoke_script::<Value>(pause_script(), &key_refs, &[if paused { "paused" } else { "resumed" }.to_string()])
        .await
        .map_err(e2s)?;
    Ok(())
}

/// `queue.clean(grace, limit, state)` for completed / failed jobs.
/// Returns the removed job ids.
pub async fn clean(st: &RedisState, q: &QueueRef, state: &str, grace_ms: u64, limit: u64) -> Result<Vec<String>, String> {
    if state != "completed" && state != "failed" {
        return Err("Only completed and failed jobs can be cleaned".to_string());
    }
    let conn = action_conn(st, q).await?;
    let limit = limit.clamp(1, MAX_CLEAN_LIMIT);
    let timestamp = now_ms() - grace_ms.min(i64::MAX as u64 / 2) as i64;
    let keys = [q.key(state), q.key("events"), q.key("repeat")];
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let mut removed: Vec<String> = Vec::new();
    while (removed.len() as u64) < limit {
        let batch = (limit - removed.len() as u64).min(CLEAN_BATCH);
        let ids: Vec<String> = conn
            .invoke_script(
                clean_script(),
                &key_refs,
                &[q.base(), timestamp.to_string(), batch.to_string(), state.to_string()],
            )
            .await
            .map_err(e2s)?;
        let got = ids.len() as u64;
        removed.extend(ids);
        if got < batch {
            break;
        }
    }
    Ok(removed)
}

// ─── Tauri commands ─────────────────────────────────────────────────────────

#[tauri::command]
pub async fn bullmq_discover(state: State<'_, RedisState>, cursor: String) -> Result<DiscoverResult, String> {
    discover(&state, &cursor).await
}

#[tauri::command]
pub async fn bullmq_queue_counts(state: State<'_, RedisState>, queues: Vec<QueueRef>) -> Result<Vec<QueueCounts>, String> {
    let conn = state.get_active_connection().await?;
    queue_counts(&conn, &queues).await
}

#[tauri::command]
pub async fn bullmq_list_jobs(
    state: State<'_, RedisState>,
    queue: QueueRef,
    job_state: String,
    start: u64,
    count: u64,
) -> Result<JobPage, String> {
    let conn = state.get_active_connection().await?;
    list_jobs(&conn, &queue, &job_state, start, count).await
}

#[tauri::command]
pub async fn bullmq_get_job(state: State<'_, RedisState>, queue: QueueRef, id: String) -> Result<Option<JobDetail>, String> {
    let conn = state.get_active_connection().await?;
    get_job(&conn, &queue, id.trim()).await
}

#[tauri::command]
pub async fn bullmq_retry_job(state: State<'_, RedisState>, queue: QueueRef, id: String) -> Result<(), String> {
    retry_job(&state, &queue, &id).await
}

#[tauri::command]
pub async fn bullmq_promote_job(state: State<'_, RedisState>, queue: QueueRef, id: String) -> Result<(), String> {
    promote_job(&state, &queue, &id).await
}

#[tauri::command]
pub async fn bullmq_remove_job(state: State<'_, RedisState>, queue: QueueRef, id: String) -> Result<(), String> {
    remove_job(&state, &queue, &id).await
}

#[tauri::command]
pub async fn bullmq_set_paused(state: State<'_, RedisState>, queue: QueueRef, paused: bool) -> Result<(), String> {
    set_paused(&state, &queue, paused).await
}

#[tauri::command]
pub async fn bullmq_clean(
    state: State<'_, RedisState>,
    queue: QueueRef,
    job_state: String,
    grace_ms: u64,
    limit: u64,
) -> Result<u64, String> {
    clean(&state, &queue, &job_state, grace_ms, limit).await.map(|ids| ids.len() as u64)
}

#[cfg(test)]
mod tests;
