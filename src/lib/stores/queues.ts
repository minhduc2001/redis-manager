// BullMQ / Bull queue viewer state. Queue lists are cached per connection so
// switching tabs or connections does not rescan the keyspace.
import { writable, get } from 'svelte/store';
import { tauriInvoke, activeScope } from './redis';
import { notifyError } from './toast';

export interface QueueRef {
  prefix: string;
  name: string;
}

export interface QueueInfo extends QueueRef {
  /** "bullmq", or "bull" for legacy Bull 3/4 queues (read-only). */
  kind: 'bullmq' | 'bull';
  /** meta `version`, e.g. "bullmq:5.12.0". */
  version: string | null;
  /** Write actions available (BullMQ 5.x, and a hash-tagged prefix on clusters). */
  actions: boolean;
  actions_note: string | null;
}

export interface QueueCounts extends QueueRef {
  wait: number;
  active: number;
  paused: number;
  prioritized: number;
  delayed: number;
  waiting_children: number;
  completed: number;
  failed: number;
  is_paused: boolean;
}

export type JobState =
  | 'wait'
  | 'active'
  | 'paused'
  | 'prioritized'
  | 'delayed'
  | 'waiting-children'
  | 'completed'
  | 'failed';

export const JOB_STATES: { id: JobState; label: string; short: string; count: keyof QueueCounts }[] = [
  { id: 'wait', label: 'Waiting', short: 'Wait', count: 'wait' },
  { id: 'active', label: 'Active', short: 'Active', count: 'active' },
  { id: 'paused', label: 'Paused', short: 'Paused', count: 'paused' },
  { id: 'prioritized', label: 'Prioritized', short: 'Prio', count: 'prioritized' },
  { id: 'delayed', label: 'Delayed', short: 'Delayed', count: 'delayed' },
  { id: 'waiting-children', label: 'Waiting children', short: 'Children', count: 'waiting_children' },
  { id: 'completed', label: 'Completed', short: 'Done', count: 'completed' },
  { id: 'failed', label: 'Failed', short: 'Failed', count: 'failed' },
];

export interface JobSummary {
  id: string;
  exists: boolean;
  name: string | null;
  timestamp: number | null;
  processed_on: number | null;
  finished_on: number | null;
  attempts_made: number | null;
  attempts_started: number | null;
  progress: string | null;
  failed_reason: string | null;
  delay: number | null;
  priority: number | null;
  score: number | null;
}

export interface JobPage {
  total: number;
  start: number;
  jobs: JobSummary[];
}

export interface JobDetail {
  id: string;
  key: string;
  state: JobState | 'unknown';
  fields: { field: string; value: string }[];
  truncated: string[];
  logs: string[];
  logs_total: number;
}

interface DiscoverResult {
  cursor: string;
  queues: QueueInfo[];
}

interface Cache {
  queues: QueueInfo[];
  cursor: string;
  complete: boolean;
  scannedAt: number;
}

export interface DiscoveryState {
  running: boolean;
  rounds: number;
  complete: boolean;
  scannedAt: number | null;
}

/** Stable key for maps; queue names never contain a newline. */
export const qkey = (q: QueueRef) => `${q.prefix}\n${q.name}`;
export const qref = (q: QueueRef): QueueRef => ({ prefix: q.prefix, name: q.name });
/** Raw key of a queue's `suffix` (job hash, list, meta…). */
export const qkeyOf = (q: QueueRef, suffix: string) => `${q.prefix}:${q.name}:${suffix}`;

const cache = new Map<string, Cache>();

export const queues = writable<QueueInfo[]>([]);
export const discovery = writable<DiscoveryState>({ running: false, rounds: 0, complete: false, scannedAt: null });
export const counts = writable<Record<string, QueueCounts>>({});
export const countsError = writable<string | null>(null);
/** Queue opened in the detail view (null = overview). */
export const selectedQueue = writable<QueueInfo | null>(null);

let discoverSeq = 0;
let countsConn: string | null = null;

function sortQueues(list: QueueInfo[]) {
  return list.sort((a, b) => a.name.localeCompare(b.name) || a.prefix.localeCompare(b.prefix));
}

/** Shows the cached list of `connId`. Returns false when it was never scanned. */
export function showCached(connId: string | null): boolean {
  discoverSeq++; // a scan of another connection must not write here
  selectedQueue.set(null);
  if (countsConn !== connId) {
    counts.set({});
    countsError.set(null);
    countsConn = connId;
  }
  const c = connId ? cache.get(connId) : undefined;
  queues.set(c ? [...c.queues] : []);
  discovery.set({ running: false, rounds: 0, complete: c?.complete ?? false, scannedAt: c?.scannedAt ?? null });
  return !!c;
}

/**
 * Scan for queues. Each backend round is time-boxed (~1.5 s per node) so Redis
 * stays responsive; rounds continue until the keyspace is covered or stopped.
 */
