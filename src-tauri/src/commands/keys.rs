use crate::redis_client::{RedisConnection, RedisState};
use futures::StreamExt;
use redis::aio::MultiplexedConnection;
use redis::Script;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tauri::State;

#[derive(Serialize)]
pub struct ScanResult {
    pub cursor: String,
    pub keys: Vec<KeyEntry>,
}

#[derive(Serialize)]
pub struct KeyEntry {
    pub name: String,
    pub key_type: String,
}

#[derive(Serialize)]
pub struct KeyDetail {
    pub key: String,
    pub key_type: String,
    pub ttl: i64,
    pub value: KeyValue,
    /// Total size: bytes for strings, element count for collections.
    pub size: usize,
    /// True when only part of the value was loaded (large string / collection).
    pub truncated: bool,
}

#[derive(Serialize)]
#[serde(tag = "type", content = "data")]
pub enum KeyValue {
    String(String),
    Hash(Vec<HashField>),
    List(Vec<String>),
    Set(Vec<String>),
    ZSet(Vec<ZSetMember>),
    Stream(super::streams::StreamData),
    Unknown(String),
}

#[derive(Serialize)]
pub struct HashField {
    pub field: String,
    pub value: String,
}

#[derive(Serialize)]
pub struct ZSetMember {
    pub member: String,
    pub score: f64,
}

// ─── Tunables ────────────────────────────────────────────────────────────────

/// Elements loaded per collection unless the UI asks for more.
const DEFAULT_DETAIL_LIMIT: usize = 500;
const MAX_DETAIL_LIMIT: usize = 20_000;
/// Strings bigger than this are loaded partially (GETRANGE) and shown read-only.
const MAX_STRING_BYTES: usize = 1024 * 1024;

/// Keys examined per SCAN step inside one Lua call, and steps per call.
/// 1000 × 10 bounds each atomic script to ~10k keys (a few ms of server time),
/// so a big search never stalls a production instance.
const LUA_SCAN_COUNT: u64 = 1000;
const LUA_SCAN_STEPS: u64 = 10;
/// COUNT used by the non-Lua fallback.
const NATIVE_SCAN_COUNT: u64 = 2000;
/// Wall-clock budget for one scan_keys request per node; the cursor is returned
/// so the UI can continue.
const SCAN_TIME_BUDGET: Duration = Duration::from_millis(1500);

// ─── Lua scripts (sent once, then called by SHA) ────────────────────────────

const LUA_SCAN: &str = r#"
local cur = ARGV[1]
local pat = ARGV[2]
local target = tonumber(ARGV[3])
local hint = tonumber(ARGV[4])
local max_iter = tonumber(ARGV[5])
local filter_type = ARGV[6]
local keys, types = {}, {}
local iter = 0
local try_typed = filter_type ~= ''
repeat
    iter = iter + 1
    local res, typed = nil, false
    if try_typed then
        local ok, r = pcall(redis.call, 'SCAN', cur, 'MATCH', pat, 'COUNT', hint, 'TYPE', filter_type)
        if ok then res, typed = r, true else try_typed = false end
    end
    if not res then
        res = redis.call('SCAN', cur, 'MATCH', pat, 'COUNT', hint)
    end
    cur = tostring(res[1])
    local batch = res[2]
    -- never stop mid-batch: the cursor has already moved past these keys
    for i = 1, #batch do
        local k = batch[i]
        local ts
        if typed then
            ts = filter_type
        else
            local t = redis.call('TYPE', k)
            ts = (type(t) == 'table' and (t.ok or t[1])) or tostring(t)
        end
        if filter_type == '' or ts == filter_type then
            keys[#keys + 1] = k
            types[#types + 1] = ts
        end
    end
until cur == '0' or #keys >= target or iter >= max_iter
return {cur, keys, types}
"#;

const LUA_KEY_DETAIL: &str = r#"
local key = KEYS[1]
local limit = tonumber(ARGV[1])
local max_str = tonumber(ARGV[2])
local t = redis.call('TYPE', key)
local ktype = (type(t) == 'table' and (t.ok or t[1])) or tostring(t)
if ktype == 'none' then
    return {'none', -2, 0, {}, 0}
end
local ttl = redis.call('TTL', key)
if ktype == 'string' then
    local size = redis.call('STRLEN', key)
    if size > max_str then
        return {'string', ttl, size, {redis.call('GETRANGE', key, 0, max_str - 1)}, 1}
    end
    return {'string', ttl, size, {redis.call('GET', key) or ''}, 0}
elseif ktype == 'hash' then
    local size = redis.call('HLEN', key)
    if size <= limit then
        return {'hash', ttl, size, redis.call('HGETALL', key), 0}
    end
    return {'hash', ttl, size, redis.call('HSCAN', key, '0', 'COUNT', limit)[2], 1}
elseif ktype == 'list' then
    local size = redis.call('LLEN', key)
    return {'list', ttl, size, redis.call('LRANGE', key, 0, limit - 1), size > limit and 1 or 0}
elseif ktype == 'set' then
    local size = redis.call('SCARD', key)
    if size <= limit then
        return {'set', ttl, size, redis.call('SMEMBERS', key), 0}
    end
    return {'set', ttl, size, redis.call('SSCAN', key, '0', 'COUNT', limit)[2], 1}
elseif ktype == 'zset' then
    local size = redis.call('ZCARD', key)
    return {'zset', ttl, size, redis.call('ZRANGE', key, 0, limit - 1, 'WITHSCORES'), size > limit and 1 or 0}
end
return {ktype, ttl, 0, {}, 0}
"#;

fn scan_script() -> &'static Script {
    static S: OnceLock<Script> = OnceLock::new();
    S.get_or_init(|| Script::new(LUA_SCAN))
}

fn detail_script() -> &'static Script {
    static S: OnceLock<Script> = OnceLock::new();
    S.get_or_init(|| Script::new(LUA_KEY_DETAIL))
}

