import { get, writable, derived } from 'svelte/store';
import { invoke, isTauri } from '@tauri-apps/api/core';
import type {
  ConnectionInfo,
  ConnectionTab,
  ServerInfo,
  KeyEntry,
  ScanResult,
  KeyDetail,
  SavedConnection,
  SearchMode,
  KeyspaceInfo,
  StreamPage,
} from '$lib/types';
import { notifyError, notifySuccess, errorText } from './toast';

const LS_CONNECTIONS = 'redis-manager-connections';
const LS_ACTIVE_IDS = 'redis-manager-active-ids';
const LS_LAST_ACTIVE = 'redis-manager-last-active';
const LS_LEGACY_ACTIVE_NAMES = 'redis-manager-active-names';
/** Set once the keychain secrets of older versions are bound to their servers. */
const LS_SECRETS_BOUND = 'redis-manager-secrets-bound';

const WEB_MODE_MSG =
  "Ứng dụng đang chạy trên trình duyệt (không có Rust backend). Hãy khởi động bằng 'npm run dev:app'.";

export function isTauriEnvironment(): boolean {
  if (typeof window === 'undefined') return false;
  return isTauri() || '__TAURI_INTERNALS__' in window || '__TAURI__' in window;
}

export async function tauriInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!isTauriEnvironment()) throw new Error(WEB_MODE_MSG);
  return await invoke<T>(cmd, args);
}

// ─── State ──────────────────────────────────────────────────────────────────

export const connectionTabs = writable<ConnectionTab[]>([]);
export const activeConnectionId = writable<string | null>(null);
export const isConnected = derived(connectionTabs, (t) => t.length > 0);
export const serverInfo = writable<ServerInfo | null>(null);
/** Saved connection ids currently being connected (for row spinners). */
export const connectingIds = writable<Set<string>>(new Set());

export const keys = writable<KeyEntry[]>([]);
export const browseKeys = writable<KeyEntry[]>([]);
export const browseCursor = writable<string>('0');
export const browseHasMore = writable<boolean>(true);
export const scanCursor = writable<string>('0');
export const hasMore = writable(true);
export const isLoading = writable(false);
export const isSearching = writable(false);
export const searchPattern = writable('*');
export const searchMode = writable<SearchMode>('contains');
export const selectedTypeFilter = writable<string>('all');
export const selectedKey = writable<string | null>(null);
export const selectedKeys = writable<Set<string>>(new Set());
export const keyDetail = writable<KeyDetail | null>(null);
export const isLoadingDetail = writable(false);

/** Legacy error channel — the Toaster turns anything written here into a toast. */
export const error = writable<string | null>(null);

let activeSearchSeq = 0;
let detailSeq = 0;
let currentDetailLimit = 500;

// ─── Saved connections ──────────────────────────────────────────────────────

function loadSavedConnections(): SavedConnection[] {
  try {
    const data = localStorage.getItem(LS_CONNECTIONS);
    const list: SavedConnection[] = data ? JSON.parse(data) : [];
    return list.filter((c) => c && c.id && c.url);
  } catch {
    return [];
  }
}

export const savedConnections = writable<SavedConnection[]>(
  typeof localStorage !== 'undefined' ? loadSavedConnections() : []
);

function persistSaved(list: SavedConnection[]) {
  try {
    localStorage.setItem(LS_CONNECTIONS, JSON.stringify(list));
  } catch {}
}

export function generateId() {
  return Date.now().toString(36) + Math.random().toString(36).slice(2, 8);
}

/**
 * What the data on screen belongs to: connection id + selected DB + url. Caches
 * keyed by this (queue list, memory report) are dropped on a DB switch or a
 * re-connect to another server, not only on a connection switch.
 */
export const activeScope = derived([activeConnectionId, connectionTabs], ([$id, $tabs]) => {
  if (!$id) return null;
  const t = $tabs.find((x) => x.id === $id);
  return `${$id}#${t?.db ?? 0}#${t?.url ?? ''}`;
});

/** True when the active connection is in read-only (safe) mode. UI hides writes; the backend enforces it. */
export const activeReadOnly = derived(
  [savedConnections, activeConnectionId, connectionTabs],
  ([$saved, $id, $tabs]) =>
    !!$id && (!!$saved.find((c) => c.id === $id)?.readOnly || !!$tabs.find((t) => t.id === $id)?.read_only)
);

/** Keychain ids of the extra secrets of a connection (SSH password / passphrase, sentinel password). */
export const sshSecretId = (id: string) => `${id}__ssh`;
export const sentinelSecretId = (id: string) => `${id}__sentinel`;

