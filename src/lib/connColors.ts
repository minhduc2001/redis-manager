import type { ConnColor, SavedConnection } from './types';

export const CONN_COLORS: { id: ConnColor; label: string }[] = [
  { id: 'none', label: 'None' },
  { id: 'red', label: 'Red — production' },
  { id: 'orange', label: 'Orange — staging / UAT' },
  { id: 'yellow', label: 'Yellow' },
  { id: 'green', label: 'Green — dev / local' },
  { id: 'blue', label: 'Blue' },
  { id: 'purple', label: 'Purple' },
];

/** Colour for a connection: explicit tag, else a guess from its name. */
export function connColor(conn: Pick<SavedConnection, 'color' | 'name'> | undefined | null): ConnColor {
  if (!conn) return 'none';
  if (conn.color) return conn.color;
  const n = (conn.name || '').toLowerCase();
  if (/\bprod|production|live\b/.test(n)) return 'red';
  if (/uat|stag|pre-?prod/.test(n)) return 'orange';
  if (/dev|local|test/.test(n)) return 'green';
  return 'none';
}

export const colorVar = (c: ConnColor) => `var(--tag-${c})`;

export function hostLabel(url: string): string {
  const hosts = url
    .split(',')
    .map((s) => s.trim().replace(/^rediss?:\/\//, '').replace(/^.*@/, ''))
    .filter(Boolean);
  if (hosts.length <= 1) return hosts[0] ?? '';
  return `${hosts[0]} +${hosts.length - 1}`;
}