fn e2s(e: redis::RedisError) -> String {
    e.to_string()
}

fn bytes_to_str(b: Vec<u8>) -> String {
    match String::from_utf8(b) {
        Ok(s) => s,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    }
}

/// Errors after which retrying the same request makes no sense.
fn is_connection_error(e: &redis::RedisError) -> bool {
    e.is_io_error() || e.is_timeout() || e.is_connection_dropped() || e.is_connection_refusal()
}

// ─── Key detail ─────────────────────────────────────────────────────────────

fn build_detail(
    key: &str,
    key_type: String,
    ttl: i64,
    size: usize,
    raw: Vec<Vec<u8>>,
    truncated: bool,
) -> KeyDetail {
    let pairs = |raw: Vec<Vec<u8>>| {
        let mut out = Vec::with_capacity(raw.len() / 2);
        let mut it = raw.into_iter();
        while let (Some(a), Some(b)) = (it.next(), it.next()) {
            out.push((bytes_to_str(a), bytes_to_str(b)));
        }
        out
    };
    let value = match key_type.as_str() {
        "string" => KeyValue::String(raw.into_iter().next().map(bytes_to_str).unwrap_or_default()),
        "hash" => KeyValue::Hash(pairs(raw).into_iter().map(|(field, value)| HashField { field, value }).collect()),
        "list" => KeyValue::List(raw.into_iter().map(bytes_to_str).collect()),
        "set" => KeyValue::Set(raw.into_iter().map(bytes_to_str).collect()),
        "zset" => KeyValue::ZSet(
            pairs(raw)
                .into_iter()
                .map(|(member, s)| ZSetMember { member, score: s.parse().unwrap_or(0.0) })
                .collect(),
        ),
        other => KeyValue::Unknown(format!("Viewing '{}' keys is not supported yet. Use the CLI console.", other)),
    };
    KeyDetail { key: key.to_string(), key_type, ttl, value, size, truncated }
}

/// Plain-command fallback for servers where scripting is disabled.
async fn key_detail_fallback(conn: &RedisConnection, key: &str, limit: usize) -> Result<KeyDetail, String> {
    let mut pipe = redis::pipe();
    pipe.cmd("TYPE").arg(key).cmd("TTL").arg(key);
    let (key_type, ttl): (String, i64) = conn.query_pipe(&pipe).await.map_err(e2s)?;
    if key_type == "none" {
        return Err(format!("Key '{}' does not exist or has expired", key));
    }
    let q = |name: &str| {
        let mut c = redis::cmd(name);
        c.arg(key);
        c
    };
    let (size, raw, truncated): (usize, Vec<Vec<u8>>, bool) = match key_type.as_str() {
        "string" => {
            let size: usize = conn.query(&q("STRLEN")).await.map_err(e2s)?;
            if size > MAX_STRING_BYTES {
                let v: Vec<u8> = conn
                    .query(q("GETRANGE").arg(0).arg(MAX_STRING_BYTES - 1))
                    .await
                    .map_err(e2s)?;
                (size, vec![v], true)
            } else {
                let v: Vec<u8> = conn.query(&q("GET")).await.map_err(e2s)?;
                (size, vec![v], false)
            }
        }
        "hash" => {
            let size: usize = conn.query(&q("HLEN")).await.map_err(e2s)?;
            if size <= limit {
                (size, conn.query(&q("HGETALL")).await.map_err(e2s)?, false)
            } else {
                let (_c, v): (String, Vec<Vec<u8>>) =
                    conn.query(q("HSCAN").arg(0).arg("COUNT").arg(limit)).await.map_err(e2s)?;
                (size, v, true)
            }
        }
        "list" => {
            let size: usize = conn.query(&q("LLEN")).await.map_err(e2s)?;
            let v = conn.query(q("LRANGE").arg(0).arg(limit as i64 - 1)).await.map_err(e2s)?;
            (size, v, size > limit)
        }
        "set" => {
            let size: usize = conn.query(&q("SCARD")).await.map_err(e2s)?;
            if size <= limit {
                (size, conn.query(&q("SMEMBERS")).await.map_err(e2s)?, false)
            } else {
                let (_c, v): (String, Vec<Vec<u8>>) =
                    conn.query(q("SSCAN").arg(0).arg("COUNT").arg(limit)).await.map_err(e2s)?;
                (size, v, true)
            }
        }
        "zset" => {
            let size: usize = conn.query(&q("ZCARD")).await.map_err(e2s)?;
            let v = conn
                .query(q("ZRANGE").arg(0).arg(limit as i64 - 1).arg("WITHSCORES"))
                .await
                .map_err(e2s)?;
            (size, v, size > limit)
        }
        _ => (0, Vec::new(), false),
    };
    Ok(build_detail(key, key_type, ttl, size, raw, truncated))
}