/** Secrets typed in the form: undefined = keep the stored one, '' = remove it, otherwise replace it. */
export interface ExtraSecrets {
  ssh?: string;
  sentinel?: string;
}

/** Backend `ConnectOptions` for a saved connection (no secrets). */
export function connectOptions(conn: SavedConnection) {
  const tls = conn.tls?.enabled
    ? {
        skipVerify: !!conn.tls.skipVerify,
        caFile: conn.tls.caFile || null,
        certFile: conn.tls.certFile || null,
        keyFile: conn.tls.keyFile || null,
      }
    : null;
  const ssh = conn.ssh?.enabled
    ? {
        host: conn.ssh.host,
        port: conn.ssh.port || 22,
        username: conn.ssh.username,
        privateKeyPath: conn.ssh.authMethod === 'key' ? conn.ssh.privateKeyPath || null : null,
      }
    : null;
  const sentinel = conn.sentinel?.enabled
    ? { masterName: conn.sentinel.masterName, username: conn.sentinel.username || null }
    : null;
  return { db: conn.db ?? 0, readOnly: !!conn.readOnly, tls, ssh, sentinel };
}

/**
 * The server a saved secret belongs to (same fields as `connect_redis`): the
 * backend only uses a stored secret for this exact target.
 */
export function secretTarget(conn: SavedConnection) {
  return { url: conn.url, username: conn.username || null, options: connectOptions(conn) };
}

export function getSaved(id: string): SavedConnection | undefined {
  return get(savedConnections).find((c) => c.id === id);
}

/**
 * Insert or update by id, with the password going to the OS keychain.
 * `secret`: undefined = keep the stored one, '' = remove it, otherwise replace it.
 */
export async function saveConnectionWithSecret(conn: SavedConnection, secret?: string, extra: ExtraSecrets = {}) {
  // `undefined` (not delete) so the merge in saveConnection overwrites any legacy value.
  const next: SavedConnection = { ...conn, password: undefined };
  const target = secretTarget(next);
  // A not-yet-migrated plain-text password must move to the keychain, not vanish.
  const legacy = getSaved(conn.id)?.password;
  if (secret === undefined && legacy) secret = legacy;
  // Kept (not re-typed) secrets follow the edited server only if the user
  // confirms it in a native dialog (no-op when the server did not change).
  // Done first: a refusal leaves the saved connection untouched.
  const kept: { id: string; target: ReturnType<typeof secretTarget> }[] = [];
  if (secret === undefined && next.hasPassword) kept.push({ id: conn.id, target });
  if (extra.ssh === undefined && next.ssh?.enabled && next.ssh.hasSecret) kept.push({ id: sshSecretId(conn.id), target });
  if (extra.sentinel === undefined && next.sentinel?.enabled && next.sentinel.hasPassword)
    kept.push({ id: sentinelSecretId(conn.id), target });
  if (kept.length) await tauriInvoke<boolean>('secret_rebind', { items: kept });

  if (secret !== undefined) {
    await tauriInvoke('secret_store', { id: conn.id, secret, target });
    next.hasPassword = secret !== '';
  }
  if (extra.ssh !== undefined && next.ssh) {
    await tauriInvoke('secret_store', { id: sshSecretId(conn.id), secret: extra.ssh, target });
    next.ssh = { ...next.ssh, hasSecret: extra.ssh !== '' };
  }
  if (extra.sentinel !== undefined && next.sentinel) {
    await tauriInvoke('secret_store', { id: sentinelSecretId(conn.id), secret: extra.sentinel, target });
    next.sentinel = { ...next.sentinel, hasPassword: extra.sentinel !== '' };
  }
  saveConnection(next);
}

/**
 * Turn safe mode on/off for a saved connection; applied live (no reconnect)
 * when the connection is open. The backend is the real guard.
 */
export async function setConnectionReadOnly(id: string, readOnly: boolean) {
  if (get(connectionTabs).some((t) => t.id === id)) {
    await tauriInvoke('set_read_only', { id, readOnly });
  }
  const conn = getSaved(id);
  if (conn) saveConnection({ ...conn, readOnly });
  await refreshConnectionTabs();
}

/** Insert or update non-secret fields by id. */
export function saveConnection(conn: SavedConnection) {
  savedConnections.update((list) => {
    const idx = list.findIndex((c) => c.id === conn.id);
    const next = idx >= 0 ? list.map((c, i) => (i === idx ? { ...c, ...conn } : c)) : [...list, conn];
    persistSaved(next);
    return next;
  });
  // Keep the backend's display name in sync for an open connection.
  if (get(connectionTabs).some((t) => t.id === conn.id)) {
    tauriInvoke('rename_connection', { id: conn.id, name: conn.name })
      .then(refreshConnectionTabs)
      .catch(() => {});
  }
}

