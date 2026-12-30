//! Export one key's whole value to CSV or Excel (.xlsx).
//!
//! The value is read in small chunks (never one huge command), laid out as a
//! table that suits its type, and written to a file the user picks in a
//! native save dialog. The webview never names the path: it cannot make the
//! app write anywhere on disk.
//!
//! | type   | columns                                   |
//! |--------|-------------------------------------------|
//! | string | `value`; JSON array of objects → one column per property;
//! |        | JSON array → `index, value`; JSON object → `field, value` |
//! | hash   | `field, value`                            |
//! | list   | `index, value`                            |
//! | set    | `member`                                  |
//! | zset   | `rank, member, score`                     |
//! | stream | `id, time (UTC)`, then one column per field |

use crate::redis_client::{RedisConnection, RedisState};
use redis::Value;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{Emitter, Manager, State};

/// Progress events: `{ key, rows, total }`.
pub const EVENT: &str = "key-export";
/// Elements per read.
const CHUNK: usize = 1000;
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
/// Excel limits: rows per sheet (header included) and characters per cell.
const XLSX_MAX_ROWS: u32 = 1_048_576;
const XLSX_MAX_CELL: usize = 32_767;
/// JSON strings bigger than this are exported as one `value` cell (not parsed).
const MAX_JSON_TABLE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    Csv,
    Xlsx,
}

impl ExportFormat {
    fn ext(self) -> &'static str {
        match self {
            ExportFormat::Csv => "csv",
            ExportFormat::Xlsx => "xlsx",
        }
    }
}

#[derive(Serialize, Debug)]
pub struct ExportResult {
    pub path: String,
    pub file_name: String,
    /// Data rows written (header not counted).
    pub rows: u64,
    /// Excel: data sheets used (a sheet holds 1,048,575 rows). CSV: 1.
    pub sheets: u32,
    /// Excel: cells cut to 32,767 characters. CSV never cuts.
    pub truncated_cells: u64,
    /// Column names, e.g. `["field", "value"]`.
    pub columns: Vec<String>,
}

/// What the save dialog is asked for.
pub struct SaveRequest {
    pub default_name: String,
    pub format: ExportFormat,
}

/// Chooses where an export is written: a native save dialog in the app
/// (installed by `run()`), a fixed path in tests. Absent = nothing is written.
#[derive(Clone)]
pub struct SavePathPicker(pub Arc<dyn Fn(SaveRequest) -> Option<PathBuf> + Send + Sync>);

impl SavePathPicker {
    pub fn new(f: impl Fn(SaveRequest) -> Option<PathBuf> + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }
}

/// One export at a time; it can be cancelled; the last file can be revealed.
#[derive(Default)]
pub struct ExportState {
    running: AtomicBool,
    cancel: AtomicBool,
    last_path: Mutex<Option<PathBuf>>,
}

// ─── Table model ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Text(String),
    Int(i64),
    Num(f64),
    /// Unix time in milliseconds (stream entry ids).
    Time(i64),
    Empty,
}