export async function discoverQueues(fresh = true) {
  const connId = get(activeScope);
  if (!connId) return;
  const seq = ++discoverSeq;
  const prev = cache.get(connId);
  let cursor = fresh || !prev ? '0' : prev.cursor;
  const found = new Map<string, QueueInfo>();
  if (!fresh && prev) prev.queues.forEach((q) => found.set(qkey(q), q));
  discovery.set({ running: true, rounds: 0, complete: false, scannedAt: prev?.scannedAt ?? null });
  try {
    for (let round = 1; ; round++) {
      const res = await tauriInvoke<DiscoverResult>('bullmq_discover', { cursor });
      if (seq !== discoverSeq || get(activeScope) !== connId) return;
      res.queues.forEach((q) => found.set(qkey(q), q));
      cursor = res.cursor;
      const complete = cursor === '0';
      const list = sortQueues([...found.values()]);
      cache.set(connId, { queues: list, cursor, complete, scannedAt: Date.now() });
      queues.set([...list]);
      discovery.set({ running: !complete, rounds: round, complete, scannedAt: Date.now() });
      if (complete) break;
    }
  } catch (e) {
    if (seq === discoverSeq) notifyError(e);
  } finally {
    if (seq === discoverSeq) discovery.update((d) => ({ ...d, running: false }));
  }
}

export function stopDiscovery() {
  discoverSeq++;
  discovery.update((d) => ({ ...d, running: false }));
}

/** Refresh counts of the given queues (all listed queues by default). */
export async function refreshCounts(only?: QueueRef[]) {
  const connId = get(activeScope);
  const list = (only ?? get(queues)).map(qref);
  if (!connId || list.length === 0) return;
  try {
    const res: QueueCounts[] = [];
    for (let i = 0; i < list.length; i += 200) {
      res.push(...(await tauriInvoke<QueueCounts[]>('bullmq_queue_counts', { queues: list.slice(i, i + 200) })));
    }
    if (get(activeScope) !== connId) return;
    counts.update((m) => {
      const next = { ...m };
      res.forEach((c) => (next[qkey(c)] = c));
      return next;
    });
    countsError.set(null);
  } catch (e) {
    if (get(activeScope) === connId) countsError.set(String(e));
  }
}

export const listJobs = (queue: QueueRef, jobState: JobState, start: number, count: number) =>
  tauriInvoke<JobPage>('bullmq_list_jobs', { queue: qref(queue), jobState, start, count });

export const getJob = (queue: QueueRef, id: string) =>
  tauriInvoke<JobDetail | null>('bullmq_get_job', { queue: qref(queue), id });

export const retryJob = (queue: QueueRef, id: string) => tauriInvoke<void>('bullmq_retry_job', { queue: qref(queue), id });
export const promoteJob = (queue: QueueRef, id: string) =>
  tauriInvoke<void>('bullmq_promote_job', { queue: qref(queue), id });
export const removeJob = (queue: QueueRef, id: string) => tauriInvoke<void>('bullmq_remove_job', { queue: qref(queue), id });
export const setPaused = (queue: QueueRef, paused: boolean) =>
  tauriInvoke<void>('bullmq_set_paused', { queue: qref(queue), paused });
export const cleanJobs = (queue: QueueRef, jobState: 'completed' | 'failed', graceMs: number, limit: number) =>
  tauriInvoke<number>('bullmq_clean', { queue: qref(queue), jobState, graceMs, limit });

// ─── Formatting ─────────────────────────────────────────────────────────────

export function fmtCount(n: number | undefined): string {
  if (n === undefined) return '–';
  if (n < 10_000) return n.toLocaleString();
  if (n < 1_000_000) return `${(n / 1000).toFixed(n < 100_000 ? 1 : 0)}k`;
  return `${(n / 1_000_000).toFixed(1)}M`;
}

export function relTime(ts: number | null | undefined, now = Date.now()): string {
  if (!ts) return '–';
  const d = ts - now;
  const a = Math.abs(d);
  const units: [number, string][] = [
    [86_400_000, 'd'],
    [3_600_000, 'h'],
    [60_000, 'm'],
    [1000, 's'],
  ];
  let text = 'now';
  for (const [ms, u] of units) {
    if (a >= ms) {
      text = `${Math.floor(a / ms)}${u}`;
      break;
    }
  }
  if (text === 'now') return 'just now';
  return d > 0 ? `in ${text}` : `${text} ago`;
}

export function absTime(ts: number | null | undefined): string {
  if (!ts) return '';
  const d = new Date(ts);
  return isNaN(d.getTime()) ? String(ts) : d.toLocaleString();
}

/** Due time of a delayed job: BullMQ 5 scores are `timestamp * 0x1000 + counter`. */
export function dueTime(j: JobSummary): number | null {
  if (j.score && j.score > 1e15) return Math.floor(j.score / 4096);
  if (j.timestamp && j.delay) return j.timestamp + j.delay;
  return j.score || null;
}

/** Pretty JSON when the text parses, raw text otherwise. */
export function pretty(text: string | null | undefined): string {
  if (text == null) return '';
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}
