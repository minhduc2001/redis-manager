export interface ConnectionInfo {
  id: string;
  name: string;
  mode: string;
  url: string;
}

export interface ConnectionTab {
  id: string;
  name: string;
  /** 'standalone' | 'cluster' | 'sentinel' */
  mode: string;
  is_active: boolean;
  url: string;
  /** Selected logical database (0 for a cluster). */
  db?: number;
  /** Backend-enforced safe mode. */
  read_only?: boolean;
  tls?: boolean;
  ssh?: boolean;
}

/** Key counts per database for the DB switcher (`get_keyspace`). */
export interface KeyspaceInfo {
  current: number;
  databases: number;
  counts: { db: number; keys: number }[];
}

export interface ServerInfo {
  version: string;
  mode: string;
  connected_clients: string;
  used_memory_human: string;
  total_keys: string;
  uptime_in_seconds: string;
  nodes: number;
  ops_per_sec: string;
  role: string;
}

export interface KeyEntry {
  name: string;
  key_type: string;
}

export type SearchMode = 'contains' | 'prefix' | 'exact';

export interface ScanResult {
  cursor: string;
  keys: KeyEntry[];
}

export interface HashField {
  field: string;
  value: string;
}

export interface ZSetMember {
  member: string;
  score: number;
}

export type KeyValueData =
  | { type: 'String'; data: string }
  | { type: 'Hash'; data: HashField[] }
  | { type: 'List'; data: string[] }
  | { type: 'Set'; data: string[] }
  | { type: 'ZSet'; data: ZSetMember[] }
  | { type: 'Stream'; data: StreamData }
  | { type: 'Unknown'; data: string };

// ─── Streams ────────────────────────────────────────────────────────────────

export interface StreamEntry {
  id: string;
  /** Field/value pairs in insertion order (a field may repeat). */
  fields: [string, string][];
}

export interface StreamGroup {
  name: string;
  consumers: number;
  pending: number;
  last_delivered_id: string;
  /** Redis 7+ only. */
  entries_read: number | null;
  /** Redis 7+ only; null when unknown. */
  lag: number | null;
}

export interface StreamData {
  length: number;
  first_id: string | null;
  last_id: string | null;
  last_generated_id: string | null;
  groups: StreamGroup[];
  /** Newest first. */
  entries: StreamEntry[];
  /** Pass as `before` to load older entries; null when the oldest is loaded. */
  next_before: string | null;
}

export interface StreamPage {
  entries: StreamEntry[];
  next_before: string | null;
}

// ─── Memory analysis ────────────────────────────────────────────────────────

export interface MemoryAnalysisOptions {
  pattern: string;
  delimiter: string;
  max_depth: number;
  top_n: number;
  gentle: boolean;
  /** Group numeric / UUID / long-hex segments as `*`. */
  group_ids: boolean;
}

export interface MemoryTypeStat {
  key_type: string;
  keys: number;
  bytes: number;
}

export interface MemoryTreeNode {
  name: string;
  prefix: string;
  /** SCAN pattern for the keys of this node, when one exists. */
  pattern: string | null;
  kind: 'prefix' | 'other' | 'keys';
  keys: number;
  bytes: number;
  no_ttl: number;
  /** Biggest memory first. */
  types: MemoryTypeStat[];
  children: MemoryTreeNode[];
}

export interface MemoryBigKey {
  key: string;
  bytes: number;
  key_type: string;
  no_ttl: boolean;
  node: string;
}

export interface MemoryAnalysisReport {
  job: number;
  options: MemoryAnalysisOptions;
  scanned: number;
  total: number;
  analysed: number;
  vanished: number;
  bytes: number;
  elapsed_ms: number;
  nodes: string[];
  root: MemoryTreeNode;
  top_keys: MemoryBigKey[];
  folded_keys: number;
  tree_nodes: number;
  complete: boolean;
  cancelled: boolean;
  errors: string[];
}

export interface MemoryAnalysisProgress {
  job: number;
  scanned: number;
  total: number;
  bytes: number;
  vanished: number;
  elapsed_ms: number;
  nodes_done: number;
  nodes_total: number;
  done: boolean;
  cancelled: boolean;
  error: string | null;
}

export interface KeyDetail {
  key: string;
  key_type: string;
  ttl: number;
  value: KeyValueData;
  size: number;
  /** Only part of the value was loaded (large string / collection). */
  truncated: boolean;
}

/** TLS (`rediss://`). Certificate paths are files on this machine, read by the backend. */
export interface TlsSettings {
  enabled: boolean;
  /** Accept any certificate (insecure). */
  skipVerify?: boolean;
  caFile?: string;
  certFile?: string;
  keyFile?: string;
}

/** SSH local forward. The password / key passphrase lives in the keychain as `<id>__ssh`. */
export interface SshSettings {
  enabled: boolean;
  host: string;
  port?: number;
  username: string;
  authMethod: 'password' | 'key';
  privateKeyPath?: string;
  /** True when an SSH password / passphrase is stored in the keychain. */
  hasSecret?: boolean;
}

/** Sentinel: the connection's host list is the sentinel list. Password in the keychain as `<id>__sentinel`. */
export interface SentinelSettings {
  enabled: boolean;
  masterName: string;
  username?: string;
  hasPassword?: boolean;
}

export type ConnColor = 'none' | 'red' | 'orange' | 'yellow' | 'green' | 'blue' | 'purple';

export interface SavedConnection {
  id: string;
  name: string;
  url: string;
  username?: string;
  /** True when a password is stored in the OS keychain for this connection. */
  hasPassword?: boolean;
  /** Legacy plain-text password (pre-keychain). Migrated away on startup; never written anymore. */
  password?: string;
  color?: ConnColor;
  /** Safe mode: the backend refuses every write on this connection. */
  readOnly?: boolean;
  /** Default logical database (standalone / sentinel). */
  db?: number;
  tls?: TlsSettings;
  ssh?: SshSettings;
  sentinel?: SentinelSettings;
  lastUsedAt?: number;
}

// ─── Export ────────────────────────────────────────────────────────────────

export type ExportFormat = 'csv' | 'xlsx';

export interface ExportResult {
  path: string;
  file_name: string;
  /** Data rows written (header not counted). */
  rows: number;
  /** Excel: data sheets used (1,048,575 rows each). */
  sheets: number;
  /** Excel: cells cut to 32,767 characters (CSV never cuts). */
  truncated_cells: number;
  columns: string[];
}

/** `key-export` event payload. */
export interface ExportProgress {
  key: string;
  rows: number;
  total: number;
}