fn text(b: Vec<u8>) -> Cell {
    Cell::Text(match String::from_utf8(b) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

/// Rows go straight to the file, so memory stays flat for any key size.
trait Sink {
    fn row(&mut self, cells: &[Cell]) -> Result<(), String>;
    fn finish(self: Box<Self>, meta: &Meta) -> Result<Written, String>;
}

struct Written {
    sheets: u32,
    truncated_cells: u64,
}

/// Facts about the key, for the Excel "Info" sheet.
pub struct Meta {
    pub key: String,
    pub key_type: String,
    pub ttl: i64,
    pub rows: u64,
}

// ─── CSV ────────────────────────────────────────────────────────────────────

struct CsvSink {
    out: BufWriter<File>,
}

impl CsvSink {
    fn create(path: &Path, columns: &[String]) -> Result<Self, String> {
        let file = File::create(path).map_err(|e| format!("Cannot create {}: {}", path.display(), e))?;
        let mut out = BufWriter::with_capacity(256 * 1024, file);
        // BOM: Excel otherwise opens UTF-8 (Vietnamese, emoji…) as ANSI.
        out.write_all(b"\xEF\xBB\xBF").map_err(io)?;
        let mut sink = Self { out };
        let header: Vec<Cell> = columns.iter().map(|c| Cell::Text(c.clone())).collect();
        sink.row(&header)?;
        Ok(sink)
    }
}

fn io(e: std::io::Error) -> String {
    format!("Write failed: {}", e)
}

pub fn csv_field(cell: &Cell) -> String {
    let s = match cell {
        Cell::Text(s) => s.clone(),
        Cell::Int(i) => i.to_string(),
        Cell::Num(f) => fmt_num(*f),
        Cell::Time(ms) => iso_time(*ms),
        Cell::Empty => String::new(),
    };
    // RFC 4180: quote fields holding a separator, quote or line break.
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

impl Sink for CsvSink {
    fn row(&mut self, cells: &[Cell]) -> Result<(), String> {
        let line: Vec<String> = cells.iter().map(csv_field).collect();
        self.out.write_all(line.join(",").as_bytes()).map_err(io)?;
        self.out.write_all(b"\r\n").map_err(io)
    }

    fn finish(mut self: Box<Self>, _meta: &Meta) -> Result<Written, String> {
        self.out.flush().map_err(io)?;
        self.out.get_ref().sync_all().map_err(io)?;
        Ok(Written { sheets: 1, truncated_cells: 0 })
    }
}

/// Redis scores may be `inf` / `-inf`; keep them readable.
fn fmt_num(f: f64) -> String {
    if f == f64::INFINITY {
        "inf".into()
    } else if f == f64::NEG_INFINITY {
        "-inf".into()
    } else {
        f.to_string()
    }
}

/// `2026-12-30T08:15:02.123Z`
pub fn iso_time(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        y,
        m,
        d,
        rem / 3_600_000,
        rem / 60_000 % 60,
        rem / 1000 % 60,
        rem % 1000
    )
}

/// Days since 1970-01-01 → (year, month, day). Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

// ─── Excel ──────────────────────────────────────────────────────────────────

struct XlsxSink {
    wb: rust_xlsxwriter::Workbook,
    path: PathBuf,
    columns: Vec<String>,
    sheet: usize,
    sheets: u32,
    /// Next row in the current sheet.
    row: u32,
    truncated: u64,
    header_fmt: rust_xlsxwriter::Format,
    time_fmt: rust_xlsxwriter::Format,
}

fn xe(e: rust_xlsxwriter::XlsxError) -> String {
    format!("Excel export failed: {}", e)
}

impl XlsxSink {
    fn create(path: &Path, columns: &[String]) -> Result<Self, String> {
        use rust_xlsxwriter::{Color, Format, FormatBorder, Workbook};
        let mut wb = Workbook::new();
        // Big exports spill rows to temp files next to the target, not to RAM.
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = wb.set_tempdir(dir);
        }
        let mut sink = Self {
            wb,
            path: path.to_path_buf(),
            columns: columns.to_vec(),
            sheet: 0,
            sheets: 0,
            row: 0,
            truncated: 0,
            header_fmt: Format::new()
                .set_bold()
                .set_background_color(Color::RGB(0xEEF0F3))
                .set_border_bottom(FormatBorder::Thin),
            time_fmt: Format::new().set_num_format("yyyy-mm-dd hh:mm:ss.000"),
        };
        sink.new_sheet()?;
        Ok(sink)
    }

    fn new_sheet(&mut self) -> Result<(), String> {
        let name = if self.sheets == 0 { "Data".to_string() } else { format!("Data {}", self.sheets + 1) };
        let ws = self.wb.add_worksheet_with_constant_memory().map_err(xe)?;
        ws.set_name(&name).map_err(xe)?;
        // Layout must be set before the first row in constant-memory mode.
        ws.set_freeze_panes(1, 0).map_err(xe)?;
        for (i, c) in self.columns.iter().enumerate() {
            let width = match c.as_str() {
                "index" | "rank" => 9.0,
                "score" => 14.0,
                "id" => 22.0,
                "time (UTC)" => 23.0,
                "value" | "member" => 70.0,
                _ => 28.0,
            };
            ws.set_column_width(i as u16, width).map_err(xe)?;
        }
        for (i, c) in self.columns.iter().enumerate() {
            ws.write_string_with_format(0, i as u16, c, &self.header_fmt).map_err(xe)?;
        }
        if !self.columns.is_empty() {
            ws.autofilter(0, 0, 0, (self.columns.len() - 1) as u16).map_err(xe)?;
        }
        self.sheet = self.wb.worksheets().len() - 1;
        self.sheets += 1;
        self.row = 1;
        Ok(())
    }
}

/// Unix ms → Excel serial date (days since 1899-12-30, fraction = time of day).
fn excel_serial(ms: i64) -> f64 {
    ms as f64 / 86_400_000.0 + 25_569.0
}

impl Sink for XlsxSink {
    fn row(&mut self, cells: &[Cell]) -> Result<(), String> {
        if self.row >= XLSX_MAX_ROWS {
            self.new_sheet()?;
        }
        let r = self.row;
        let ws = self.wb.worksheet_from_index(self.sheet).map_err(xe)?;
        for (c, cell) in cells.iter().enumerate() {
            let c = c as u16;
            match cell {
                // Always written as text: no formulas, leading zeros kept.
                Cell::Text(s) if s.is_empty() => {}
                Cell::Text(s) => {
                    if s.chars().count() > XLSX_MAX_CELL {
                        let cut: String = s.chars().take(XLSX_MAX_CELL).collect();
                        ws.write_string(r, c, cut).map_err(xe)?;
                        self.truncated += 1;
                    } else {
                        ws.write_string(r, c, s).map_err(xe)?;
                    }
                }
                Cell::Int(i) => {
                    ws.write_number(r, c, *i as f64).map_err(xe)?;
                }
                Cell::Num(f) if f.is_finite() => {
                    ws.write_number(r, c, *f).map_err(xe)?;
                }
                Cell::Num(f) => {
                    ws.write_string(r, c, fmt_num(*f)).map_err(xe)?;
                }
                Cell::Time(ms) => {
                    ws.write_number_with_format(r, c, excel_serial(*ms), &self.time_fmt).map_err(xe)?;
                }
                Cell::Empty => {}
            }
        }
        self.row += 1;
        Ok(())
    }

    fn finish(mut self: Box<Self>, meta: &Meta) -> Result<Written, String> {
        let bold = rust_xlsxwriter::Format::new().set_bold();
        let ws = self.wb.add_worksheet();
        ws.set_name("Info").map_err(xe)?;
        ws.set_column_width(0, 16.0).map_err(xe)?;
        ws.set_column_width(1, 80.0).map_err(xe)?;
        let ttl = if meta.ttl >= 0 { format!("{} s", meta.ttl) } else { "No expiry".to_string() };
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        let mut info: Vec<(&str, String)> = vec![
            ("Key", meta.key.clone()),
            ("Type", meta.key_type.clone()),
            ("TTL", ttl),
            ("Rows", meta.rows.to_string()),
            ("Exported (UTC)", iso_time(now_ms).replace('T', " ").trim_end_matches('Z').to_string()),
            ("Exported by", format!("Redis Manager {}", env!("CARGO_PKG_VERSION"))),
        ];
        if self.truncated > 0 {
            info.push((
                "Note",
                format!(
                    "{} cell(s) longer than {} characters were cut (Excel limit). Export as CSV to keep full values.",
                    self.truncated, XLSX_MAX_CELL
                ),
            ));
        }
        for (i, (k, v)) in info.iter().enumerate() {
            let r = i as u32;
            ws.write_string_with_format(r, 0, *k, &bold).map_err(xe)?;
            let v: String = v.chars().take(XLSX_MAX_CELL).collect();
            ws.write_string(r, 1, v).map_err(xe)?;
        }
        let path = self.path.clone();
        tokio::task::block_in_place(|| self.wb.save(&path)).map_err(xe)?;
        Ok(Written { sheets: self.sheets, truncated_cells: self.truncated })
    }
}

fn open_sink(format: ExportFormat, path: &Path, columns: &[String]) -> Result<Box<dyn Sink + Send>, String> {
    Ok(match format {
        ExportFormat::Csv => Box::new(CsvSink::create(path, columns)?),
        ExportFormat::Xlsx => Box::new(XlsxSink::create(path, columns)?),
    })
}

// ─── Reading the key ────────────────────────────────────────────────────────

fn e2s(e: redis::RedisError) -> String {
    e.to_string()
}

/// Feeds rows to the sink, reports progress and honours cancellation.
struct Ctx<'a> {
    sink: Box<dyn Sink + Send>,
    rows: u64,
    total: u64,
    key: &'a str,
    cancel: &'a AtomicBool,
    progress: &'a (dyn Fn(&str, u64, u64) + Send + Sync),
    last_emit: Instant,
}