export async function removeConnection(id: string) {
  if (get(connectionTabs).some((t) => t.id === id)) {
    await disconnectRedis(id);
  }
  await tauriInvoke('secret_delete', { id }).catch((e) => notifyError(e));
  for (const extra of [sshSecretId(id), sentinelSecretId(id)]) {
    await tauriInvoke('secret_delete', { id: extra }).catch(() => {});
  }
  savedConnections.update((list) => {
    const next = list.filter((c) => c.id !== id);
    persistSaved(next);
    return next;
  });
}

export async function duplicateConnection(id: string): Promise<SavedConnection | null> {
  const src = getSaved(id);
  if (!src) return null;
  const copy: SavedConnection = { ...src, id: generateId(), name: `${src.name} (copy)`, lastUsedAt: undefined };
  if (src.hasPassword) {
    try {
      copy.hasPassword = await tauriInvoke<boolean>('secret_copy', { from: src.id, to: copy.id });
    } catch (e) {
      notifyError(e);
      copy.hasPassword = false;
    }
  }
  // SSH / sentinel secrets are copied backend-side too (never through the UI).
  if (src.ssh?.hasSecret) {
    const ok = await tauriInvoke<boolean>('secret_copy', { from: sshSecretId(src.id), to: sshSecretId(copy.id) }).catch(() => false);
    copy.ssh = { ...src.ssh, hasSecret: ok };
  }
  if (src.sentinel?.hasPassword) {
    const ok = await tauriInvoke<boolean>('secret_copy', { from: sentinelSecretId(src.id), to: sentinelSecretId(copy.id) }).catch(() => false);
    copy.sentinel = { ...src.sentinel, hasPassword: ok };
  }
  saveConnection(copy);
  return copy;
}

/**
 * One-time migration: move plain-text passwords from localStorage into the OS
 * keychain. Entries that fail keep their password so nothing is lost.
 */
export async function migratePasswordsToKeychain() {
  if (!isTauriEnvironment()) return;
  const legacy = get(savedConnections).filter((c) => c.password !== undefined);
  if (legacy.length === 0) return;
  let failed = 0;
  for (const c of legacy) {
    try {
      if (c.password) await tauriInvoke('secret_store', { id: c.id, secret: c.password, target: secretTarget(c) });
      const next: SavedConnection = { ...c, hasPassword: !!c.password };
      delete next.password;
      savedConnections.update((list) => list.map((x) => (x.id === c.id ? next : x)));
    } catch {
      failed++;
    }
  }
  persistSaved(get(savedConnections));
  if (failed) notifyError(`${failed} password(s) could not be moved to the system keychain and are still stored locally.`);
}

/**
 * One-time upgrade: keychain secrets saved by versions without server binding
 * are bound to the connection they were saved with (the backend never re-binds
 * a secret that is already bound). Until then the backend refuses to use them.
 */
export async function bindLegacySecrets() {
  if (!isTauriEnvironment() || localStorage.getItem(LS_SECRETS_BOUND)) return;
  let ok = true;
  for (const c of get(savedConnections)) {
    const target = secretTarget(c);
    const ids = [
      c.hasPassword ? c.id : null,
      c.ssh?.enabled && c.ssh.hasSecret ? sshSecretId(c.id) : null,
      c.sentinel?.enabled && c.sentinel.hasPassword ? sentinelSecretId(c.id) : null,
    ].filter(Boolean) as string[];
    for (const id of ids) {
      await tauriInvoke('secret_bind_legacy', { id, target }).catch(() => (ok = false));
    }
  }
  if (ok) localStorage.setItem(LS_SECRETS_BOUND, '1');
}

export function moveConnection(id: string, toIndex: number) {
  savedConnections.update((list) => {
    const from = list.findIndex((c) => c.id === id);
    if (from < 0) return list;
    const next = [...list];
    const [item] = next.splice(from, 1);
    next.splice(Math.max(0, Math.min(toIndex, next.length)), 0, item);
    persistSaved(next);
    return next;
  });
}

function persistActiveIds() {
  try {
    localStorage.setItem(LS_ACTIVE_IDS, JSON.stringify(get(connectionTabs).map((t) => t.id)));
    const active = get(activeConnectionId);
    if (active) localStorage.setItem(LS_LAST_ACTIVE, active);
  } catch {}
}

function setConnecting(id: string, on: boolean) {
  connectingIds.update((s) => {
    const n = new Set(s);
    if (on) n.add(id);
    else n.delete(id);
    return n;
  });
}

// ─── Connection lifecycle ───────────────────────────────────────────────────

