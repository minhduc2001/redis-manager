//! Memory analyzer: walks every master with SCAN, samples MEMORY USAGE / TYPE /
//! PTTL in pipelines and aggregates the result into a bounded prefix tree plus
//! the top-N biggest keys.
//!
//! Design goals: fast on tens of millions of keys and gentle on production.
//! - Never KEYS, never a long Lua call: every server round-trip is one SCAN
//!   step or one pipeline of a few hundred cheap O(1)-ish commands.
//! - Masters are walked concurrently; within a node the next SCAN overlaps
//!   with the sampling pipelines of the current batch (normal mode only).
//! - Gentle mode: smaller batches, no overlap and a pause between batches.
//! - Memory stays bounded whatever the key count: children per tree node and
//!   total tree nodes are capped (the rest is folded into "(other)") and the
//!   top-N list is a min-heap of N entries.

use crate::redis_client::{ConnectionEntry, RedisState};
use redis::aio::{ConnectionLike, MultiplexedConnection};
use redis::Value;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::mpsc;

/// Tauri event carrying [`Progress`] payloads.
pub const EVENT: &str = "memory-analysis";

const MAX_CHILDREN: usize = 300;
const MAX_TREE_NODES: usize = 20_000;
const MAX_DEPTH: usize = 8;
const MAX_TOP_N: usize = 1_000;
const PROGRESS_EVERY: Duration = Duration::from_millis(250);


const TYPES: [&str; 7] = ["string", "hash", "list", "set", "zset", "stream", "other"];

fn type_idx(t: &str) -> u8 {
    TYPES.iter().position(|x| *x == t).unwrap_or(TYPES.len() - 1) as u8
}

// ─── Options ────────────────────────────────────────────────────────────────

#[derive(Deserialize, Serialize, Clone, Debug)]
#[serde(default)]
pub struct AnalysisOptions {
    /// SCAN MATCH pattern.
    pub pattern: String,
    /// Separator between key segments; empty = no grouping.
    pub delimiter: String,
    /// Prefix levels to aggregate.
    pub max_depth: usize,
    /// Biggest keys to keep.
    pub top_n: usize,
    /// Smaller batches with pauses, for busy production servers.
    pub gentle: bool,
    /// Group numeric / UUID / long-hex segments as `*` (user:123:cart → user:*:cart).
    pub group_ids: bool,
}

impl Default for AnalysisOptions {
    fn default() -> Self {
        Self {
            pattern: "*".into(),
            delimiter: ":".into(),
            max_depth: 3,
            top_n: 100,
            gentle: false,
            group_ids: true,
        }
    }
}

impl AnalysisOptions {
    fn normalized(mut self) -> Self {
        if self.pattern.trim().is_empty() {
            self.pattern = "*".into();
        }
        self.max_depth = self.max_depth.clamp(1, MAX_DEPTH);
        self.top_n = self.top_n.clamp(1, MAX_TOP_N);
        self
    }
}

// ─── Aggregation ────────────────────────────────────────────────────────────

/// One analysed key.
#[derive(Debug, Clone)]
pub struct Sample {
    pub key: Vec<u8>,
    pub bytes: u64,
    pub ty: u8,
    pub no_ttl: bool,
    pub node: u16,
}

#[derive(Default, Clone, Copy, Debug)]
struct Stats {
    keys: u64,
    bytes: u64,
    no_ttl: u64,
    type_keys: [u64; 7],
    type_bytes: [u64; 7],
}