impl Ctx<'_> {
    fn push(&mut self, cells: &[Cell]) -> Result<(), String> {
        self.sink.row(cells)?;
        self.rows += 1;
        Ok(())
    }

    /// Called between chunks.
    fn tick(&mut self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        if self.last_emit.elapsed() >= PROGRESS_EVERY {
            self.last_emit = Instant::now();
            (self.progress)(self.key, self.rows, self.total);
        }
        Ok(())
    }
}

pub const CANCELLED: &str = "Export cancelled";

fn cmd(name: &str, key: &str) -> redis::Cmd {
    let mut c = redis::cmd(name);
    c.arg(key);
    c
}

/// Columns for a key, decided before any row is written.
pub enum Plan {
    /// Rows already in memory (strings, streams: the columns depend on the data).
    Rows { columns: Vec<String>, rows: Vec<Vec<Cell>> },
    /// Rows streamed chunk by chunk.
    Stream { columns: Vec<String> },
}

fn cols(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

/// String value → table. JSON arrays / objects get real columns.
pub fn string_table(raw: Vec<u8>) -> (Vec<String>, Vec<Vec<Cell>>) {
    let plain = |raw: Vec<u8>| (cols(&["value"]), vec![vec![text(raw)]]);
    let trimmed = raw.iter().position(|b| !b.is_ascii_whitespace()).map(|i| raw[i]);
    if raw.len() > MAX_JSON_TABLE_BYTES || !matches!(trimmed, Some(b'[') | Some(b'{')) {
        return plain(raw);
    }
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&raw) else { return plain(raw) };
    match json {
        serde_json::Value::Array(items) if !items.is_empty() && items.iter().all(|v| v.is_object()) => {
            let mut columns: Vec<String> = Vec::new();
            let mut seen: HashSet<String> = HashSet::new();
            for item in &items {
                if let serde_json::Value::Object(o) = item {
                    for k in o.keys() {
                        if seen.insert(k.clone()) {
                            columns.push(k.clone());
                        }
                    }
                }
            }
            let rows = items
                .into_iter()
                .map(|item| {
                    let serde_json::Value::Object(mut o) = item else { unreachable!() };
                    columns.iter().map(|c| o.remove(c).map(json_cell).unwrap_or(Cell::Empty)).collect()
                })
                .collect();
            (columns, rows)
        }
        serde_json::Value::Array(items) => (
            cols(&["index", "value"]),
            items.into_iter().enumerate().map(|(i, v)| vec![Cell::Int(i as i64), json_cell(v)]).collect(),
        ),
        serde_json::Value::Object(o) => {
            (cols(&["field", "value"]), o.into_iter().map(|(k, v)| vec![Cell::Text(k), json_cell(v)]).collect())
        }
        _ => plain(raw),
    }
}