function resetKeyState() {
  activeSearchSeq++;
  detailSeq++;
  keys.set([]);
  browseKeys.set([]);
  browseCursor.set('0');
  browseHasMore.set(true);
  scanCursor.set('0');
  hasMore.set(true);
  searchPattern.set('*');
  selectedTypeFilter.set('all');
  selectedKey.set(null);
  selectedKeys.set(new Set());
  keyDetail.set(null);
  isSearching.set(false);
}

async function openBackend(conn: SavedConnection) {
  return tauriInvoke<ConnectionInfo>('connect_redis', {
    id: conn.id,
    name: conn.name,
    url: conn.url,
    username: conn.username || null,
    // Legacy entries may still carry a local password until migrated.
    password: conn.password || null,
    useSavedPassword: !!conn.hasPassword,
    options: connectOptions(conn),
  });
}

/** Connects a saved connection (or switches to it when already open). Throws on failure. */
export async function connectSaved(conn: SavedConnection): Promise<void> {
  if (!isTauriEnvironment()) throw new Error(WEB_MODE_MSG);
  if (get(connectionTabs).some((t) => t.id === conn.id)) {
    await switchConnection(conn.id);
    return;
  }
  setConnecting(conn.id, true);
  try {
    await openBackend(conn);
    saveConnection({ ...conn, lastUsedAt: Date.now() });
    await activate(conn.id);
  } finally {
    setConnecting(conn.id, false);
  }
}

/** Re-open an existing connection with new settings (after editing host/auth). */
export async function reconnectSaved(conn: SavedConnection): Promise<void> {
  setConnecting(conn.id, true);
  try {
    await openBackend(conn);
    await activate(conn.id);
  } finally {
    setConnecting(conn.id, false);
  }
}

async function activate(id: string) {
  resetKeyState();
  serverInfo.set(null);
  keyspaceInfo.set(null);
  const previous = get(activeConnectionId);
  activeConnectionId.set(id);
  try {
    await tauriInvoke('set_active_connection', { id });
  } catch (e) {
    // The backend stayed on the previous connection: do not show `id` while commands go elsewhere.
    activeConnectionId.set(previous);
    await refreshConnectionTabs();
    throw e;
  }
  await Promise.all([refreshConnectionTabs(), refreshServerInfo(), loadKeys('*', true)]);
  persistActiveIds();
}

// ─── Database switcher ──────────────────────────────────────────────────────

/** Key counts per DB of the active connection (null until loaded). */
export const keyspaceInfo = writable<KeyspaceInfo | null>(null);

export async function refreshKeyspace() {
  const id = get(activeConnectionId);
  if (!id) return;
  try {
    const info = await tauriInvoke<KeyspaceInfo>('get_keyspace');
    if (get(activeConnectionId) === id) keyspaceInfo.set(info);
  } catch (e) {
    console.warn('Failed to read keyspace:', e);
  }
}

/** Switch the active (standalone / sentinel) connection to another DB and reload its keys. */
export async function selectDb(db: number) {
  const id = get(activeConnectionId);
  if (!id) return;
  try {
    isLoading.set(true);
    await tauriInvoke('select_db', { id, db });
    resetKeyState();
    await Promise.all([refreshConnectionTabs(), refreshServerInfo(), refreshKeyspace(), loadKeys('*', true)]);
  } catch (e) {
    notifyError(e);
  } finally {
    isLoading.set(false);
  }
}

export async function autoReconnectLast(): Promise<void> {
  if (!isTauriEnvironment()) return;
  await migratePasswordsToKeychain();
  await bindLegacySecrets();
  const saved = get(savedConnections);
  let ids: string[] = [];
  try {
    ids = JSON.parse(localStorage.getItem(LS_ACTIVE_IDS) || '[]');
    if (ids.length === 0) {
      // Migrate from the old name-based list.
      const names: string[] = JSON.parse(localStorage.getItem(LS_LEGACY_ACTIVE_NAMES) || '[]');
      ids = names.map((n) => saved.find((c) => c.name === n)?.id).filter(Boolean) as string[];
      localStorage.removeItem(LS_LEGACY_ACTIVE_NAMES);
    }
  } catch {}
  const conns = ids.map((id) => saved.find((c) => c.id === id)).filter(Boolean) as SavedConnection[];
  if (conns.length === 0) return;

  // Open every connection in parallel. Show the last-used one as soon as it is
  // ready instead of waiting for slow / unreachable servers to time out.
  conns.forEach((c) => setConnecting(c.id, true));
  const pending = conns.map((c) => openBackend(c).finally(() => setConnecting(c.id, false)));
  let activated = false;
  const tryActivate = async (id: string) => {
    if (activated) return;
    activated = true;
    try {
      await activate(id);
    } catch (e) {
      notifyError(e);
    }
  };

  const lastIdx = conns.findIndex((c) => c.id === localStorage.getItem(LS_LAST_ACTIVE));
  if (lastIdx >= 0) {
    try {
      await pending[lastIdx];
      await tryActivate(conns[lastIdx].id);
    } catch {}
  }

  const results = await Promise.allSettled(pending);
  const ok = conns.filter((_, i) => results[i].status === 'fulfilled');
  const failed = conns.filter((_, i) => results[i].status === 'rejected');
  if (failed.length) notifyError(`Could not reconnect: ${failed.map((c) => c.name).join(', ')}`);
  if (ok.length && !activated) await tryActivate(ok[0].id);
  await refreshConnectionTabs();
  persistActiveIds();
}