#[tauri::command]
pub async fn get_key_detail(
    state: State<'_, RedisState>,
    key: String,
    limit: Option<usize>,
) -> Result<KeyDetail, String> {
    let conn = state.get_active_connection().await?;
    let limit = limit.unwrap_or(DEFAULT_DETAIL_LIMIT).clamp(1, MAX_DETAIL_LIMIT);

    let res: redis::RedisResult<(String, i64, usize, Vec<Vec<u8>>, i64)> = conn
        .invoke_script(detail_script(), &[&key], &[limit.to_string(), MAX_STRING_BYTES.to_string()])
        .await;

    let mut detail = match res {
        Ok((key_type, _, _, _, _)) if key_type == "none" => {
            return Err(format!("Key '{}' does not exist or has expired", key))
        }
        Ok((key_type, ttl, size, raw, truncated)) => build_detail(&key, key_type, ttl, size, raw, truncated == 1),
        Err(e) if is_connection_error(&e) => return Err(e.to_string()),
        Err(_) => key_detail_fallback(&conn, &key, limit).await?,
    };
    if detail.key_type == "stream" {
        let data = super::streams::load_stream(&conn, &key).await?;
        detail.size = data.length as usize;
        detail.value = KeyValue::Stream(data);
    }
    Ok(detail)
}

// ─── Scanning ───────────────────────────────────────────────────────────────

/// One bounded Lua scan call. Returns (next_cursor, entries).
async fn scan_step_lua(
    con: &mut MultiplexedConnection,
    cursor: u64,
    pattern: &str,
    target: usize,
    filter_type: &str,
) -> redis::RedisResult<(u64, Vec<KeyEntry>)> {
    let (next, names, types): (String, Vec<String>, Vec<String>) = scan_script()
        .arg(cursor.to_string())
        .arg(pattern)
        .arg(target)
        .arg(LUA_SCAN_COUNT)
        .arg(LUA_SCAN_STEPS)
        .arg(filter_type)
        .invoke_async(con)
        .await?;
    let entries = names.into_iter().zip(types).map(|(name, key_type)| KeyEntry { name, key_type }).collect();
    Ok((next.parse().unwrap_or(0), entries))
}

/// One native SCAN round + pipelined TYPE lookups.
async fn scan_step_native(
    con: &mut MultiplexedConnection,
    cursor: u64,
    pattern: &str,
    filter_type: &str,
    typed_scan: &mut bool,
) -> Result<(u64, Vec<KeyEntry>), String> {
    let base = || {
        let mut c = redis::cmd("SCAN");
        c.arg(cursor).arg("MATCH").arg(pattern).arg("COUNT").arg(NATIVE_SCAN_COUNT);
        c
    };

    let (next, batch, typed): (u64, Vec<String>, bool) = if *typed_scan {
        match base().arg("TYPE").arg(filter_type).query_async::<(u64, Vec<String>)>(con).await {
            Ok((n, b)) => (n, b, true),
            Err(e) if is_connection_error(&e) => return Err(e.to_string()),
            Err(_) => {
                *typed_scan = false; // Redis < 6: no SCAN ... TYPE
                let (n, b) = base().query_async::<(u64, Vec<String>)>(con).await.map_err(e2s)?;
                (n, b, false)
            }
        }
    } else {
        let (n, b) = base().query_async::<(u64, Vec<String>)>(con).await.map_err(e2s)?;
        (n, b, false)
    };

    if typed {
        let t = filter_type.to_string();
        return Ok((next, batch.into_iter().map(|name| KeyEntry { name, key_type: t.clone() }).collect()));
    }

    let mut entries = Vec::with_capacity(batch.len());
    for chunk in batch.chunks(500) {
        let mut pipe = redis::pipe();
        for k in chunk {
            pipe.cmd("TYPE").arg(k);
        }
        let types: Vec<String> = pipe
            .query_async(con)
            .await
            .unwrap_or_else(|_| vec!["unknown".to_string(); chunk.len()]);
        for (name, key_type) in chunk.iter().cloned().zip(types) {
            if filter_type.is_empty() || key_type == filter_type {
                entries.push(KeyEntry { name, key_type });
            }
        }
    }
    Ok((next, entries))
}

