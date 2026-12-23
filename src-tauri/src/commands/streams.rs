//! Redis Streams: detail (XINFO), newest-first paging (XREVRANGE) and writes (XADD / XDEL).

use crate::redis_client::{RedisConnection, RedisState};
use redis::Value;
use serde::Serialize;
use tauri::State;

/// Entries loaded with the key detail and per "Load older" page by default.
pub const STREAM_PAGE: usize = 100;
const MAX_STREAM_PAGE: usize = 5_000;

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct StreamEntry {
    pub id: String,
    /// Field/value pairs in insertion order (fields may repeat in a stream entry).
    pub fields: Vec<(String, String)>,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct StreamGroup {
    pub name: String,
    pub consumers: u64,
    pub pending: u64,
    pub last_delivered_id: String,
    /// Redis 7+: logical number of entries read by the group.
    pub entries_read: Option<u64>,
    /// Redis 7+: entries not yet delivered to the group (None when unknown).
    pub lag: Option<u64>,
}

#[derive(Serialize, Debug)]
pub struct StreamData {
    pub length: u64,
    pub first_id: Option<String>,
    pub last_id: Option<String>,
    pub last_generated_id: Option<String>,
    pub groups: Vec<StreamGroup>,
    /// Newest first.
    pub entries: Vec<StreamEntry>,
    /// Pass back as `before` to load older entries; None when the oldest entry is loaded.
    pub next_before: Option<String>,
}

#[derive(Serialize, Debug)]
pub struct StreamPage {
    pub entries: Vec<StreamEntry>,
    pub next_before: Option<String>,
}

fn e2s(e: redis::RedisError) -> String {
    e.to_string()
}

// ─── Value helpers (RESP2 flat arrays and RESP3 maps) ───────────────────────

fn val_str(v: &Value) -> Option<String> {
    match v {
        Value::BulkString(b) => Some(String::from_utf8_lossy(b).into_owned()),
        Value::SimpleString(s) => Some(s.clone()),
        Value::VerbatimString { text, .. } => Some(text.clone()),
        Value::Int(i) => Some(i.to_string()),
        Value::Double(d) => Some(d.to_string()),
        Value::Okay => Some("OK".into()),
        _ => None,
    }
}

fn val_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Int(i) => u64::try_from(*i).ok(),
        other => val_str(other)?.parse().ok(),
    }
}