export async function disconnectRedis(id?: string) {
  const currentId = id ?? get(activeConnectionId);
  if (!currentId) return;
  const wasActive = get(activeConnectionId) === currentId;
  try {
    await tauriInvoke('disconnect_redis', { id: currentId });
    await refreshConnectionTabs();
    const tabs = get(connectionTabs);
    if (tabs.length === 0) {
      resetKeyState();
      activeConnectionId.set(null);
      serverInfo.set(null);
    } else if (wasActive) {
      await switchConnection(tabs[0].id);
    }
    persistActiveIds();
  } catch (e) {
    notifyError(e);
  }
}

export async function switchConnection(id: string) {
  if (id === get(activeConnectionId)) return;
  try {
    isLoading.set(true);
    await activate(id);
  } catch (e) {
    notifyError(e);
  } finally {
    isLoading.set(false);
  }
}

export async function refreshConnectionTabs() {
  if (!isTauriEnvironment()) return;
  try {
    connectionTabs.set(await tauriInvoke<ConnectionTab[]>('get_connections'));
  } catch (e) {
    console.warn('Failed to refresh connections:', e);
  }
}

export async function refreshServerInfo() {
  const id = get(activeConnectionId);
  if (!id) return;
  try {
    const info = await tauriInvoke<ServerInfo>('get_server_info');
    if (get(activeConnectionId) === id) serverInfo.set(info);
  } catch (e) {
    console.warn('Failed to get server info:', e);
  }
}

/**
 * Opens a throw-away connection with every option of `conn` and returns PING
 * latency in ms; throws with a readable message on failure. Secrets typed in
 * the form are sent once; missing ones come from the keychain entries of `savedId`.
 */
export async function testConnection(
  conn: SavedConnection,
  typed: { password?: string; ssh?: string; sentinel?: string },
  savedId?: string,
  useSavedPassword = true
): Promise<number> {
  return await tauriInvoke<number>('test_connection', {
    url: conn.url,
    username: conn.username || null,
    password: typed.password || null,
    savedId: savedId ?? null,
    useSavedPassword: !typed.password && useSavedPassword,
    options: connectOptions(conn),
    sshSecret: typed.ssh || null,
    sentinelSecret: typed.sentinel || null,
  });
}

/** Forget the stored SSH host key (after a legitimate server key change). */
export async function forgetSshHostKey(host: string, port: number): Promise<boolean> {
  return await tauriInvoke<boolean>('ssh_forget_host_key', { host, port });
}

// ─── Keys ───────────────────────────────────────────────────────────────────

const isBrowse = () => get(searchPattern) === '*' && get(selectedTypeFilter) === 'all';

function mergeKeys(existing: KeyEntry[], incoming: KeyEntry[]): KeyEntry[] {
  if (existing.length === 0) return incoming;
  const names = new Set(existing.map((k) => k.name));
  const fresh = incoming.filter((k) => !names.has(k.name));
  return fresh.length ? existing.concat(fresh) : existing;
}

export async function loadKeys(pattern?: string, reset = false) {
  const seq = reset ? ++activeSearchSeq : activeSearchSeq;
  try {
    isLoading.set(true);
    if (pattern !== undefined) searchPattern.set(pattern);
    const type = get(selectedTypeFilter);

    const result = await tauriInvoke<ScanResult>('scan_keys', {
      pattern: get(searchPattern),
      cursor: reset ? '0' : get(scanCursor),
      count: 1000,
      keyType: type === 'all' ? null : type,
    });
    if (seq !== activeSearchSeq) return;

    const merged = reset ? result.keys : mergeKeys(get(keys), result.keys);
    keys.set(merged);
    if (isBrowse()) {
      browseKeys.set(merged);
      browseCursor.set(result.cursor);
      browseHasMore.set(result.cursor !== '0');
    }
    scanCursor.set(result.cursor);
    hasMore.set(result.cursor !== '0');
  } catch (e) {
    notifyError(e);
  } finally {
    isLoading.set(false);
  }
}

