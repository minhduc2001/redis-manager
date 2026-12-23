export interface ConnectionInfo {
  id: string;
  name: string;
  mode: string;
  url: string;
}

export interface ConnectionTab {
  id: string;
  name: string;
  mode: string;
  is_active: boolean;
  url: string;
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
  lastUsedAt?: number;
}