/// Scan one node until `target` keys are found, the keyspace is exhausted,
/// or the time budget is spent. Many short calls instead of one huge script
/// keep the server responsive for other clients.
async fn scan_node(
    con: &mut MultiplexedConnection,
    cursor: u64,
    pattern: &str,
    target: usize,
    filter_type: &str,
) -> Result<(u64, Vec<KeyEntry>), String> {
    let deadline = Instant::now() + SCAN_TIME_BUDGET;
    let mut cur = cursor;
    let mut out: Vec<KeyEntry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut use_lua = true;
    let mut typed_scan = !filter_type.is_empty();

    loop {
        let remaining = target.saturating_sub(out.len()).max(1);
        let step = if use_lua {
            match scan_step_lua(con, cur, pattern, remaining, filter_type).await {
                Ok(r) => r,
                Err(e) if is_connection_error(&e) => return Err(e.to_string()),
                Err(_) => {
                    use_lua = false; // scripting disabled / NOPERM: fall back
                    continue;
                }
            }
        } else {
            scan_step_native(con, cur, pattern, filter_type, &mut typed_scan).await?
        };

        cur = step.0;
        for entry in step.1 {
            if seen.insert(entry.name.clone()) {
                out.push(entry);
            }
        }
        if cur == 0 || out.len() >= target || Instant::now() >= deadline {
            break;
        }
    }
    Ok((cur, out))
}

#[tauri::command]
pub async fn scan_keys(
    state: State<'_, RedisState>,
    pattern: String,
    cursor: String,
    count: u64,
    key_type: Option<String>,
) -> Result<ScanResult, String> {
    let pattern = if pattern.trim().is_empty() { "*".to_string() } else { pattern };
    let filter_type = key_type.unwrap_or_default().trim().to_lowercase();
    let filter_type = if filter_type == "all" { String::new() } else { filter_type };
    let is_first_run = cursor.trim().is_empty() || cursor == "0";
    let target = count.clamp(100, 10_000) as usize;

    // Exact key name (no glob characters): single O(1) lookup.
    if is_first_run && !pattern.contains(['*', '?', '[']) {
        let conn = state.get_active_connection().await?;
        let ktype: String = conn.query(redis::cmd("TYPE").arg(&pattern)).await.map_err(e2s)?;
        let keys = if ktype != "none" && (filter_type.is_empty() || ktype == filter_type) {
            vec![KeyEntry { name: pattern, key_type: ktype }]
        } else {
            Vec::new()
        };
        return Ok(ScanResult { cursor: "0".to_string(), keys });
    }

    let master_conns = state.get_master_connections().await?;

    if master_conns.len() <= 1 {
        let (_, mut con) = master_conns.into_iter().next().ok_or("No connection")?;
        let cur: u64 = cursor.parse().unwrap_or(0);
        let (next, keys) = scan_node(&mut con, cur, &pattern, target, &filter_type).await?;
        return Ok(ScanResult { cursor: next.to_string(), keys });
    }

    // Cluster: compound cursor "idx:cur;idx:cur…", nodes scanned concurrently.
    let num_nodes = master_conns.len();
    let mut node_cursors: Vec<u64> = vec![0; num_nodes];
    if !is_first_run {
        for part in cursor.split(';') {
            if let Some((i, c)) = part.split_once(':') {
                if let (Ok(i), Ok(c)) = (i.parse::<usize>(), c.parse::<u64>()) {
                    if i < num_nodes {
                        node_cursors[i] = c;
                    }
                }
            }
        }
    }
    let per_node_target = (target / num_nodes).max(100);

    let tasks = master_conns.into_iter().enumerate().map(|(idx, (_addr, mut con))| {
        let cur = node_cursors[idx];
        let pat = pattern.clone();
        let ft = filter_type.clone();
        async move {
            if !is_first_run && cur == 0 {
                return (idx, Ok((0u64, Vec::new())));
            }
            (idx, scan_node(&mut con, cur, &pat, per_node_target, &ft).await)
        }
    });
    let results = futures::future::join_all(tasks).await;

    let mut keys = Vec::new();
    let mut seen = HashSet::new();
    let mut errors = Vec::new();
    for (idx, res) in results {
        match res {
            Ok((next, entries)) => {
                node_cursors[idx] = next;
                keys.extend(entries.into_iter().filter(|e| seen.insert(e.name.clone())));
            }
            Err(e) => errors.push(e), // keep the node's previous cursor so it can be retried
        }
    }
    if !errors.is_empty() {
        state.invalidate_master_connections().await;
        if keys.is_empty() {
            return Err(errors.remove(0));
        }
    }

    let next_cursor = if node_cursors.iter().all(|&c| c == 0) && errors.is_empty() {
        "0".to_string()
    } else {
        node_cursors.iter().enumerate().map(|(i, c)| format!("{}:{}", i, c)).collect::<Vec<_>>().join(";")
    };
    Ok(ScanResult { cursor: next_cursor, keys })
}