export function filterLocalKeys(query: string, mode: SearchMode, typeOverride?: string) {
  const trimmed = query.trim();
  const type = typeOverride ?? get(selectedTypeFilter);
  if (!trimmed && type === 'all') {
    clearSearch();
    return;
  }
  const all = get(browseKeys);
  if (all.length === 0) return;

  const q = trimmed.toLowerCase();
  const hasGlob = /[*?[]/.test(trimmed);
  const globRe = hasGlob ? globToRegExp(trimmed) : null;

  keys.set(
    all.filter((k) => {
      if (type !== 'all' && k.key_type !== type) return false;
      if (!trimmed) return true;
      if (globRe) return globRe.test(k.name);
      if (mode === 'exact') return k.name === trimmed;
      if (mode === 'prefix') return k.name.toLowerCase().startsWith(q);
      return k.name.toLowerCase().includes(q);
    })
  );
}

function globToRegExp(glob: string): RegExp {
  let re = '';
  for (const ch of glob) {
    if (ch === '*') re += '.*';
    else if (ch === '?') re += '.';
    else re += ch.replace(/[.+^${}()|[\]\\]/g, '\\$&');
  }
  return new RegExp(`^${re}$`, 'i');
}

export function clearSearch() {
  activeSearchSeq++;
  isSearching.set(false);
  const type = get(selectedTypeFilter);
  const bKeys = get(browseKeys);

  if (bKeys.length > 0 && type === 'all') {
    searchPattern.set('*');
    keys.set(bKeys);
    scanCursor.set(get(browseCursor));
    hasMore.set(get(browseHasMore));
  } else if (bKeys.length > 0) {
    keys.set(bKeys.filter((k) => k.key_type === type));
    searchKeys('*', 'contains');
  } else {
    loadKeys('*', true);
  }
}

export async function searchKeys(pattern: string, mode: SearchMode) {
  const seq = ++activeSearchSeq;
  const type = get(selectedTypeFilter);
  const trimmed = pattern.trim();
  if (!trimmed && type === 'all') {
    clearSearch();
    return;
  }

  let pat: string;
  if (!trimmed || trimmed === '*') pat = '*';
  else if (/[*?[]/.test(trimmed)) pat = trimmed;
  else if (mode === 'exact') pat = trimmed;
  else if (mode === 'prefix') pat = `${escapeGlob(trimmed)}*`;
  else pat = `*${escapeGlob(trimmed)}*`;

  searchPattern.set(pat);
  searchMode.set(mode);

  await runSearch(seq, pat, type, '0');
}

/** "Load more" for a filtered view: resume the auto-continuing search from the cursor. */
export async function continueSearch() {
  if (get(isSearching) || get(scanCursor) === '0') return;
  await runSearch(++activeSearchSeq, get(searchPattern), get(selectedTypeFilter), get(scanCursor));
}

// Keep scanning (each request is time-boxed on the server, so Redis stays
// responsive between rounds) until enough matches are found, the whole
// keyspace has been covered, or the user stops / starts another search.
async function runSearch(seq: number, pat: string, type: string, startCursor: string) {
  const started = Date.now();
  let cursor = startCursor;
  let found = 0;
  try {
    isSearching.set(true);
    searchProgress.set({ found: 0, rounds: 0, startedAt: started });
    for (let round = 1; ; round++) {
      const result = await tauriInvoke<ScanResult>('scan_keys', {
        pattern: pat,
        cursor,
        count: 1000,
        keyType: type === 'all' ? null : type,
      });
      if (seq !== activeSearchSeq) return;
      found += result.keys.length;
      keys.update((existing) => mergeKeys(existing, result.keys));
      cursor = result.cursor;
      scanCursor.set(cursor);
      hasMore.set(cursor !== '0');
      searchProgress.set({ found, rounds: round, startedAt: started });
      if (cursor === '0' || found >= SEARCH_TARGET) break;
    }
  } catch (e) {
    if (seq === activeSearchSeq) notifyError(e);
  } finally {
    if (seq === activeSearchSeq) {
      isSearching.set(false);
      searchProgress.set(null);
    }
  }
}

/** Matches to collect before an auto-continuing search pauses ("Load more" continues). */
const SEARCH_TARGET = 500;

export const searchProgress = writable<{ found: number; rounds: number; startedAt: number } | null>(null);

/** Stop an auto-continuing search; results so far stay, "Load more" resumes from the cursor. */
export function stopSearch() {
  if (!get(isSearching)) return;
  activeSearchSeq++;
  isSearching.set(false);
  searchProgress.set(null);
}

function escapeGlob(s: string) {
  return s.replace(/([\\[\]*?])/g, '\\$1');
}

export async function filterByFolder(prefix: string, delimiter = ':') {
  const query = prefix.endsWith(delimiter) ? prefix : `${prefix}${delimiter}`;
  searchMode.set('prefix');
  filterLocalKeys(query, 'prefix');
  await searchKeys(query, 'prefix');
}

// ─── Key detail & mutations ─────────────────────────────────────────────────

export async function loadKeyDetail(key: string, limit?: number) {
  const seq = ++detailSeq;
  if (limit !== undefined) currentDetailLimit = limit;
  else if (get(selectedKey) !== key) currentDetailLimit = 500;
  selectedKey.set(key);
  // Only show the spinner if loading takes noticeable time (avoids flicker).
  const spinner = setTimeout(() => seq === detailSeq && isLoadingDetail.set(true), 120);
  try {
    const detail = await tauriInvoke<KeyDetail>('get_key_detail', { key, limit: currentDetailLimit });
    if (seq !== detailSeq) return;
    keyDetail.set(detail);
  } catch (e) {
    if (seq !== detailSeq) return;
    keyDetail.set(null);
    const msg = errorText(e);
    notifyError(msg);
    if (msg.includes('does not exist')) dropKeysLocally([key]);
  } finally {
    clearTimeout(spinner);
    if (seq === detailSeq) isLoadingDetail.set(false);
  }
}

function dropKeysLocally(names: string[]) {
  const set = new Set(names);
  keys.update((l) => l.filter((k) => !set.has(k.name)));
  browseKeys.update((l) => l.filter((k) => !set.has(k.name)));
  selectedKeys.update((s) => {
    if (![...names].some((n) => s.has(n))) return s;
    const n = new Set(s);
    names.forEach((k) => n.delete(k));
    return n;
  });
  const sel = get(selectedKey);
  if (sel && set.has(sel)) {
    selectedKey.set(null);
    keyDetail.set(null);
  }
}

function addKeyLocally(entry: KeyEntry) {
  keys.update((l) => (l.some((k) => k.name === entry.name) ? l : [entry, ...l]));
  browseKeys.update((l) => (l.some((k) => k.name === entry.name) ? l : [entry, ...l]));
}

export async function createKey(key: string, keyType: string, value: string, ttl?: number) {
  await tauriInvoke('create_key', { key, keyType, value, ttl: ttl ?? null });
  addKeyLocally({ name: key, key_type: keyType });
  notifySuccess(`Created ${key}`);
  await loadKeyDetail(key);
}

export async function deleteSelectedKeys(keysToDelete: string[]) {
  try {
    const n = await tauriInvoke<number>('delete_keys', { keys: keysToDelete });
    dropKeysLocally(keysToDelete);
    notifySuccess(`Deleted ${n} key${n === 1 ? '' : 's'}`);
  } catch (e) {
    notifyError(e);
  }
}

export function selectAllKeys() {
  selectedKeys.set(new Set(get(keys).map((k) => k.name)));
}

export function deselectAllKeys() {
  selectedKeys.set(new Set());
}

export function invertSelection() {
  const curr = get(selectedKeys);
  selectedKeys.set(new Set(get(keys).filter((k) => !curr.has(k.name)).map((k) => k.name)));
}

export function selectKeys(names: string[]) {
  selectedKeys.update((curr) => {
    const next = new Set(curr);
    for (const n of names) next.add(n);
    return next;
  });
}

export function deselectKeys(names: string[]) {
  selectedKeys.update((curr) => {
    const next = new Set(curr);
    for (const n of names) next.delete(n);
    return next;
  });
}

/** Runs a mutation, reloads the open key, reports errors. Returns success. */
async function mutate(key: string, cmd: string, args: Record<string, unknown>, okMsg?: string): Promise<boolean> {
  try {
    await tauriInvoke(cmd, { key, ...args });
    if (okMsg) notifySuccess(okMsg);
    if (get(selectedKey) === key) await loadKeyDetail(key, currentDetailLimit);
    return true;
  } catch (e) {
    notifyError(e);
    return false;
  }
}

export const updateKeyValue = (key: string, value: string, ttl?: number) =>
  mutate(key, 'set_key_value', { value, ttl: ttl ?? null }, 'Saved');
export const updateHashField = (key: string, field: string, value: string) =>
  mutate(key, 'set_hash_field', { field, value });
export const renameHashField = (key: string, oldField: string, newField: string, value: string) =>
  mutate(key, 'rename_hash_field', { oldField, newField, value });
export const removeHashField = (key: string, field: string) => mutate(key, 'delete_hash_field', { field });
export const updateKeyTtl = (key: string, ttl: number) =>
  mutate(key, 'set_key_ttl', { ttl }, ttl < 0 ? 'Expiry removed' : `TTL set to ${ttl}s`);
export const addListItem = (key: string, value: string) => mutate(key, 'add_list_item', { value });
export const setListItem = (key: string, index: number, value: string) =>
  mutate(key, 'set_list_item', { index, value });
export const addSetMember = (key: string, value: string) => mutate(key, 'add_set_member', { value });
export const deleteSetMember = (key: string, member: string) => mutate(key, 'delete_set_member', { member });
export const addZSetMember = (key: string, score: number, member: string) =>
  mutate(key, 'add_zset_member', { score, member });
export const deleteZSetMember = (key: string, member: string) => mutate(key, 'delete_zset_member', { member });

export const deleteListItem = (key: string, value: string, count?: number) =>
  mutate(key, 'delete_list_item', { value, count: count ?? 1 });

/** Delete the element at a specific index (LREM by value would hit the first duplicate). */
export async function deleteListIndex(key: string, index: number) {
  const tomb = `__redis_manager_tombstone_${generateId()}`;
  try {
    await tauriInvoke('set_list_item', { key, index, value: tomb });
    await tauriInvoke('delete_list_item', { key, value: tomb, count: 1 });
  } catch (e) {
    notifyError(e);
  }
  if (get(selectedKey) === key) await loadKeyDetail(key, currentDetailLimit);
}

export async function renameRedisKey(oldKey: string, newKey: string): Promise<boolean> {
  try {
    await tauriInvoke('rename_key', { oldKey, newKey });
    const rename = (l: KeyEntry[]) => l.map((k) => (k.name === oldKey ? { ...k, name: newKey } : k));
    keys.update(rename);
    browseKeys.update(rename);
    selectedKeys.update((s) => {
      if (!s.has(oldKey)) return s;
      const n = new Set(s);
      n.delete(oldKey);
      n.add(newKey);
      return n;
    });
    await loadKeyDetail(newKey);
    return true;
  } catch (e) {
    notifyError(e);
    return false;
  }
}

// ─── Streams ────────────────────────────────────────────────────────────────

/** Append the next older page to the open stream (newest-first paging). */
export async function loadOlderStreamEntries(key: string, count = 200): Promise<void> {
  const d = get(keyDetail);
  if (!d || d.key !== key || d.value.type !== 'Stream' || !d.value.data.next_before) return;
  const before = d.value.data.next_before;
  const seq = detailSeq;
  try {
    const page = await tauriInvoke<StreamPage>('get_stream_entries', { key, before, count });
    keyDetail.update((cur) => {
      // Drop a stale page: the key was reloaded / changed, or another page already landed.
      if (seq !== detailSeq || !cur || cur.key !== key || cur.value.type !== 'Stream') return cur;
      const data = cur.value.data;
      if (data.next_before !== before) return cur;
      const have = new Set(data.entries.map((e) => e.id));
      const fresh = page.entries.filter((e) => !have.has(e.id));
      return { ...cur, value: { type: 'Stream', data: { ...data, entries: data.entries.concat(fresh), next_before: page.next_before } } };
    });
  } catch (e) {
    if (seq === detailSeq) notifyError(e);
  }
}

/** XADD with an auto id; `maxlen` trims approximately. Returns success. */
export async function addStreamEntry(key: string, fields: [string, string][], maxlen?: number): Promise<boolean> {
  try {
    const id = await tauriInvoke<string>('stream_add', { key, fields, maxlen: maxlen ?? null });
    notifySuccess(`Added entry ${id}`);
    if (get(selectedKey) === key) await loadKeyDetail(key);
    return true;
  } catch (e) {
    notifyError(e);
    return false;
  }
}

/** XDEL one entry; updated locally so loaded older pages are kept. */
export async function deleteStreamEntry(key: string, id: string): Promise<boolean> {
  try {
    const n = await tauriInvoke<number>('stream_delete', { key, ids: [id] });
    keyDetail.update((cur) => {
      if (!cur || cur.key !== key || cur.value.type !== 'Stream') return cur;
      const data = cur.value.data;
      return {
        ...cur,
        size: Math.max(0, cur.size - n),
        value: { type: 'Stream', data: { ...data, length: Math.max(0, data.length - n), entries: data.entries.filter((e) => e.id !== id) } },
      };
    });
    return true;
  } catch (e) {
    notifyError(e);
    return false;
  }
}