fn json_cell(v: serde_json::Value) -> Cell {
    match v {
        serde_json::Value::Null => Cell::Empty,
        serde_json::Value::String(s) => Cell::Text(s),
        serde_json::Value::Number(n) => {
            // Integers past 2^53 (ids…) would lose digits as numbers: keep the text.
            if let Some(i) = n.as_i64().filter(|i| i.unsigned_abs() < (1u64 << 53)) {
                Cell::Int(i)
            } else if n.is_i64() || n.is_u64() {
                Cell::Text(n.to_string())
            } else {
                n.as_f64().map(Cell::Num).unwrap_or_else(|| Cell::Text(n.to_string()))
            }
        }
        serde_json::Value::Bool(b) => Cell::Text(b.to_string()),
        nested => Cell::Text(nested.to_string()),
    }
}

/// Stream ids are `ms-seq`; the id right after one, for exclusive paging
/// that works on every Redis version (no `(` prefix before 6.2).
pub fn next_stream_id(id: &str) -> Option<String> {
    let (ms, seq) = id.split_once('-')?;
    let (ms, seq): (u64, u64) = (ms.parse().ok()?, seq.parse().ok()?);
    if seq < u64::MAX {
        Some(format!("{}-{}", ms, seq + 1))
    } else if ms < u64::MAX {
        Some(format!("{}-0", ms + 1))
    } else {
        None
    }
}

fn val_text(v: &Value) -> String {
    match v {
        Value::BulkString(b) => String::from_utf8_lossy(b).into_owned(),
        Value::SimpleString(s) => s.clone(),
        Value::VerbatimString { text, .. } => text.clone(),
        Value::Int(i) => i.to_string(),
        Value::Double(d) => d.to_string(),
        _ => String::new(),
    }
}