#[tauri::command]
pub async fn search_keys(
    state: State<'_, RedisState>,
    pattern: String,
    max_results: Option<u64>,
    key_type: Option<String>,
) -> Result<ScanResult, String> {
    scan_keys(state, pattern, "0".to_string(), max_results.unwrap_or(1000), key_type).await
}

// ─── Mutations ──────────────────────────────────────────────────────────────

/// Run a mutating command (refused on read-only connections).
async fn exec(state: &State<'_, RedisState>, cmd: &redis::Cmd) -> Result<redis::Value, String> {
    let conn = state.writable_connection().await?;
    conn.query::<redis::Value>(cmd).await.map_err(e2s)
}

fn int_of(v: redis::Value) -> u64 {
    redis::from_redis_value::<u64>(&v).unwrap_or(0)
}

#[tauri::command]
pub async fn set_key_value(
    state: State<'_, RedisState>,
    key: String,
    value: String,
    ttl: Option<i64>,
) -> Result<(), String> {
    let mut cmd = redis::cmd("SET");
    cmd.arg(&key).arg(&value);
    if let Some(t) = ttl.filter(|t| *t > 0) {
        cmd.arg("EX").arg(t); // one atomic round-trip instead of SET + EXPIRE
    }
    exec(&state, &cmd).await.map(|_| ())
}

#[tauri::command]
pub async fn set_hash_field(
    state: State<'_, RedisState>,
    key: String,
    field: String,
    value: String,
) -> Result<(), String> {
    exec(&state, redis::cmd("HSET").arg(&key).arg(&field).arg(&value)).await.map(|_| ())
}

/// Rename a hash field atomically (HSET new + HDEL old in MULTI).
#[tauri::command]
pub async fn rename_hash_field(
    state: State<'_, RedisState>,
    key: String,
    old_field: String,
    new_field: String,
    value: String,
) -> Result<(), String> {
    let conn = state.writable_connection().await?;
    let mut pipe = redis::pipe();
    pipe.atomic()
        .cmd("HSET").arg(&key).arg(&new_field).arg(&value).ignore()
        .cmd("HDEL").arg(&key).arg(&old_field).ignore();
    conn.query_pipe::<()>(&pipe).await.map_err(e2s)
}

#[tauri::command]
pub async fn delete_keys(state: State<'_, RedisState>, keys: Vec<String>) -> Result<u64, String> {
    if keys.is_empty() {
        return Ok(0);
    }
    let conn = state.writable_connection().await?;
    match &conn {
        RedisConnection::Standalone(_) => {
            let mut total = 0u64;
            for chunk in keys.chunks(500) {
                total += match conn.query::<u64>(redis::cmd("UNLINK").arg(chunk)).await {
                    Ok(n) => n,
                    Err(e) if is_connection_error(&e) => return Err(e.to_string()),
                    Err(_) => conn.query::<u64>(redis::cmd("DEL").arg(chunk)).await.map_err(e2s)?,
                };
            }
            Ok(total)
        }
        RedisConnection::Cluster { .. } => {
            // Keys live in different slots: one command per key, 64 in flight.
            let results: Vec<Result<u64, String>> = futures::stream::iter(keys.into_iter().map(|k| {
                let conn = conn.clone();
                async move {
                    match conn.query::<u64>(redis::cmd("UNLINK").arg(&k)).await {
                        Ok(n) => Ok(n),
                        Err(_) => conn.query::<u64>(redis::cmd("DEL").arg(&k)).await.map_err(e2s),
                    }
                }
            }))
            .buffer_unordered(64)
            .collect()
            .await;
            let mut total = 0;
            for r in results {
                total += r?;
            }
            Ok(total)
        }
    }
}

#[tauri::command]
pub async fn rename_key(state: State<'_, RedisState>, old_key: String, new_key: String) -> Result<(), String> {
    // RENAMENX: never silently overwrite an existing key.
    let ok = int_of(exec(&state, redis::cmd("RENAMENX").arg(&old_key).arg(&new_key)).await?);
    if ok == 0 {
        return Err(format!("Key '{}' already exists", new_key));
    }
    Ok(())
}

#[tauri::command]
pub async fn set_key_ttl(state: State<'_, RedisState>, key: String, ttl: i64) -> Result<(), String> {
    let cmd = if ttl < 0 {
        redis::cmd("PERSIST").arg(&key).clone()
    } else {
        redis::cmd("EXPIRE").arg(&key).arg(ttl).clone()
    };
    exec(&state, &cmd).await.map(|_| ())
}

#[tauri::command]
pub async fn delete_hash_field(state: State<'_, RedisState>, key: String, field: String) -> Result<(), String> {
    exec(&state, redis::cmd("HDEL").arg(&key).arg(&field)).await.map(|_| ())
}

#[tauri::command]
pub async fn add_list_item(state: State<'_, RedisState>, key: String, value: String) -> Result<(), String> {
    exec(&state, redis::cmd("RPUSH").arg(&key).arg(&value)).await.map(|_| ())
}

