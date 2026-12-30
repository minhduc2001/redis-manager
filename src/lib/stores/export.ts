import { writable, get } from 'svelte/store';
import { listen } from '@tauri-apps/api/event';
import { tauriInvoke, isTauriEnvironment } from './redis';
import { notify, notifyError, errorText } from './toast';
import type { ExportFormat, ExportProgress, ExportResult } from '$lib/types';

/** The export in progress (one at a time), or null. */
export const exporting = writable<{ key: string; format: ExportFormat; rows: number; total: number } | null>(null);

let listening = false;
function ensureListener() {
  if (listening || !isTauriEnvironment()) return;
  listening = true;
  listen<ExportProgress>('key-export', (e) => {
    exporting.update((x) => (x && x.key === e.payload.key ? { ...x, rows: e.payload.rows, total: e.payload.total } : x));
  });
}

export const FORMAT_LABEL: Record<ExportFormat, string> = { csv: 'CSV', xlsx: 'Excel' };

/** Columns each type is exported with (shown in the export menu). */
export function exportLayout(type: string): string {
  return (
    {
      string: 'value · JSON → table',
      hash: 'field, value',
      list: 'index, value',
      set: 'member',
      zset: 'rank, member, score',
      stream: 'id, time (UTC), one column per field',
    } as Record<string, string>
  )[type] ?? '';
}

export function canExport(type: string): boolean {
  return exportLayout(type) !== '';
}

/** Exports the whole key (not only the loaded part) to a file the user picks. */
export async function exportKey(key: string, format: ExportFormat) {
  if (get(exporting)) {
    notify('Another export is still running');
    return;
  }
  ensureListener();
  exporting.set({ key, format, rows: 0, total: 0 });
  try {
    const r = await tauriInvoke<ExportResult | null>('export_key', { key, format });
    if (!r) return; // dialog closed
    const extra: string[] = [];
    if (r.sheets > 1) extra.push(`${r.sheets} sheets`);
    notify(
      `Exported ${r.rows.toLocaleString()} row${r.rows === 1 ? '' : 's'} to ${r.file_name}${extra.length ? ` (${extra.join(', ')})` : ''}`,
      'success',
      6000,
      { label: 'Show in folder', run: () => tauriInvoke('reveal_last_export').catch(notifyError) }
    );
    if (r.truncated_cells > 0) {
      notify(
        `${r.truncated_cells.toLocaleString()} cell${r.truncated_cells === 1 ? '' : 's'} longer than 32,767 characters were cut (Excel limit). Export as CSV to keep full values.`,
        'info',
        10000
      );
    }
  } catch (e) {
    const msg = errorText(e);
    if (msg === 'Export cancelled') notify('Export cancelled');
    else notifyError(msg);
  } finally {
    exporting.set(null);
  }
}

export async function cancelExport() {
  await tauriInvoke('cancel_export').catch(() => {});
}