/// `[[id, [f, v, …]], …]` → (id, fields).
fn parse_xrange(v: Value) -> Vec<(String, Vec<(String, String)>)> {
    let Value::Array(items) = v else { return Vec::new() };
    items
        .into_iter()
        .filter_map(|e| {
            let Value::Array(mut parts) = e else { return None };
            if parts.is_empty() {
                return None;
            }
            let fields_v = if parts.len() > 1 { parts.remove(1) } else { Value::Nil };
            let id = val_text(&parts[0]);
            let mut fields = Vec::new();
            if let Value::Array(fv) = fields_v {
                let mut it = fv.into_iter();
                while let (Some(f), Some(v)) = (it.next(), it.next()) {
                    fields.push((val_text(&f), val_text(&v)));
                }
            }
            Some((id, fields))
        })
        .collect()
}

/// Whole stream, oldest first, as rows `id, time, <fields…>`.
async fn stream_rows(
    conn: &RedisConnection,
    key: &str,
    cancel: &AtomicBool,
) -> Result<(Vec<String>, Vec<Vec<Cell>>), String> {
    let mut fields: Vec<String> = Vec::new();
    let mut field_idx: HashMap<String, usize> = HashMap::new();
    let mut entries: Vec<(String, Vec<(usize, String)>)> = Vec::new();
    let mut start = "-".to_string();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let v: Value =
            conn.query(cmd("XRANGE", key).arg(&start).arg("+").arg("COUNT").arg(CHUNK)).await.map_err(e2s)?;
        let page = parse_xrange(v);
        let n = page.len();
        for (id, fv) in page {
            let mut cells: Vec<(usize, String)> = Vec::with_capacity(fv.len());
            for (f, v) in fv {
                let i = *field_idx.entry(f.clone()).or_insert_with(|| {
                    fields.push(f);
                    fields.len() - 1
                });
                // A field may repeat inside one entry: keep every value.
                match cells.iter_mut().find(|(j, _)| *j == i) {
                    Some((_, prev)) => {
                        prev.push('\n');
                        prev.push_str(&v);
                    }
                    None => cells.push((i, v)),
                }
            }
            entries.push((id, cells));
        }
        if n < CHUNK {
            break;
        }
        match entries.last().and_then(|(id, _)| next_stream_id(id)) {
            Some(next) => start = next,
            None => break,
        }
    }
    let mut columns = cols(&["id", "time (UTC)"]);
    // A field literally named like one of ours stays distinct.
    columns.extend(fields.iter().map(|f| if f == "id" || f == "time (UTC)" { format!("field:{}", f) } else { f.clone() }));
    let rows = entries
        .into_iter()
        .map(|(id, cells)| {
            let ms = id.split_once('-').and_then(|(ms, _)| ms.parse::<i64>().ok());
            let mut row = Vec::with_capacity(2 + fields.len());
            row.push(Cell::Text(id));
            row.push(ms.map(Cell::Time).unwrap_or(Cell::Empty));
            row.resize(2 + fields.len(), Cell::Empty);
            for (i, v) in cells {
                row[2 + i] = Cell::Text(v);
            }
            row
        })
        .collect();
    Ok((columns, rows))
}

/// Type, TTL, size and the table layout of a key.
async fn plan(conn: &RedisConnection, key: &str, cancel: &AtomicBool) -> Result<(String, i64, u64, Plan), String> {
    let mut pipe = redis::pipe();
    pipe.cmd("TYPE").arg(key).cmd("TTL").arg(key);
    let (key_type, ttl): (String, i64) = conn.query_pipe(&pipe).await.map_err(e2s)?;
    let size_cmd = match key_type.as_str() {
        "none" => return Err(format!("Key '{}' does not exist or has expired", key)),
        "string" => "STRLEN",
        "hash" => "HLEN",
        "list" => "LLEN",
        "set" => "SCARD",
        "zset" => "ZCARD",
        "stream" => "XLEN",
        other => return Err(format!("Exporting '{}' keys is not supported", other)),
    };
    let size: u64 = conn.query(&cmd(size_cmd, key)).await.map_err(e2s)?;
    let plan = match key_type.as_str() {
        "string" => {
            let raw: Vec<u8> = conn.query(&cmd("GET", key)).await.map_err(e2s)?;
            let (columns, rows) = string_table(raw);
            Plan::Rows { columns, rows }
        }
        "stream" => {
            let (columns, rows) = stream_rows(conn, key, cancel).await?;
            Plan::Rows { columns, rows }
        }
        "hash" => Plan::Stream { columns: cols(&["field", "value"]) },
        "list" => Plan::Stream { columns: cols(&["index", "value"]) },
        "set" => Plan::Stream { columns: cols(&["member"]) },
        _ => Plan::Stream { columns: cols(&["rank", "member", "score"]) },
    };
    Ok((key_type, ttl, size, plan))
}