#[tauri::command]
pub async fn set_list_item(state: State<'_, RedisState>, key: String, index: i64, value: String) -> Result<(), String> {
    exec(&state, redis::cmd("LSET").arg(&key).arg(index).arg(&value)).await.map(|_| ())
}

#[tauri::command]
pub async fn delete_list_item(
    state: State<'_, RedisState>,
    key: String,
    value: String,
    count: Option<i64>,
) -> Result<u64, String> {
    exec(&state, redis::cmd("LREM").arg(&key).arg(count.unwrap_or(1)).arg(&value)).await.map(int_of)
}

#[tauri::command]
pub async fn add_set_member(state: State<'_, RedisState>, key: String, value: String) -> Result<(), String> {
    exec(&state, redis::cmd("SADD").arg(&key).arg(&value)).await.map(|_| ())
}

#[tauri::command]
pub async fn delete_set_member(state: State<'_, RedisState>, key: String, member: String) -> Result<u64, String> {
    exec(&state, redis::cmd("SREM").arg(&key).arg(&member)).await.map(int_of)
}

#[tauri::command]
pub async fn add_zset_member(
    state: State<'_, RedisState>,
    key: String,
    score: f64,
    member: String,
) -> Result<(), String> {
    exec(&state, redis::cmd("ZADD").arg(&key).arg(score).arg(&member)).await.map(|_| ())
}

#[tauri::command]
pub async fn delete_zset_member(state: State<'_, RedisState>, key: String, member: String) -> Result<u64, String> {
    exec(&state, redis::cmd("ZREM").arg(&key).arg(&member)).await.map(int_of)
}

#[tauri::command]
pub async fn create_key(
    state: State<'_, RedisState>,
    key: String,
    key_type: String,
    value: String,
    ttl: Option<i64>,
) -> Result<(), String> {
    let key = key.trim().to_string();
    if key.is_empty() {
        return Err("Key name cannot be empty".to_string());
    }
    let conn = state.writable_connection().await?;

    if int_of(conn.query(redis::cmd("EXISTS").arg(&key)).await.map_err(e2s)?) > 0 {
        return Err(format!("Key '{}' already exists", key));
    }

    let cmd = match key_type.to_lowercase().as_str() {
        "string" => redis::cmd("SET").arg(&key).arg(&value).clone(),
        "hash" => {
            // UI sends {"field": "value", ...}; plain "field:value" kept for compatibility.
            let pairs: Vec<(String, String)> = match serde_json::from_str::<HashMap<String, String>>(&value) {
                Ok(map) if !map.is_empty() => map.into_iter().collect(),
                _ => match value.split_once(':') {
                    Some((f, v)) => vec![(f.to_string(), v.to_string())],
                    None => vec![("field".to_string(), value.clone())],
                },
            };
            let mut c = redis::cmd("HSET");
            c.arg(&key);
            for (f, v) in pairs {
                c.arg(f).arg(v);
            }
            c
        }
        "list" => redis::cmd("RPUSH").arg(&key).arg(&value).clone(),
        "set" => redis::cmd("SADD").arg(&key).arg(&value).clone(),
        "zset" => {
            // "<score> <member>" — member may contain spaces.
            let (score, member) = match value.trim_start().split_once(' ') {
                Some((s, m)) => match s.parse::<f64>() {
                    Ok(s) => (s, m.to_string()),
                    Err(_) => (0.0, value.clone()),
                },
                None => (0.0, value.clone()),
            };
            redis::cmd("ZADD").arg(&key).arg(score).arg(member).clone()
        }
        _ => return Err(format!("Unsupported key type: {}", key_type)),
    };

    match ttl.filter(|t| *t > 0) {
        Some(t) => {
            let mut pipe = redis::pipe();
            pipe.atomic().add_command(cmd).ignore();
            pipe.cmd("EXPIRE").arg(&key).arg(t).ignore();
            conn.query_pipe::<()>(&pipe).await.map_err(e2s)
        }
        None => conn.query::<redis::Value>(&cmd).await.map(|_| ()).map_err(e2s),
    }
}

// ─── Console ────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn execute_command(state: State<'_, RedisState>, command: String) -> Result<String, String> {
    let conn = state.get_active_connection().await?;
    let parts = parse_command_line(&command)?;
    if parts.is_empty() {
        return Err("Empty command".to_string());
    }
    state.ensure_command_allowed(&parts).await?;
    let mut cmd = redis::cmd(&String::from_utf8_lossy(&parts[0]).to_uppercase());
    for arg in &parts[1..] {
        cmd.arg(arg.as_slice());
    }
    match conn.query::<redis::Value>(&cmd).await {
        Ok(value) => Ok(format_redis_value(&value, 0)),
        Err(e) => Err(format!("(error) {}", e)),
    }
}