/// `[k1, v1, k2, v2…]` or a RESP3 map, as (key, value) pairs.
fn as_pairs(v: Value) -> Vec<(String, Value)> {
    match v {
        Value::Map(m) => m.into_iter().filter_map(|(k, v)| Some((val_str(&k)?, v))).collect(),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len() / 2);
            let mut it = items.into_iter();
            while let (Some(k), Some(v)) = (it.next(), it.next()) {
                if let Some(k) = val_str(&k) {
                    out.push((k, v));
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// `[id, [f1, v1, …]]` → entry. Fields may be nil for a deleted entry in old servers.
fn parse_entry(v: Value) -> Option<StreamEntry> {
    let Value::Array(mut parts) = v else { return None };
    if parts.is_empty() {
        return None;
    }
    let fields_v = if parts.len() > 1 { parts.remove(1) } else { Value::Nil };
    let id = val_str(&parts[0])?;
    let mut fields = Vec::new();
    if let Value::Array(fv) = fields_v {
        let mut it = fv.into_iter();
        while let (Some(f), Some(v)) = (it.next(), it.next()) {
            fields.push((val_str(&f).unwrap_or_default(), val_str(&v).unwrap_or_default()));
        }
    }
    Some(StreamEntry { id, fields })
}

fn parse_entries(v: Value) -> Vec<StreamEntry> {
    match v {
        Value::Array(items) => items.into_iter().filter_map(parse_entry).collect(),
        _ => Vec::new(),
    }
}

fn parse_groups(v: Value) -> Vec<StreamGroup> {
    let Value::Array(items) = v else { return Vec::new() };
    items
        .into_iter()
        .map(|g| {
            let mut grp = StreamGroup {
                name: String::new(),
                consumers: 0,
                pending: 0,
                last_delivered_id: String::new(),
                entries_read: None,
                lag: None,
            };
            for (k, v) in as_pairs(g) {
                match k.as_str() {
                    "name" => grp.name = val_str(&v).unwrap_or_default(),
                    "consumers" => grp.consumers = val_u64(&v).unwrap_or(0),
                    "pending" => grp.pending = val_u64(&v).unwrap_or(0),
                    "last-delivered-id" => grp.last_delivered_id = val_str(&v).unwrap_or_default(),
                    "entries-read" => grp.entries_read = val_u64(&v),
                    "lag" => grp.lag = val_u64(&v),
                    _ => {}
                }
            }
            grp
        })
        .collect()
}

/// Parsed subset of XINFO STREAM.
#[derive(Default, Debug, PartialEq)]
struct StreamInfo {
    length: u64,
    first_id: Option<String>,
    last_id: Option<String>,
    last_generated_id: Option<String>,
}

fn parse_stream_info(v: Value) -> StreamInfo {
    let mut info = StreamInfo::default();
    for (k, v) in as_pairs(v) {
        match k.as_str() {
            "length" => info.length = val_u64(&v).unwrap_or(0),
            "last-generated-id" => info.last_generated_id = val_str(&v),
            "first-entry" => info.first_id = parse_entry(v).map(|e| e.id),
            "last-entry" => info.last_id = parse_entry(v).map(|e| e.id),
            _ => {}
        }
    }
    info
}

// ─── Stream ids ─────────────────────────────────────────────────────────────

/// The id just before `id`, so XREVRANGE can continue exclusively on any Redis
/// version (the `(` prefix needs 6.2+). None when `id` is the smallest possible.
pub fn prev_stream_id(id: &str) -> Option<String> {
    let (ms, seq) = match id.split_once('-') {
        Some((m, s)) => (m.parse::<u64>().ok()?, s.parse::<u64>().ok()?),
        None => (id.parse::<u64>().ok()?, 0),
    };
    if seq > 0 {
        Some(format!("{}-{}", ms, seq - 1))
    } else if ms > 0 {
        Some(format!("{}-{}", ms - 1, u64::MAX))
    } else {
        None
    }
}

/// One page, newest first, strictly older than `before` (or from the newest entry).
async fn read_page(conn: &RedisConnection, key: &str, before: Option<&str>, count: usize) -> Result<StreamPage, String> {
    let end = match before {
        Some(b) => match prev_stream_id(b) {
            Some(p) => p,
            None => return Ok(StreamPage { entries: Vec::new(), next_before: None }),
        },
        None => "+".to_string(),
    };
    // One extra entry tells whether anything older remains.
    let v: Value = conn
        .query(redis::cmd("XREVRANGE").arg(key).arg(&end).arg("-").arg("COUNT").arg(count + 1))
        .await
        .map_err(e2s)?;
    let mut entries = parse_entries(v);
    let next_before = if entries.len() > count {
        entries.truncate(count);
        entries.last().map(|e| e.id.clone())
    } else {
        None
    };
    Ok(StreamPage { entries, next_before })
}

/// Everything the stream view needs in one go (three reads issued concurrently).
pub async fn load_stream(conn: &RedisConnection, key: &str) -> Result<StreamData, String> {
    let mut info_cmd = redis::cmd("XINFO");
    info_cmd.arg("STREAM").arg(key);
    let mut groups_cmd = redis::cmd("XINFO");
    groups_cmd.arg("GROUPS").arg(key);
    let (info, groups, page) = futures::join!(
        conn.query::<Value>(&info_cmd),
        conn.query::<Value>(&groups_cmd),
        read_page(conn, key, None, STREAM_PAGE),
    );
    let page = page?;
    let info = match info {
        Ok(v) => parse_stream_info(v),
        // XINFO denied (ACL) or unavailable: derive what we can.
        Err(_) => {
            let length: u64 = conn.query(redis::cmd("XLEN").arg(key)).await.map_err(e2s)?;
            let first: Value = conn
                .query(redis::cmd("XRANGE").arg(key).arg("-").arg("+").arg("COUNT").arg(1))
                .await
                .map_err(e2s)?;
            StreamInfo {
                length,
                first_id: parse_entries(first).into_iter().next().map(|e| e.id),
                last_id: page.entries.first().map(|e| e.id.clone()),
                last_generated_id: None,
            }
        }
    };
    Ok(StreamData {
        length: info.length,
        first_id: info.first_id,
        last_id: info.last_id,
        last_generated_id: info.last_generated_id,
        groups: groups.map(parse_groups).unwrap_or_default(),
        entries: page.entries,
        next_before: page.next_before,
    })
}

// ─── Commands ───────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_stream_entries(
    state: State<'_, RedisState>,
    key: String,
    before: Option<String>,
    count: Option<usize>,
) -> Result<StreamPage, String> {
    let conn = state.get_active_connection().await?;
    let count = count.unwrap_or(STREAM_PAGE).clamp(1, MAX_STREAM_PAGE);
    read_page(&conn, &key, before.as_deref().filter(|b| !b.is_empty()), count).await
}

/// XADD with an auto-generated id. `maxlen` trims approximately (`MAXLEN ~ n`).
#[tauri::command]
pub async fn stream_add(
    state: State<'_, RedisState>,
    key: String,
    fields: Vec<(String, String)>,
    maxlen: Option<u64>,
) -> Result<String, String> {
    if fields.is_empty() {
        return Err("A stream entry needs at least one field".to_string());
    }
    if fields.iter().any(|(f, _)| f.is_empty()) {
        return Err("Field names cannot be empty".to_string());
    }
    let conn = state.writable_connection().await?;
    let mut cmd = redis::cmd("XADD");
    cmd.arg(&key);
    if let Some(n) = maxlen.filter(|n| *n > 0) {
        cmd.arg("MAXLEN").arg("~").arg(n);
    }
    cmd.arg("*");
    for (f, v) in &fields {
        cmd.arg(f).arg(v);
    }
    let id: Value = conn.query(&cmd).await.map_err(e2s)?;
    Ok(val_str(&id).unwrap_or_default())
}

#[tauri::command]
pub async fn stream_delete(state: State<'_, RedisState>, key: String, ids: Vec<String>) -> Result<u64, String> {
    if ids.is_empty() {
        return Ok(0);
    }
    let conn = state.writable_connection().await?;
    conn.query(redis::cmd("XDEL").arg(&key).arg(&ids)).await.map_err(e2s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bs(s: &str) -> Value {
        Value::BulkString(s.as_bytes().to_vec())
    }

    #[test]
    fn previous_ids() {
        assert_eq!(prev_stream_id("1700000000000-5").as_deref(), Some("1700000000000-4"));
        assert_eq!(prev_stream_id("1700000000000-0").as_deref(), Some("1699999999999-18446744073709551615"));
        assert_eq!(prev_stream_id("12").as_deref(), Some("11-18446744073709551615"));
        assert_eq!(prev_stream_id("0-1").as_deref(), Some("0-0"));
        assert_eq!(prev_stream_id("0-0"), None);
        assert_eq!(prev_stream_id("garbage"), None);
    }

    #[test]
    fn parses_xinfo_resp2() {
        let entry = |id: &str| Value::Array(vec![bs(id), Value::Array(vec![bs("f"), bs("v")])]);
        let v = Value::Array(vec![
            bs("length"),
            Value::Int(3),
            bs("last-generated-id"),
            bs("5-0"),
            bs("groups"),
            Value::Int(1),
            bs("first-entry"),
            entry("1-0"),
            bs("last-entry"),
            entry("5-0"),
        ]);
        let info = parse_stream_info(v);
        assert_eq!(
            info,
            StreamInfo {
                length: 3,
                first_id: Some("1-0".into()),
                last_id: Some("5-0".into()),
                last_generated_id: Some("5-0".into())
            }
        );
        // Empty stream: first/last entry are nil.
        let empty = parse_stream_info(Value::Array(vec![bs("length"), Value::Int(0), bs("first-entry"), Value::Nil]));
        assert_eq!(empty.first_id, None);

        let groups = parse_groups(Value::Array(vec![Value::Array(vec![
            bs("name"),
            bs("g1"),
            bs("consumers"),
            Value::Int(2),
            bs("pending"),
            Value::Int(7),
            bs("last-delivered-id"),
            bs("4-0"),
            bs("entries-read"),
            Value::Int(4),
            bs("lag"),
            Value::Nil,
        ])]));
        assert_eq!(groups.len(), 1);
        assert_eq!((groups[0].name.as_str(), groups[0].consumers, groups[0].pending), ("g1", 2, 7));
        assert_eq!((groups[0].entries_read, groups[0].lag), (Some(4), None));
    }

    /// Runs only when REDIS_TEST_URL points at a disposable Redis (it writes keys).
    #[tokio::test]
    async fn integration_stream_paging() {
        use crate::redis_client::Auth;
        let Ok(url) = std::env::var("REDIS_TEST_URL") else { return };
        let _serial = crate::test_support::REDIS_TEST_URL_LOCK.lock().await;
        let st = RedisState::new();
        st.connect("t", "t", &url, Auth::default()).await.unwrap();
        let conn = st.get_active_connection().await.unwrap();
        let key = "rm-test:stream";
        conn.query::<()>(redis::cmd("DEL").arg(key)).await.unwrap();

        let mut pipe = redis::pipe();
        for i in 0..250u32 {
            // explicit ids, including several in the same millisecond
            pipe.cmd("XADD").arg(key).arg(format!("{}-{}", 1000 + i / 3, i % 3)).arg("n").arg(i).arg("tag").arg("x").ignore();
        }
        pipe.cmd("XGROUP").arg("CREATE").arg(key).arg("workers").arg("0").ignore();
        conn.query_pipe::<()>(&pipe).await.unwrap();

        let data = load_stream(&conn, key).await.unwrap();
        assert_eq!(data.length, 250);
        assert_eq!(data.first_id.as_deref(), Some("1000-0"));
        assert_eq!(data.last_id.as_deref(), Some("1083-0"));
        assert_eq!(data.entries.len(), STREAM_PAGE);
        assert_eq!(data.entries[0].id, "1083-0");
        assert_eq!(data.entries[0].fields, vec![("n".to_string(), "249".to_string()), ("tag".into(), "x".into())]);
        assert_eq!(data.groups.len(), 1);
        assert_eq!(data.groups[0].name, "workers");
        // Redis 7+ reports the lag of a group created at 0: everything is undelivered.
        if let Some(lag) = data.groups[0].lag {
            assert_eq!(lag, 250);
        }
        eprintln!("group: {:?}", data.groups[0]);

        // Walk every page: all 250 entries exactly once, strictly descending.
        let mut all = data.entries.clone();
        let mut before = data.next_before.clone();
        while let Some(b) = before {
            let page = read_page(&conn, key, Some(&b), 70).await.unwrap();
            all.extend(page.entries);
            before = page.next_before;
        }
        assert_eq!(all.len(), 250);
        let ns: Vec<u32> = all.iter().map(|e| e.fields[0].1.parse().unwrap()).collect();
        assert!(ns.windows(2).all(|w| w[0] == w[1] + 1), "not strictly descending");

        // Exact page boundary: no phantom "load older".
        let page = read_page(&conn, key, Some("1000-2"), 2).await.unwrap();
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.next_before, None);

        conn.query::<()>(redis::cmd("DEL").arg(key)).await.unwrap();
    }
}