impl Stats {
    fn add(&mut self, s: &Sample) {
        self.keys += 1;
        self.bytes += s.bytes;
        self.no_ttl += s.no_ttl as u64;
        self.type_keys[s.ty as usize] += 1;
        self.type_bytes[s.ty as usize] += s.bytes;
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Prefix,
    Other,
}

struct Node {
    name: String,
    /// Glob prefix of the keys below this node ("user:*:"), None for "(other)".
    glob: Option<String>,
    kind: Kind,
    stats: Stats,
    /// Keys whose name ends at this level (no further delimiter).
    direct: Stats,
    children: HashMap<String, u32>,
    other: Option<u32>,
}

impl Node {
    fn new(name: String, glob: Option<String>, kind: Kind) -> Self {
        Self { name, glob, kind, stats: Stats::default(), direct: Stats::default(), children: HashMap::new(), other: None }
    }
}

pub struct PrefixTree {
    nodes: Vec<Node>,
    delimiter: Vec<u8>,
    max_depth: usize,
    group_ids: bool,
    max_children: usize,
    max_nodes: usize,
    folded_keys: u64,
}

fn escape_glob(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Segments that are almost certainly identifiers: digits, UUIDs, long hex.
pub fn is_id_like(seg: &[u8]) -> bool {
    if seg.is_empty() {
        return false;
    }
    if seg.iter().all(u8::is_ascii_digit) {
        return true;
    }
    if seg.len() == 36
        && seg
            .iter()
            .enumerate()
            .all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { *b == b'-' } else { b.is_ascii_hexdigit() })
    {
        return true;
    }
    seg.len() >= 16 && seg.iter().all(u8::is_ascii_hexdigit) && seg.iter().any(u8::is_ascii_digit)
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= hay.len() {
        return None;
    }
    if needle.len() == 1 {
        return hay[from..].iter().position(|b| *b == needle[0]).map(|p| p + from);
    }
    hay[from..].windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

impl PrefixTree {
    pub fn new(delimiter: &str, max_depth: usize, group_ids: bool) -> Self {
        Self::with_limits(delimiter, max_depth, group_ids, MAX_CHILDREN, MAX_TREE_NODES)
    }

    pub fn with_limits(delimiter: &str, max_depth: usize, group_ids: bool, max_children: usize, max_nodes: usize) -> Self {
        Self {
            nodes: vec![Node::new(String::new(), Some(String::new()), Kind::Prefix)],
            delimiter: delimiter.as_bytes().to_vec(),
            max_depth,
            group_ids,
            max_children,
            max_nodes,
            folded_keys: 0,
        }
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    fn child(&mut self, parent: usize, seg: &[u8]) -> usize {
        let name: std::borrow::Cow<str> = if self.group_ids && is_id_like(seg) {
            "*".into()
        } else {
            String::from_utf8_lossy(seg)
        };
        if let Some(&i) = self.nodes[parent].children.get(name.as_ref()) {
            return i as usize;
        }
        if self.nodes[parent].children.len() < self.max_children && self.nodes.len() < self.max_nodes {
            let glob = self.nodes[parent].glob.as_ref().map(|g| {
                let seg_glob = if name == "*" { "*".to_string() } else { escape_glob(&name) };
                format!("{}{}{}", g, seg_glob, String::from_utf8_lossy(&self.delimiter))
            });
            let idx = self.nodes.len();
            let name = name.into_owned();
            self.nodes.push(Node::new(name.clone(), glob, Kind::Prefix));
            self.nodes[parent].children.insert(name, idx as u32);
            return idx;
        }
        // Full: fold into this parent's single "(other)" bucket.
        if let Some(o) = self.nodes[parent].other {
            return o as usize;
        }
        let idx = self.nodes.len();
        self.nodes.push(Node::new("(other)".into(), None, Kind::Other));
        self.nodes[parent].other = Some(idx as u32);
        idx
    }

    pub fn insert(&mut self, s: &Sample) {
        let mut cur = 0usize;
        self.nodes[0].stats.add(s);
        let mut pos = 0usize;
        for _ in 0..self.max_depth {
            let Some(end) = find(&s.key, &self.delimiter, pos) else { break };
            let next = self.child(cur, &s.key[pos..end]);
            cur = next;
            self.nodes[cur].stats.add(s);
            if self.nodes[cur].kind == Kind::Other {
                self.folded_keys += 1;
                return;
            }
            pos = end + self.delimiter.len();
        }
        self.nodes[cur].direct.add(s);
    }

    fn report_node(&self, idx: usize, is_root: bool) -> TreeNode {
        let n = &self.nodes[idx];
        let delim = String::from_utf8_lossy(&self.delimiter);
        let prefix = n.glob.clone().unwrap_or_default();
        let mut children: Vec<TreeNode> = n.children.values().map(|&c| self.report_node(c as usize, false)).collect();
        if let Some(o) = n.other {
            children.push(self.report_node(o as usize, false));
        }
        // A node with sub-prefixes also lists the keys that end at its own level.
        if n.direct.keys > 0 && (is_root || !children.is_empty()) {
            let label = if is_root { "(no prefix)".to_string() } else { format!("(keys directly under {}{})", n.name, delim) };
            children.push(TreeNode::from_stats(label, prefix.clone(), None, "keys", &n.direct, Vec::new()));
        }
        children.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
        let kind = match n.kind {
            Kind::Prefix => "prefix",
            Kind::Other => "other",
        };
        let pattern = n.glob.as_ref().map(|g| format!("{}*", g));
        TreeNode::from_stats(n.name.clone(), prefix, pattern, kind, &n.stats, children)
    }

    pub fn report(&self) -> TreeNode {
        self.report_node(0, true)
    }
}

/// (bytes, key, type index, no TTL, node index), ordered by size first.
type Ranked = (u64, Vec<u8>, u8, bool, u16);

/// Keeps the N biggest keys (min-heap: the smallest kept key is evicted first).
pub struct TopKeys {
    n: usize,
    heap: BinaryHeap<Reverse<Ranked>>,
}

impl TopKeys {
    pub fn new(n: usize) -> Self {
        Self { n, heap: BinaryHeap::with_capacity(n + 1) }
    }

    pub fn offer(&mut self, s: &Sample) {
        if self.heap.len() < self.n {
            self.heap.push(Reverse((s.bytes, s.key.clone(), s.ty, s.no_ttl, s.node)));
        } else if self.heap.peek().is_some_and(|Reverse(min)| s.bytes > min.0) {
            self.heap.pop();
            self.heap.push(Reverse((s.bytes, s.key.clone(), s.ty, s.no_ttl, s.node)));
        }
    }

    pub fn sorted(&self, nodes: &[String]) -> Vec<BigKey> {
        let mut v: Vec<BigKey> = self
            .heap
            .iter()
            .map(|Reverse((bytes, key, ty, no_ttl, node))| BigKey {
                key: String::from_utf8_lossy(key).into_owned(),
                bytes: *bytes,
                key_type: TYPES[*ty as usize],
                no_ttl: *no_ttl,
                node: nodes.get(*node as usize).cloned().unwrap_or_default(),
            })
            .collect();
        v.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.key.cmp(&b.key)));
        v
    }
}

// ─── Report types ───────────────────────────────────────────────────────────

#[derive(Serialize, Clone, Debug)]
pub struct TypeStat {
    pub key_type: &'static str,
    pub keys: u64,
    pub bytes: u64,
}

#[derive(Serialize, Clone, Debug)]
pub struct TreeNode {
    /// Segment name ("user", "*", "(other)", "(no prefix)").
    pub name: String,
    /// Full prefix of this node ("user:*:"); for "keys" rows, the parent's prefix.
    pub prefix: String,
    /// SCAN pattern matching the keys of this node, when one exists.
    pub pattern: Option<String>,
    /// "prefix" | "other" | "keys"
    pub kind: &'static str,
    pub keys: u64,
    pub bytes: u64,
    pub no_ttl: u64,
    /// Non-empty types, biggest memory first.
    pub types: Vec<TypeStat>,
    pub children: Vec<TreeNode>,
}

impl TreeNode {
    fn from_stats(name: String, prefix: String, pattern: Option<String>, kind: &'static str, s: &Stats, children: Vec<TreeNode>) -> Self {
        let mut types: Vec<TypeStat> = (0..TYPES.len())
            .filter(|&i| s.type_keys[i] > 0)
            .map(|i| TypeStat { key_type: TYPES[i], keys: s.type_keys[i], bytes: s.type_bytes[i] })
            .collect();
        types.sort_by(|a, b| b.bytes.cmp(&a.bytes));
        Self { name, prefix, pattern, kind, keys: s.keys, bytes: s.bytes, no_ttl: s.no_ttl, types, children }
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct BigKey {
    pub key: String,
    pub bytes: u64,
    pub key_type: &'static str,
    pub no_ttl: bool,
    /// Master that holds the key (cluster), or the server address.
    pub node: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct AnalysisReport {
    pub job: u64,
    pub options: AnalysisOptions,
    /// Keys returned by SCAN (matching the pattern).
    pub scanned: u64,
    /// DBSIZE summed over masters when the scan started.
    pub total: u64,
    /// Keys analysed (scanned minus keys that vanished mid-scan).
    pub analysed: u64,
    pub vanished: u64,
    pub bytes: u64,
    pub elapsed_ms: u64,
    pub nodes: Vec<String>,
    pub root: TreeNode,
    pub top_keys: Vec<BigKey>,
    /// Keys aggregated into "(other)" buckets because of the tree size caps.
    pub folded_keys: u64,
    pub tree_nodes: usize,
    /// False when cancelled or when a node failed (see `errors`).
    pub complete: bool,
    pub cancelled: bool,
    pub errors: Vec<String>,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Progress {
    pub job: u64,
    pub scanned: u64,
    pub total: u64,
    pub bytes: u64,
    pub vanished: u64,
    pub elapsed_ms: u64,
    pub nodes_done: usize,
    pub nodes_total: usize,
    pub done: bool,
    pub cancelled: bool,
    pub error: Option<String>,
}

// ─── Job control ────────────────────────────────────────────────────────────

const RUNNING: u8 = 0;
const CANCELLED: u8 = 1;
const CONNECTION_LOST: u8 = 2;

#[derive(Default)]
pub struct JobCtl {
    stop: AtomicU8,
    finished: AtomicBool,
}

impl JobCtl {
    pub fn cancel(&self) {
        let _ = self.stop.compare_exchange(RUNNING, CANCELLED, Ordering::SeqCst, Ordering::SeqCst);
    }
    fn connection_lost(&self) {
        let _ = self.stop.compare_exchange(RUNNING, CONNECTION_LOST, Ordering::SeqCst, Ordering::SeqCst);
    }
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed) != RUNNING
    }
}

// ─── Engine ─────────────────────────────────────────────────────────────────

struct Batch {
    scanned: u64,
    samples: Vec<Sample>,
}

enum Msg {
    Batch(Batch),
    NodeDone(Option<String>),
}

fn fatal_memory_error(msg: &str) -> Option<String> {
    let l = msg.to_lowercase();
    if l.contains("unknown command") || l.contains("unknown subcommand") {
        Some("MEMORY USAGE is not available on this server (Redis 4.0 or newer is required, and the command must not be renamed or disabled).".into())
    } else if l.contains("noperm") {
        Some("This user is not allowed to run MEMORY USAGE (ACL). Grant +memory|usage, +scan, +type and +pttl to analyse memory.".into())
    } else {
        None
    }
}

async fn scan_step(con: &mut MultiplexedConnection, cursor: u64, pattern: &str, count: usize) -> Result<(u64, Vec<Vec<u8>>), String> {
    let mut cmd = redis::cmd("SCAN");
    cmd.arg(cursor);
    if pattern != "*" {
        cmd.arg("MATCH").arg(pattern);
    }
    cmd.arg("COUNT").arg(count);
    cmd.query_async(con).await.map_err(|e| e.to_string())
}

/// MEMORY USAGE + TYPE + PTTL for one chunk in a single pipeline. Keys that
/// vanished between SCAN and the pipeline are dropped (counted by the caller).
async fn sample_chunk(mut con: MultiplexedConnection, keys: &[Vec<u8>], node: u16) -> Result<Vec<Sample>, String> {
    let mut pipe = redis::pipe();
    for k in keys {
        pipe.cmd("MEMORY").arg("USAGE").arg(k.as_slice());
        pipe.cmd("TYPE").arg(k.as_slice());
        pipe.cmd("PTTL").arg(k.as_slice());
    }
    // Raw replies: one failing command (MOVED during resharding…) must not fail the batch.
    let replies = con.req_packed_commands(&pipe, 0, keys.len() * 3).await.map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(keys.len());
    for (k, r) in keys.iter().zip(replies.chunks(3)) {
        let [mem, ty, ttl] = r else { continue };
        let bytes = match mem {
            Value::Int(n) if *n >= 0 => *n as u64,
            Value::ServerError(e) => {
                let msg = format!("{} {}", e.code(), e.details().unwrap_or(""));
                if let Some(fatal) = fatal_memory_error(&msg) {
                    return Err(fatal);
                }
                continue;
            }
            _ => continue, // nil: key vanished
        };
        let ty = match ty {
            Value::SimpleString(s) => s.as_str(),
            Value::BulkString(b) => std::str::from_utf8(b).unwrap_or("other"),
            Value::Okay => "other",
            _ => continue,
        };
        if ty == "none" {
            continue;
        }
        let no_ttl = match ttl {
            Value::Int(-2) => continue,
            Value::Int(-1) => true,
            _ => false,
        };
        out.push(Sample { key: k.clone(), bytes, ty: type_idx(ty), no_ttl, node });
    }
    Ok(out)
}

/// MEMORY USAGE + TYPE + PTTL for every key of one SCAN page, in pipelines of
/// `chunk` keys sent concurrently on the multiplexed connection.
async fn sample_page(con: MultiplexedConnection, keys: Vec<Vec<u8>>, node: u16, chunk: usize) -> Result<(u64, Vec<Sample>), String> {
    let parts = futures::future::join_all(keys.chunks(chunk).map(|c| sample_chunk(con.clone(), c, node))).await;
    let mut out = Vec::with_capacity(keys.len());
    for p in parts {
        out.extend(p?);
    }
    Ok((keys.len() as u64, out))
}

struct Tuning {
    /// SCAN COUNT hint.
    count: usize,
    /// Keys per pipeline.
    chunk: usize,
    /// SCAN pages being sampled concurrently per node.
    in_flight: usize,
    /// Gentle mode: minimum pause between pages; the pause also grows with the
    /// time the last page took, so a slow (busy) server gets more room.
    min_pause: Option<Duration>,
}

const NORMAL: Tuning = Tuning { count: 1_000, chunk: 500, in_flight: 2, min_pause: None };
const GENTLE: Tuning = Tuning { count: 500, chunk: 500, in_flight: 1, min_pause: Some(Duration::from_millis(10)) };

async fn scan_worker(node: u16, con: MultiplexedConnection, opts: &AnalysisOptions, ctl: &JobCtl, tx: &mpsc::Sender<Msg>) -> Result<(), String> {
    use futures::stream::{FuturesUnordered, StreamExt};
    let t = if opts.gentle { &GENTLE } else { &NORMAL };
    let mut scan_con = con.clone();
    let mut cursor = Some(0u64);
    let mut in_flight = FuturesUnordered::new();
    let mut last = Instant::now();

    loop {
        // SCAN is sequential (each cursor comes from the previous reply); keep
        // up to `in_flight` pages being sampled meanwhile.
        while in_flight.len() < t.in_flight && !ctl.stopped() {
            let Some(c) = cursor else { break };
            let (next, keys) = scan_step(&mut scan_con, c, &opts.pattern, t.count).await?;
            cursor = (next != 0).then_some(next);
            in_flight.push(sample_page(con.clone(), keys, node, t.chunk));
        }
        let Some(res) = in_flight.next().await else { return Ok(()) };
        let (scanned, samples) = res?;
        if tx.send(Msg::Batch(Batch { scanned, samples })).await.is_err() {
            return Ok(()); // aggregator gone
        }
        if ctl.stopped() {
            return Ok(());
        }
        if let Some(min) = t.min_pause {
            tokio::time::sleep(last.elapsed().max(min)).await;
            last = Instant::now();
        }
    }
}

/// Probe once so an old / locked-down server fails with a clear message.
async fn check_memory_usage(con: &MultiplexedConnection) -> Result<(), String> {
    let r: redis::RedisResult<Option<u64>> = redis::cmd("MEMORY")
        .arg("USAGE")
        .arg("__redis_manager_probe__")
        .query_async(&mut con.clone())
        .await;
    match r {
        Ok(_) => Ok(()),
        // Cluster node: the probe key lives in another slot, but the command exists.
        Err(e) if matches!(e.kind(), redis::ErrorKind::Moved | redis::ErrorKind::Ask) => Ok(()),
        Err(e) => Err(fatal_memory_error(&e.to_string()).unwrap_or_else(|| format!("MEMORY USAGE failed: {}", e))),
    }
}

/// Runs a full analysis over `masters`. `on_progress` is called at most every
/// [`PROGRESS_EVERY`]. Cancellation (via `ctl`) returns a partial report.
pub async fn analyze(
    job: u64,
    masters: Vec<(String, MultiplexedConnection)>,
    opts: AnalysisOptions,
    ctl: &JobCtl,
    mut on_progress: impl FnMut(&Progress),
) -> Result<AnalysisReport, String> {
    let opts = opts.normalized();
    let started = Instant::now();
    let first = masters.first().ok_or("No connection")?;
    check_memory_usage(&first.1).await?;

    let sizes = futures::future::join_all(masters.iter().map(|(_, c)| {
        let mut c = c.clone();
        async move { redis::cmd("DBSIZE").query_async::<u64>(&mut c).await.unwrap_or(0) }
    }))
    .await;
    let total: u64 = sizes.iter().sum();
    let node_names: Vec<String> = masters.iter().map(|(a, _)| a.clone()).collect();
    let nodes_total = masters.len();

    let (tx, mut rx) = mpsc::channel::<Msg>(32);
    let workers = futures::future::join_all(masters.into_iter().enumerate().map(|(i, (_, con))| {
        let tx = tx.clone();
        let opts = &opts;
        async move {
            let r = scan_worker(i as u16, con, opts, ctl, &tx).await;
            let _ = tx.send(Msg::NodeDone(r.err())).await;
        }
    }));
    drop(tx);

    let mut tree = PrefixTree::new(&opts.delimiter, opts.max_depth, opts.group_ids);
    let mut top = TopKeys::new(opts.top_n);
    let mut p = Progress { job, total, nodes_total, ..Default::default() };
    let mut errors: Vec<String> = Vec::new();
    let mut last_emit = Instant::now();

    let aggregate = async {
        while let Some(msg) = rx.recv().await {
            match msg {
                Msg::Batch(b) => {
                    p.scanned += b.scanned;
                    p.vanished += b.scanned - b.samples.len() as u64;
                    for s in &b.samples {
                        p.bytes += s.bytes;
                        tree.insert(s);
                        top.offer(s);
                    }
                }
                Msg::NodeDone(err) => {
                    p.nodes_done += 1;
                    if let Some(e) = err {
                        // A fatal MEMORY USAGE error is the same on every node: stop everything.
                        if e.starts_with("MEMORY USAGE") || e.starts_with("This user") {
                            ctl.cancel();
                        }
                        errors.push(e);
                    }
                }
            }
            if last_emit.elapsed() >= PROGRESS_EVERY {
                last_emit = Instant::now();
                p.elapsed_ms = started.elapsed().as_millis() as u64;
                on_progress(&p);
            }
        }
    };
    futures::join!(workers, aggregate);

    let stop = ctl.stop.load(Ordering::SeqCst);
    if stop == CONNECTION_LOST {
        return Err("The connection changed or was closed; the analysis was stopped.".into());
    }
    let analysed = p.scanned - p.vanished;
    if analysed == 0 && !errors.is_empty() {
        let mut uniq = errors.clone();
        uniq.sort();
        uniq.dedup();
        return Err(uniq.join("; "));
    }
    let cancelled = stop == CANCELLED && errors.is_empty();
    Ok(AnalysisReport {
        job,
        scanned: p.scanned,
        total,
        analysed,
        vanished: p.vanished,
        bytes: p.bytes,
        elapsed_ms: started.elapsed().as_millis() as u64,
        root: tree.report(),
        top_keys: top.sorted(&node_names),
        folded_keys: tree.folded_keys,
        tree_nodes: tree.node_count(),
        complete: stop == RUNNING && errors.is_empty(),
        cancelled,
        errors,
        nodes: node_names,
        options: opts,
    })
}

// ─── Tauri commands ─────────────────────────────────────────────────────────

#[derive(Default)]
pub struct AnalysisState {
    next_id: AtomicU64,
    inner: StdMutex<AnalysisInner>,
}

#[derive(Default)]
struct AnalysisInner {
    running: HashMap<u64, Arc<JobCtl>>,
    /// Only the latest finished report is kept.
    last: Option<AnalysisReport>,
}

fn same_connection(a: &ConnectionEntry, b: &ConnectionEntry) -> bool {
    // `db` too: switching database re-opens the node under the same url.
    a.url == b.url && a.mode == b.mode && a.db == b.db
}

#[tauri::command]
pub async fn start_memory_analysis<R: tauri::Runtime>(
    app: AppHandle<R>,
    state: State<'_, RedisState>,
    jobs: State<'_, AnalysisState>,
    options: Option<AnalysisOptions>,
) -> Result<u64, String> {
    let opts = options.unwrap_or_default().normalized();
    let conn_id = state.active_id.lock().await.clone().ok_or_else(|| "No active connection".to_string())?;
    let entry = state.get_active_entry().await?;
    let masters = state.get_master_connections().await?;

    let job = jobs.next_id.fetch_add(1, Ordering::SeqCst) + 1;
    let ctl = Arc::new(JobCtl::default());
    {
        let mut inner = jobs.inner.lock().map_err(|_| "analysis state poisoned")?;
        // One analysis at a time: a new one supersedes any running job.
        for c in inner.running.values() {
            c.cancel();
        }
        inner.running.insert(job, ctl.clone());
        inner.last = None;
    }

    // Watch the connection: switching or closing it stops the job.
    let (active_ref, conns_ref) = (state.active_id.clone(), state.connections.clone());
    let watch_ctl = ctl.clone();
    tauri::async_runtime::spawn(async move {
        while !watch_ctl.finished.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let still_active = active_ref.lock().await.as_deref() == Some(conn_id.as_str());
            let same = conns_ref.lock().await.get(&conn_id).is_some_and(|e| same_connection(e, &entry));
            if !still_active || !same {
                watch_ctl.connection_lost();
                break;
            }
        }
    });

    let app2 = app.clone();
    tauri::async_runtime::spawn(async move {
        let res = analyze(job, masters, opts, &ctl, |p| {
            let _ = app2.emit(EVENT, p);
        })
        .await;
        ctl.finished.store(true, Ordering::SeqCst);
        let mut done = Progress { job, done: true, ..Default::default() };
        match &res {
            Ok(r) => {
                done.scanned = r.scanned;
                done.total = r.total;
                done.bytes = r.bytes;
                done.vanished = r.vanished;
                done.elapsed_ms = r.elapsed_ms;
                done.nodes_done = r.nodes.len();
                done.nodes_total = r.nodes.len();
                done.cancelled = r.cancelled;
            }
            Err(e) => done.error = Some(e.clone()),
        }
        if let Some(jobs) = app.try_state::<AnalysisState>() {
            if let Ok(mut inner) = jobs.inner.lock() {
                inner.running.remove(&job);
                // A superseded job finishing late must not replace the newer result.
                let newest = jobs.next_id.load(Ordering::SeqCst) == job;
                if let (true, Ok(r)) = (newest, res) {
                    inner.last = Some(r);
                }
            }
        }
        let _ = app.emit(EVENT, &done);
    });
    Ok(job)
}

#[tauri::command]
pub fn cancel_memory_analysis(jobs: State<'_, AnalysisState>, job: u64) -> Result<bool, String> {
    let inner = jobs.inner.lock().map_err(|_| "analysis state poisoned")?;
    Ok(match inner.running.get(&job) {
        Some(c) => {
            c.cancel();
            true
        }
        None => false,
    })
}

#[tauri::command]
pub fn get_memory_analysis_result(jobs: State<'_, AnalysisState>, job: u64) -> Result<AnalysisReport, String> {
    let inner = jobs.inner.lock().map_err(|_| "analysis state poisoned")?;
    match &inner.last {
        Some(r) if r.job == job => Ok(r.clone()),
        _ if inner.running.contains_key(&job) => Err("The analysis is still running".into()),
        _ => Err("No result for this analysis (it failed or was superseded)".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(key: &str, bytes: u64, ty: &str, no_ttl: bool) -> Sample {
        Sample { key: key.as_bytes().to_vec(), bytes, ty: type_idx(ty), no_ttl, node: 0 }
    }

    fn find_child<'a>(n: &'a TreeNode, name: &str) -> &'a TreeNode {
        n.children.iter().find(|c| c.name == name).unwrap_or_else(|| panic!("no child {name} in {:?}", n.children.iter().map(|c| &c.name).collect::<Vec<_>>()))
    }

    #[test]
    fn builds_prefix_tree() {
        let mut t = PrefixTree::new(":", 3, true);
        t.insert(&s("user:1:name", 100, "string", true));
        t.insert(&s("user:2:name", 50, "string", false));
        t.insert(&s("user:2:cart", 400, "hash", true));
        t.insert(&s("session:abc", 10, "string", false));
        t.insert(&s("plain", 7, "list", true));
        let r = t.report();
        assert_eq!((r.keys, r.bytes, r.no_ttl), (5, 567, 3));
        let user = find_child(&r, "user");
        assert_eq!((user.keys, user.bytes, user.kind), (3, 550, "prefix"));
        assert_eq!(user.pattern.as_deref(), Some("user:*"));
        // numeric ids are grouped
        let ids = find_child(user, "*");
        assert_eq!(ids.keys, 3);
        assert_eq!(ids.prefix, "user:*:");
        assert_eq!(ids.pattern.as_deref(), Some("user:*:*"));
        assert_eq!(ids.types[0].key_type, "hash"); // dominant by memory
        assert_eq!(ids.types[0].bytes, 400);
        // top-level key without delimiter shows as "(no prefix)"
        let np = find_child(&r, "(no prefix)");
        assert_eq!((np.keys, np.kind), (1, "keys"));
        // children sorted by memory
        assert_eq!(r.children[0].name, "user");
    }

    #[test]
    fn respects_depth_and_direct_keys() {
        let mut t = PrefixTree::new(":", 1, false);
        t.insert(&s("a:b:c:d", 1, "string", true));
        t.insert(&s("a:x", 2, "string", true));
        let r = t.report();
        let a = find_child(&r, "a");
        assert!(a.children.is_empty(), "depth 1 must not create grandchildren");
        assert_eq!(a.keys, 2);

        // depth 2: a has child b and direct key a:x
        let mut t = PrefixTree::new(":", 2, false);
        t.insert(&s("a:b:c", 1, "string", true));
        t.insert(&s("a:x", 2, "string", true));
        let r = t.report();
        let a = find_child(&r, "a");
        assert_eq!(a.children.len(), 2);
        assert_eq!(find_child(a, "b").keys, 1);
        let direct = a.children.iter().find(|c| c.kind == "keys").unwrap();
        assert_eq!((direct.keys, direct.bytes), (1, 2));
    }

    #[test]
    fn multi_byte_and_empty_delimiters() {
        let mut t = PrefixTree::new("::", 3, false);
        t.insert(&s("app::cache::x", 5, "string", true));
        t.insert(&s("app:single", 5, "string", true));
        let r = t.report();
        assert_eq!(find_child(find_child(&r, "app"), "cache").keys, 1);
        assert_eq!(find_child(&r, "(no prefix)").keys, 1);

        let mut t = PrefixTree::new("", 3, false);
        t.insert(&s("a:b", 1, "string", true));
        let r = t.report();
        assert_eq!(r.children.len(), 1);
        assert_eq!(r.children[0].kind, "keys");
    }

    #[test]
    fn folds_children_over_cap() {
        let mut t = PrefixTree::with_limits(":", 2, false, 10, 1_000);
        for i in 0..100 {
            t.insert(&s(&format!("tenant{}:k:{}", i, i), 10, "string", true));
        }
        let r = t.report();
        assert_eq!(r.keys, 100);
        let other = find_child(&r, "(other)");
        assert_eq!((other.kind, other.keys, other.bytes), ("other", 90, 900));
        assert!(other.children.is_empty() && other.pattern.is_none());
        assert_eq!(r.children.iter().filter(|c| c.kind == "prefix").count(), 10);
        assert_eq!(t.folded_keys, 90);
        // sums are preserved
        assert_eq!(r.children.iter().map(|c| c.keys).sum::<u64>(), 100);
    }

    #[test]
    fn global_node_cap_bounds_memory() {
        let mut t = PrefixTree::with_limits(":", 3, false, 1_000, 50);
        for i in 0..10_000 {
            t.insert(&s(&format!("a{}:b{}:c{}:leaf", i % 97, i, i), 1, "string", true));
        }
        // 50 real nodes at most, plus at most one "(other)" per node
        assert!(t.node_count() <= 50 * 2, "nodes = {}", t.node_count());
        let r = t.report();
        assert_eq!(r.keys, 10_000);
        fn sum_leaves(n: &TreeNode) -> u64 {
            if n.children.is_empty() { n.keys } else { n.children.iter().map(sum_leaves).sum() }
        }
        assert_eq!(sum_leaves(&r), 10_000, "every key is accounted for exactly once");
    }

    #[test]
    fn id_detection() {
        for id in ["123", "550e8400-e29b-41d4-a716-446655440000", "5f2b6c8e9a1d4e3f00aa11bb", "0"] {
            assert!(is_id_like(id.as_bytes()), "{id}");
        }
        for word in ["user", "v2", "deadbeef", "abcdefabcdefabcdef", "", "12a"] {
            assert!(!is_id_like(word.as_bytes()), "{word}");
        }
    }

    #[test]
    fn escapes_glob_in_patterns() {
        let mut t = PrefixTree::new(":", 2, false);
        t.insert(&s("we*ird:[x]:k", 1, "string", true));
        let r = t.report();
        let n = find_child(&r, "we*ird");
        assert_eq!(n.pattern.as_deref(), Some("we\\*ird:*"));
        assert_eq!(find_child(n, "[x]").pattern.as_deref(), Some("we\\*ird:\\[x\\]:*"));
    }

    #[test]
    fn keeps_top_n() {
        let mut top = TopKeys::new(3);
        for (i, b) in [5u64, 1, 9, 7, 3, 9, 2].iter().enumerate() {
            top.offer(&s(&format!("k{i}"), *b, "string", true));
        }
        let v = top.sorted(&["n0".to_string()]);
        assert_eq!(v.iter().map(|k| k.bytes).collect::<Vec<_>>(), vec![9, 9, 7]);
        assert_eq!(v[0].key, "k2"); // ties ordered by name
        assert_eq!(v[0].node, "n0");
        let mut small = TopKeys::new(10);
        small.offer(&s("a", 1, "zset", false));
        assert_eq!(small.sorted(&[]).len(), 1);
        assert_eq!(small.sorted(&[])[0].key_type, "zset");
    }

    #[test]
    fn unknown_types_and_errors() {
        assert_eq!(TYPES[type_idx("ReJSON-RL") as usize], "other");
        assert!(fatal_memory_error("ERR unknown command 'MEMORY'").unwrap().contains("4.0"));
        assert!(fatal_memory_error("NOPERM this user has no permissions").unwrap().contains("ACL"));
        assert!(fatal_memory_error("MOVED 123 127.0.0.1:7000").is_none());
    }

    // ─── Integration (gated) ────────────────────────────────────────────────
    //
    // REDIS_TEST_URL=redis://127.0.0.1:6450           standalone (FLUSHDB!)
    // REDIS_TEST_KEYS=1000000                          keys to load (default 200k)
    // REDIS_TEST_CLUSTER_URL=redis://127.0.0.1:6460    cluster seed (FLUSHALL on every master!)
    // REDIS_TEST_CLUSTER_KEYS=600000                   keys to load in the cluster (default 30k)
    // REDIS_TEST_MODES=normal                          skip the (slow) gentle pass
    // Run with: cargo test --release analysis::tests::integration -- --nocapture --test-threads=1

    async fn load_dataset(con: &MultiplexedConnection, n: usize, prefixes: &[&str]) {
        let mut con = con.clone();
        let mut pipe = redis::pipe();
        let mut queued = 0;
        for i in 0..n {
            let p = prefixes[i % prefixes.len()];
            match (i / prefixes.len()) % 4 {
                0 | 1 => pipe.cmd("SET").arg(format!("{p}:{i}:v")).arg("xxxxxxxx").ignore(),
                2 => pipe.cmd("SET").arg(format!("{p}:{i}:t")).arg("yy").arg("EX").arg(3600).ignore(),
                _ => pipe.cmd("HSET").arg(format!("{p}:{i}:h")).arg("f").arg("v").ignore(),
            };
            queued += 1;
            if queued == 10_000 {
                pipe.query_async::<()>(&mut con).await.unwrap();
                pipe = redis::pipe();
                queued = 0;
            }
        }
        if queued > 0 {
            pipe.query_async::<()>(&mut con).await.unwrap();
        }
    }

    struct Latency {
        samples: Vec<u128>,
    }
    impl Latency {
        fn pct(&mut self, p: f64) -> f64 {
            self.samples.sort_unstable();
            if self.samples.is_empty() {
                return 0.0;
            }
            let i = ((self.samples.len() as f64 - 1.0) * p).round() as usize;
            self.samples[i] as f64 / 1000.0
        }
    }

    /// Runs the analysis while a separate connection PINGs in a loop; returns (report, ping stats).
    async fn analyze_with_ping(url_host: &str, masters: Vec<(String, MultiplexedConnection)>, opts: AnalysisOptions) -> (AnalysisReport, Latency) {
        let client = redis::Client::open(format!("redis://{url_host}")).unwrap();
        let mut ping = client.get_multiplexed_async_connection().await.unwrap();
        let ctl = JobCtl::default();
        let stop = AtomicBool::new(false);
        let ping_loop = async {
            let mut lat = Latency { samples: Vec::new() };
            while !stop.load(Ordering::Relaxed) {
                let t = Instant::now();
                let _: String = redis::cmd("PING").query_async(&mut ping).await.unwrap();
                lat.samples.push(t.elapsed().as_micros());
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            lat
        };
        let run = async {
            let r = analyze(1, masters, opts, &ctl, |_| {}).await.unwrap();
            stop.store(true, Ordering::Relaxed);
            r
        };
        let (r, lat) = futures::join!(run, ping_loop);
        (r, lat)
    }

    async fn baseline_ping(url_host: &str) -> Latency {
        let client = redis::Client::open(format!("redis://{url_host}")).unwrap();
        let mut ping = client.get_multiplexed_async_connection().await.unwrap();
        let mut lat = Latency { samples: Vec::new() };
        for _ in 0..500 {
            let t = Instant::now();
            let _: String = redis::cmd("PING").query_async(&mut ping).await.unwrap();
            lat.samples.push(t.elapsed().as_micros());
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        lat
    }

    fn host_of(url: &str) -> String {
        crate::redis_client::clean_host_port(url.split(',').next().unwrap())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn integration_standalone() {
        use crate::redis_client::Auth;
        let Ok(url) = std::env::var("REDIS_TEST_URL") else { return };
        let _serial = crate::test_support::REDIS_TEST_URL_LOCK.lock().await;
        let n: usize = std::env::var("REDIS_TEST_KEYS").ok().and_then(|v| v.parse().ok()).unwrap_or(200_000);
        let st = RedisState::new();
        st.connect("t", "t", &url, Auth::default()).await.unwrap();
        let masters = st.get_master_connections().await.unwrap();
        let con = masters[0].1.clone();
        redis::cmd("FLUSHDB").arg("ASYNC").query_async::<()>(&mut con.clone()).await.unwrap();

        let t = Instant::now();
        load_dataset(&con, n, &["user", "session", "cache", "order"]).await;
        // a few big keys + one stream + a key without delimiter
        let mut c = con.clone();
        let mut pipe = redis::pipe();
        pipe.cmd("SET").arg("big:blob").arg("z".repeat(2_000_000)).ignore();
        for i in 0..5_000 {
            pipe.cmd("HSET").arg("big:hash").arg(format!("field{i}")).arg("value-value-value").ignore();
            pipe.cmd("RPUSH").arg("big:list").arg(format!("item-{i}-xxxxxxxxxxxxxxxx")).ignore();
            pipe.cmd("XADD").arg("events:stream").arg("*").arg("n").arg(i).ignore();
        }
        pipe.cmd("SET").arg("lonely").arg("1").ignore();
        pipe.query_async::<()>(&mut c).await.unwrap();
        let expected = n as u64 + 5;
        eprintln!("loaded {} keys in {:.1}s", expected, t.elapsed().as_secs_f64());

        let host = host_of(&url);
        let mut base = baseline_ping(&host).await;
        eprintln!("baseline PING: p50 {:.2}ms p99 {:.2}ms max {:.2}ms", base.pct(0.5), base.pct(0.99), base.pct(1.0));

        let modes = std::env::var("REDIS_TEST_MODES").unwrap_or_else(|_| "normal,gentle".into());
        for gentle in [false, true] {
            if !modes.contains(if gentle { "gentle" } else { "normal" }) {
                continue;
            }
            let opts = AnalysisOptions { gentle, ..Default::default() };
            let epoch = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
            let t0 = epoch();
            let (r, mut lat) = analyze_with_ping(&host, masters.clone(), opts).await;
            eprintln!("phase {} from {:.1} to {:.1} (epoch s)", if gentle { "gentle" } else { "normal" }, t0, epoch());
            let rate = r.analysed as f64 / (r.elapsed_ms.max(1) as f64 / 1000.0);
            eprintln!(
                "{}: {} keys, {} in {:.2}s = {:.0} keys/s | PING during scan: p50 {:.2}ms p99 {:.2}ms max {:.2}ms ({} pings) | tree nodes {}",
                if gentle { "gentle" } else { "normal" },
                r.analysed,
                r.bytes,
                r.elapsed_ms as f64 / 1000.0,
                rate,
                lat.pct(0.5),
                lat.pct(0.99),
                lat.pct(1.0),
                lat.samples.len(),
                r.tree_nodes
            );
            assert!(r.complete, "{:?}", r.errors);
            assert_eq!(r.total, expected);
            // SCAN may return a key twice during a rehash, never miss one.
            assert!(r.scanned >= expected, "scanned {} < {}", r.scanned, expected);
            assert_eq!(r.top_keys[0].key, "big:blob");
            assert!(r.top_keys[0].bytes >= 2_000_000);
            let top3: Vec<&str> = r.top_keys.iter().take(4).map(|k| k.key.as_str()).collect();
            for k in ["big:hash", "big:list", "events:stream"] {
                assert!(top3.contains(&k), "{k} not in {top3:?}");
            }
            for p in ["user", "session", "cache", "order"] {
                let node = find_child(&r.root, p);
                assert!(node.keys >= n as u64 / 4, "{p}: {}", node.keys);
                let ids = find_child(node, "*");
                assert_eq!(ids.keys, node.keys);
                // 1/4 of the keys carry a TTL
                assert!((node.no_ttl as f64 / node.keys as f64 - 0.75).abs() < 0.01);
            }
            assert_eq!(find_child(&r.root, "(no prefix)").keys, 1);
            assert_eq!(r.root.bytes, r.bytes);
        }

        // Cancellation yields a partial report quickly.
        let ctl = Arc::new(JobCtl::default());
        let c2 = ctl.clone();
        let canceller = async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            c2.cancel();
        };
        let (r, _) = futures::join!(analyze(2, masters.clone(), AnalysisOptions { gentle: true, ..Default::default() }, &ctl, |_| {}), canceller);
        let r = r.unwrap();
        assert!(r.cancelled && !r.complete);
        if n >= 100_000 {
            assert!(r.scanned < expected);
        }

        // Pattern restricts the walk.
        let r = analyze(3, masters.clone(), AnalysisOptions { pattern: "big:*".into(), ..Default::default() }, &JobCtl::default(), |_| {})
            .await
            .unwrap();
        assert_eq!(r.analysed, 3);

        redis::cmd("FLUSHDB").arg("ASYNC").query_async::<()>(&mut con.clone()).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn integration_cluster() {
        use crate::redis_client::Auth;
        let Ok(url) = std::env::var("REDIS_TEST_CLUSTER_URL") else { return };
        let st = RedisState::new();
        st.connect("c", "c", &url, Auth::default()).await.unwrap();
        let masters = st.get_master_connections().await.unwrap();
        assert!(masters.len() >= 3, "expected 3 masters, got {:?}", masters.iter().map(|m| &m.0).collect::<Vec<_>>());
        for (_, c) in &masters {
            redis::cmd("FLUSHALL").arg("ASYNC").query_async::<()>(&mut c.clone()).await.unwrap();
        }
        // Write through the cluster connection so keys spread over every slot.
        let conn = st.get_active_connection().await.unwrap();
        let n: usize = std::env::var("REDIS_TEST_CLUSTER_KEYS").ok().and_then(|v| v.parse().ok()).unwrap_or(30_000) / 3 * 3;
        let tasks = futures::stream::iter((0..n).map(|i| {
            let conn = conn.clone();
            async move {
                let key = format!("{}:{}:v", ["alpha", "beta", "gamma"][i % 3], i);
                conn.query::<()>(redis::cmd("SET").arg(key).arg("x")).await.unwrap();
            }
        }));
        use futures::StreamExt;
        tasks.buffer_unordered(1024).collect::<Vec<_>>().await;
        conn.query::<()>(redis::cmd("SET").arg("huge").arg("h".repeat(500_000))).await.unwrap();

        let sizes = futures::future::join_all(masters.iter().map(|(_, c)| {
            let mut c = c.clone();
            async move { redis::cmd("DBSIZE").query_async::<u64>(&mut c).await.unwrap() }
        }))
        .await;
        assert!(sizes.iter().all(|s| *s > 0), "keys not spread: {sizes:?}");

        let r = analyze(1, masters.clone(), AnalysisOptions::default(), &JobCtl::default(), |_| {}).await.unwrap();
        eprintln!(
            "cluster: {} masters, {} keys in {:.2}s ({:.0} keys/s), per node {:?}",
            r.nodes.len(),
            r.analysed,
            r.elapsed_ms as f64 / 1000.0,
            r.analysed as f64 / (r.elapsed_ms.max(1) as f64 / 1000.0),
            sizes
        );
        assert!(r.complete, "{:?}", r.errors);
        assert_eq!(r.total, n as u64 + 1);
        assert_eq!(r.analysed, n as u64 + 1);
        assert_eq!(r.top_keys[0].key, "huge");
        assert!(r.nodes.contains(&r.top_keys[0].node));
        for p in ["alpha", "beta", "gamma"] {
            assert_eq!(find_child(&r.root, p).keys, n as u64 / 3);
        }
        for (_, c) in &masters {
            redis::cmd("FLUSHALL").arg("ASYNC").query_async::<()>(&mut c.clone()).await.unwrap();
        }
    }
}