/// Streams a hash / list / set / zset into the sink.
async fn stream_collection(conn: &RedisConnection, key: &str, key_type: &str, ctx: &mut Ctx<'_>) -> Result<(), String> {
    match key_type {
        "list" | "zset" => {
            // By index: stable order (head → tail, lowest score first).
            let mut start: i64 = 0;
            loop {
                ctx.tick()?;
                let stop = start + CHUNK as i64 - 1;
                let n = if key_type == "list" {
                    let page: Vec<Vec<u8>> =
                        conn.query(cmd("LRANGE", key).arg(start).arg(stop)).await.map_err(e2s)?;
                    for (i, v) in page.iter().enumerate() {
                        ctx.push(&[Cell::Int(start + i as i64), text(v.clone())])?;
                    }
                    page.len()
                } else {
                    let page: Vec<(Vec<u8>, f64)> = conn
                        .query(cmd("ZRANGE", key).arg(start).arg(stop).arg("WITHSCORES"))
                        .await
                        .map_err(e2s)?;
                    for (i, (m, s)) in page.iter().enumerate() {
                        ctx.push(&[Cell::Int(start + i as i64), text(m.clone()), Cell::Num(*s)])?;
                    }
                    page.len()
                };
                if n < CHUNK {
                    break;
                }
                start += CHUNK as i64;
            }
        }
        _ => {
            // HSCAN / SSCAN may return an element twice (rehashing): de-duplicate.
            let hash = key_type == "hash";
            let mut seen: HashSet<Vec<u8>> = HashSet::new();
            let mut cursor: u64 = 0;
            loop {
                ctx.tick()?;
                let (next, items): (u64, Vec<Vec<u8>>) = conn
                    .query(cmd(if hash { "HSCAN" } else { "SSCAN" }, key).arg(cursor).arg("COUNT").arg(CHUNK))
                    .await
                    .map_err(e2s)?;
                if hash {
                    let mut it = items.into_iter();
                    while let (Some(f), Some(v)) = (it.next(), it.next()) {
                        if seen.insert(f.clone()) {
                            ctx.push(&[text(f), text(v)])?;
                        }
                    }
                } else {
                    for m in items {
                        if seen.insert(m.clone()) {
                            ctx.push(&[text(m)])?;
                        }
                    }
                }
                cursor = next;
                if cursor == 0 {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// Reads `key` and writes it to `path`. Writes to a `.part` file first, so a
/// failed or cancelled export never leaves a half-written file behind.
pub async fn export_to_path(
    conn: &RedisConnection,
    key: &str,
    format: ExportFormat,
    path: &Path,
    cancel: &AtomicBool,
    progress: &(dyn Fn(&str, u64, u64) + Send + Sync),
) -> Result<ExportResult, String> {
    let (key_type, ttl, size, plan) = plan(conn, key, cancel).await?;
    let columns = match &plan {
        Plan::Rows { columns, .. } | Plan::Stream { columns } => columns.clone(),
    };
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);

    let result = async {
        let sink = open_sink(format, &part, &columns)?;
        let total = match &plan {
            Plan::Rows { rows, .. } => rows.len() as u64,
            Plan::Stream { .. } => size,
        };
        let mut ctx = Ctx { sink, rows: 0, total, key, cancel, progress, last_emit: Instant::now() };
        match plan {
            Plan::Rows { rows, .. } => {
                for (i, row) in rows.into_iter().enumerate() {
                    if i % CHUNK == 0 {
                        ctx.tick()?;
                    }
                    ctx.push(&row)?;
                }
            }
            Plan::Stream { .. } => stream_collection(conn, key, &key_type, &mut ctx).await?,
        }
        progress(key, ctx.rows, ctx.rows.max(total));
        let rows = ctx.rows;
        let meta = Meta { key: key.to_string(), key_type: key_type.clone(), ttl, rows };
        let written = ctx.sink.finish(&meta)?;
        Ok::<_, String>((rows, written))
    }
    .await;

    match result {
        Ok((rows, written)) => {
            std::fs::rename(&part, path).map_err(|e| {
                let _ = std::fs::remove_file(&part);
                format!("Cannot write {}: {}", path.display(), e)
            })?;
            Ok(ExportResult {
                path: path.display().to_string(),
                file_name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                rows,
                sheets: written.sheets,
                truncated_cells: written.truncated_cells,
                columns,
            })
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

/// Key name → a safe file name (`user:42` → `user_42.csv`).
pub fn default_file_name(key: &str, format: ExportFormat) -> String {
    let mut base: String = key
        .chars()
        .map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c })
        .take(100)
        .collect();
    base = base.trim_matches(|c: char| c == '.' || c.is_whitespace()).to_string();
    if base.is_empty() {
        base = "key".into();
    }
    format!("{}.{}", base, format.ext())
}

// ─── Commands ───────────────────────────────────────────────────────────────

/// Clears the running flag however the export ends.
struct RunGuard<'a>(&'a AtomicBool);
impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Exports one key. Asks for the file in a native save dialog; `None` when
/// the user closes it. Progress: `key-export` events.
#[tauri::command]
pub async fn export_key<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, RedisState>,
    exports: State<'_, ExportState>,
    key: String,
    format: ExportFormat,
) -> Result<Option<ExportResult>, String> {
    let conn = state.get_active_connection().await?;
    if exports.running.swap(true, Ordering::SeqCst) {
        return Err("Another export is still running".into());
    }
    let _guard = RunGuard(&exports.running);
    exports.cancel.store(false, Ordering::SeqCst);

    let Some(picker) = app.try_state::<SavePathPicker>().map(|p| p.inner().clone()) else {
        return Err("Saving files is not available".into());
    };
    let default_name = default_file_name(&key, format);
    let chosen = tauri::async_runtime::spawn_blocking(move || (picker.0)(SaveRequest { default_name, format }))
        .await
        .map_err(|e| e.to_string())?;
    let Some(mut path) = chosen else { return Ok(None) };
    if path.extension().map(|e| !e.eq_ignore_ascii_case(format.ext())).unwrap_or(true) {
        let mut p = path.into_os_string();
        p.push(".");
        p.push(format.ext());
        path = PathBuf::from(p);
    }

    let emitter = app.clone();
    let progress = move |key: &str, rows: u64, total: u64| {
        let _ = emitter.emit(EVENT, serde_json::json!({ "key": key, "rows": rows, "total": total }));
    };
    let res = export_to_path(&conn, &key, format, &path, &exports.cancel, &progress).await?;
    *exports.last_path.lock().unwrap_or_else(|p| p.into_inner()) = Some(path);
    Ok(Some(res))
}

#[tauri::command]
pub fn cancel_export(exports: State<'_, ExportState>) {
    if exports.running.load(Ordering::SeqCst) {
        exports.cancel.store(true, Ordering::SeqCst);
    }
}

/// Shows the last exported file in the system file manager. Takes no path:
/// the webview can only reveal what the user just saved.
#[tauri::command]
pub fn reveal_last_export<R: tauri::Runtime>(app: tauri::AppHandle<R>, exports: State<'_, ExportState>) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let path = exports.last_path.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let Some(path) = path else { return Err("Nothing exported yet".into()) };
    app.opener().reveal_item_in_dir(path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_quoting() {
        assert_eq!(csv_field(&Cell::Text("plain".into())), "plain");
        assert_eq!(csv_field(&Cell::Text("a,b".into())), "\"a,b\"");
        assert_eq!(csv_field(&Cell::Text("say \"hi\"".into())), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_field(&Cell::Text("l1\nl2".into())), "\"l1\nl2\"");
        assert_eq!(csv_field(&Cell::Num(f64::NEG_INFINITY)), "-inf");
        assert_eq!(csv_field(&Cell::Num(1.5)), "1.5");
        assert_eq!(csv_field(&Cell::Empty), "");
    }

    #[test]
    fn iso_times() {
        assert_eq!(iso_time(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_time(1_767_087_302_123), "2025-12-30T09:35:02.123Z");
        assert_eq!(iso_time(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert!((excel_serial(0) - 25_569.0).abs() < 1e-9);
    }

    #[test]
    fn stream_id_paging() {
        assert_eq!(next_stream_id("5-0").as_deref(), Some("5-1"));
        assert_eq!(next_stream_id(&format!("5-{}", u64::MAX)).as_deref(), Some("6-0"));
        assert_eq!(next_stream_id("bad"), None);
    }

    #[test]
    fn file_names() {
        assert_eq!(default_file_name("user:42", ExportFormat::Csv), "user_42.csv");
        assert_eq!(default_file_name("a/b\\c?.", ExportFormat::Xlsx), "a_b_c_.xlsx");
        assert_eq!(default_file_name("  ", ExportFormat::Csv), "key.csv");
    }

    #[test]
    fn string_layouts() {
        let (c, r) = string_table(b"hello".to_vec());
        assert_eq!(c, ["value"]);
        assert_eq!(r, vec![vec![Cell::Text("hello".into())]]);

        let (c, r) = string_table(br#"[{"id":1,"name":"An"},{"name":"Binh","vip":true}]"#.to_vec());
        assert_eq!(c, ["id", "name", "vip"]);
        assert_eq!(r[0], vec![Cell::Int(1), Cell::Text("An".into()), Cell::Empty]);
        assert_eq!(r[1], vec![Cell::Empty, Cell::Text("Binh".into()), Cell::Text("true".into())]);

        let (c, r) = string_table(br#"{"a":{"x":1},"b":12345678901234567890}"#.to_vec());
        assert_eq!(c, ["field", "value"]);
        assert_eq!(r[0], vec![Cell::Text("a".into()), Cell::Text(r#"{"x":1}"#.into())]);
        assert_eq!(r[1][1], Cell::Text("12345678901234567890".into()));

        let (c, r) = string_table(b"[1, \"x\"]".to_vec());
        assert_eq!(c, ["index", "value"]);
        assert_eq!(r.len(), 2);

        // Not JSON after all: one cell, untouched.
        let (c, _) = string_table(b"[not json".to_vec());
        assert_eq!(c, ["value"]);
    }

    fn sample_rows() -> (Vec<String>, Vec<Vec<Cell>>) {
        let long = "x".repeat(XLSX_MAX_CELL + 10);
        (
            cols(&["rank", "member", "score", "time (UTC)"]),
            vec![
                vec![Cell::Int(0), Cell::Text("=1+1".into()), Cell::Num(1.5), Cell::Time(0)],
                vec![Cell::Int(1), Cell::Text(long), Cell::Num(f64::INFINITY), Cell::Empty],
                vec![Cell::Int(2), Cell::Text("Tiếng Việt, \"quoted\"".into()), Cell::Num(-2.0), Cell::Time(1)],
            ],
        )
    }

    #[test]
    fn writes_csv() {
        let dir = std::env::temp_dir().join(format!("rm-export-csv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.csv");
        let (columns, rows) = sample_rows();
        let mut sink = open_sink(ExportFormat::Csv, &path, &columns).unwrap();
        for r in &rows {
            sink.row(r).unwrap();
        }
        let meta = Meta { key: "k".into(), key_type: "zset".into(), ttl: -1, rows: 3 };
        let w = sink.finish(&meta).unwrap();
        assert_eq!(w.truncated_cells, 0);
        let body = std::fs::read(&path).unwrap();
        assert!(body.starts_with(b"\xEF\xBB\xBF"));
        let s = String::from_utf8(body[3..].to_vec()).unwrap();
        let lines: Vec<&str> = s.split("\r\n").collect();
        assert_eq!(lines[0], "rank,member,score,time (UTC)");
        assert_eq!(lines[1], "0,=1+1,1.5,1970-01-01T00:00:00.000Z");
        assert!(lines[2].ends_with(",inf,"));
        assert_eq!(lines[3], "2,\"Tiếng Việt, \"\"quoted\"\"\",-2,1970-01-01T00:00:00.001Z");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_xlsx() {
        let dir = std::env::temp_dir().join(format!("rm-export-xlsx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.xlsx");
        let (columns, rows) = sample_rows();
        let mut sink = open_sink(ExportFormat::Xlsx, &path, &columns).unwrap();
        for r in &rows {
            sink.row(r).unwrap();
        }
        let meta = Meta { key: "k".into(), key_type: "zset".into(), ttl: 60, rows: 3 };
        // block_in_place needs a multi-thread runtime, as in the app.
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().unwrap();
        let w = rt.block_on(async move { tokio::spawn(async move { sink.finish(&meta) }).await.unwrap() }).unwrap();
        assert_eq!(w.sheets, 1);
        assert_eq!(w.truncated_cells, 1);
        let body = std::fs::read(&path).unwrap();
        assert!(body.starts_with(b"PK"), "xlsx is a zip file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn xlsx_rolls_over_to_new_sheet() {
        let dir = std::env::temp_dir().join(format!("rm-export-roll-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.xlsx");
        let mut sink = XlsxSink::create(&path, &cols(&["index"])).unwrap();
        sink.row = XLSX_MAX_ROWS; // pretend the first sheet is full
        sink.row(&[Cell::Int(1)]).unwrap();
        assert_eq!(sink.sheets, 2);
        assert_eq!(sink.row, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