/// redis-cli compatible tokenizer: quotes, and \n \t \" \\ \xHH escapes inside double quotes.
fn parse_command_line(input: &str) -> Result<Vec<Vec<u8>>, String> {
    let mut parts: Vec<Vec<u8>> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut has_token = false;
    let mut chars = input.chars().peekable();
    let mut quote: Option<char> = None;

    while let Some(ch) = chars.next() {
        match quote {
            Some('"') => match ch {
                '"' => quote = None,
                '\\' => match chars.next() {
                    Some('n') => cur.push(b'\n'),
                    Some('r') => cur.push(b'\r'),
                    Some('t') => cur.push(b'\t'),
                    Some('x') => {
                        let hex: String = chars.by_ref().take(2).collect();
                        let byte = u8::from_str_radix(&hex, 16).map_err(|_| format!("Invalid escape \\x{}", hex))?;
                        cur.push(byte);
                    }
                    Some(c) => {
                        let mut buf = [0u8; 4];
                        cur.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                    }
                    None => return Err("Unterminated escape".to_string()),
                },
                c => {
                    let mut buf = [0u8; 4];
                    cur.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                }
            },
            Some(_) => {
                if ch == '\'' {
                    quote = None;
                } else {
                    let mut buf = [0u8; 4];
                    cur.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
            }
            None => match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    has_token = true;
                }
                c if c.is_whitespace() => {
                    if has_token {
                        parts.push(std::mem::take(&mut cur));
                        has_token = false;
                    }
                }
                c => {
                    let mut buf = [0u8; 4];
                    cur.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                    has_token = true;
                }
            },
        }
    }
    if quote.is_some() {
        return Err("Unbalanced quotes".to_string());
    }
    if has_token {
        parts.push(cur);
    }
    Ok(parts)
}

fn quote_bytes(data: &[u8]) -> String {
    match std::str::from_utf8(data) {
        Ok(s) => format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")),
        Err(_) => {
            let mut out = String::from("\"");
            for &b in data {
                match b {
                    b'"' => out.push_str("\\\""),
                    b'\\' => out.push_str("\\\\"),
                    0x20..=0x7e => out.push(b as char),
                    b'\n' => out.push_str("\\n"),
                    b'\r' => out.push_str("\\r"),
                    b'\t' => out.push_str("\\t"),
                    _ => out.push_str(&format!("\\x{:02x}", b)),
                }
            }
            out.push('"');
            out
        }
    }
}

fn format_list<'a>(items: impl Iterator<Item = &'a redis::Value>, indent: usize, empty: &str) -> String {
    let pad = "   ".repeat(indent);
    let lines: Vec<String> = items
        .enumerate()
        .map(|(i, item)| {
            let prefix = if i == 0 { String::new() } else { pad.clone() };
            format!("{}{}) {}", prefix, i + 1, format_redis_value(item, indent + 1))
        })
        .collect();
    if lines.is_empty() {
        empty.to_string()
    } else {
        lines.join("\n")
    }
}

