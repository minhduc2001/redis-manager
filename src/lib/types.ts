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
  | { type: 'Unknown'; data: string };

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