fn format_redis_value(value: &redis::Value, indent: usize) -> String {
    use redis::Value as V;
    match value {
        V::Nil => "(nil)".to_string(),
        V::Int(i) => format!("(integer) {}", i),
        V::BulkString(data) => quote_bytes(data),
        V::Array(arr) => format_list(arr.iter(), indent, "(empty array)"),
        V::Set(items) => format_list(items.iter(), indent, "(empty set)"),
        V::Push { data, .. } => format_list(data.iter(), indent, "(empty push)"),
        V::SimpleString(s) => s.clone(),
        V::Okay => "OK".to_string(),
        V::Map(pairs) => {
            if pairs.is_empty() {
                return "(empty map)".to_string();
            }
            let pad = "   ".repeat(indent);
            pairs
                .iter()
                .enumerate()
                .map(|(i, (k, v))| {
                    let prefix = if i == 0 { String::new() } else { pad.clone() };
                    format!("{}{}) {} => {}", prefix, i + 1, format_redis_value(k, 0), format_redis_value(v, indent + 1))
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        V::Double(f) => format!("(double) {}", f),
        V::Boolean(b) => format!("(boolean) {}", b),
        V::VerbatimString { text, .. } => text.clone(),
        V::BigNumber(n) => format!("(big number) {}", n),
        V::Attribute { data, .. } => format_redis_value(data, indent),
        V::ServerError(e) => format!("(error) {}", e.details().unwrap_or("unknown")),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<Vec<u8>> {
        v.iter().map(|x| x.as_bytes().to_vec()).collect()
    }

    #[test]
    fn tokenizes_like_redis_cli() {
        assert_eq!(parse_command_line("SET a b").unwrap(), s(&["SET", "a", "b"]));
        assert_eq!(parse_command_line("  SET   a  \"hello world\" ").unwrap(), s(&["SET", "a", "hello world"]));
        assert_eq!(parse_command_line("SET a 'it\\'s'").unwrap_err(), "Unbalanced quotes");
        assert_eq!(parse_command_line("SET a \"x\\ny\"").unwrap(), s(&["SET", "a", "x\ny"]));
        assert_eq!(parse_command_line("SET a \"\\x41\"").unwrap(), s(&["SET", "a", "A"]));
        assert_eq!(parse_command_line("SET a \"\"").unwrap(), s(&["SET", "a", ""]));
        assert!(parse_command_line("GET \"oops").is_err());
    }

    /// Runs only when REDIS_TEST_URL points at a disposable Redis (it writes keys).
    #[tokio::test]
    async fn integration_scan_and_detail() {
        use crate::redis_client::Auth;
        let Ok(url) = std::env::var("REDIS_TEST_URL") else { return };
        let _serial = crate::test_support::REDIS_TEST_URL_LOCK.lock().await;
        let st = RedisState::new();
        st.connect("t", "t", &url, Auth::default()).await.unwrap();
        let conn = st.get_active_connection().await.unwrap();
        conn.query::<()>(&redis::cmd("FLUSHDB")).await.unwrap();

        let mut pipe = redis::pipe();
        for i in 0..5000 {
            pipe.cmd("SET").arg(format!("user:{}:name", i)).arg("x").ignore();
        }
        for i in 0..300 {
            pipe.cmd("HSET").arg(format!("cart:{}", i)).arg("f").arg("v").ignore();
        }
        for i in 0..1200 {
            pipe.cmd("HSET").arg("big:hash").arg(format!("f{}", i)).arg(i).ignore();
        }
        pipe.cmd("SET").arg("big:str").arg("a".repeat(MAX_STRING_BYTES + 10)).ignore();
        pipe.cmd("RPUSH").arg("l").arg("a").arg("b").arg("a").ignore();
        conn.query_pipe::<()>(&pipe).await.unwrap();
        let total = 5000 + 300 + 3;

        let (_, mut con) = st.get_master_connections().await.unwrap().remove(0);

        // Full scan in pages must return every key exactly once.
        let mut seen = HashSet::new();
        let mut cur = 0u64;
        let mut pages = 0;
        loop {
            let (next, entries) = scan_node(&mut con, cur, "*", 1000, "").await.unwrap();
            pages += 1;
            for e in entries {
                seen.insert(e.name);
            }
            if next == 0 { break; }
            cur = next;
        }
        assert_eq!(seen.len(), total, "pages={}", pages);

        // Type-filtered + pattern scan.
        let (next, hashes) = scan_node(&mut con, 0, "cart:*", 10_000, "hash").await.unwrap();
        assert_eq!(next, 0);
        assert_eq!(hashes.len(), 300);
        assert!(hashes.iter().all(|e| e.key_type == "hash"));

        // Native fallback path gives the same answer.
        let mut typed = true;
        let mut cur = 0u64;
        let mut n = 0;
        loop {
            let (next, e) = scan_step_native(&mut con, cur, "cart:*", "hash", &mut typed).await.unwrap();
            n += e.len();
            if next == 0 { break; }
            cur = next;
        }
        assert_eq!(n, 300);

        // Detail via EVALSHA: partial hash, truncated string, list.
        let res: (String, i64, usize, Vec<Vec<u8>>, i64) = conn
            .invoke_script(detail_script(), &["big:hash"], &["500".into(), MAX_STRING_BYTES.to_string()])
            .await
            .unwrap();
        assert_eq!((res.0.as_str(), res.2, res.4), ("hash", 1200, 1));
        let d = build_detail("big:hash", res.0, res.1, res.2, res.3, res.4 == 1);
        assert!(matches!(d.value, KeyValue::Hash(ref f) if !f.is_empty()));

        let res: (String, i64, usize, Vec<Vec<u8>>, i64) = conn
            .invoke_script(detail_script(), &["big:str"], &["500".into(), MAX_STRING_BYTES.to_string()])
            .await
            .unwrap();
        assert_eq!((res.2, res.3[0].len(), res.4), (MAX_STRING_BYTES + 10, MAX_STRING_BYTES, 1));

        let fb = key_detail_fallback(&conn, "big:str", 500).await.unwrap();
        assert!(fb.truncated && fb.size == MAX_STRING_BYTES + 10);
        let fb = key_detail_fallback(&conn, "l", 2).await.unwrap();
        assert!(fb.truncated && fb.size == 3);

        let missing: (String, i64, usize, Vec<Vec<u8>>, i64) = conn
            .invoke_script(detail_script(), &["nope"], &["500".into(), "10".into()])
            .await
            .unwrap();
        assert_eq!(missing.0, "none");

        conn.query::<()>(&redis::cmd("FLUSHDB")).await.unwrap();
    }

    #[test]
    fn formats_binary_and_nested() {
        assert_eq!(quote_bytes(b"hi"), "\"hi\"");
        assert_eq!(quote_bytes(&[0xff, b'a']), "\"\\xffa\"");
        let v = redis::Value::Array(vec![redis::Value::Int(1), redis::Value::Nil]);
        assert_eq!(format_redis_value(&v, 0), "1) (integer) 1\n2) (nil)");
    }
}
