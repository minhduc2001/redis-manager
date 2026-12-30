import { writable } from 'svelte/store';

export type ToastKind = 'info' | 'success' | 'error';

export interface ToastAction {
  label: string;
  run: () => void;
}

export interface Toast {
  id: number;
  kind: ToastKind;
  message: string;
  action?: ToastAction;
}

export const toasts = writable<Toast[]>([]);
let nextId = 1;

export function dismissToast(id: number) {
  toasts.update((list) => list.filter((t) => t.id !== id));
}

export function notify(message: string, kind: ToastKind = 'info', timeout?: number, action?: ToastAction) {
  const id = nextId++;
  toasts.update((list) => {
    // Collapse identical consecutive messages instead of stacking duplicates.
    const filtered = list.filter((t) => t.message !== message);
    return [...filtered, { id, kind, message, action }].slice(-4);
  });
  const ms = timeout ?? (kind === 'error' ? 7000 : 3000);
  if (ms > 0) setTimeout(() => dismissToast(id), ms);
  return id;
}

export const notifySuccess = (msg: string) => notify(msg, 'success');
export const notifyError = (msg: unknown) => notify(errorText(msg), 'error');

export function errorText(e: unknown): string {
  if (e == null) return 'Unknown error';
  if (typeof e === 'string') return e;
  if (e instanceof Error) return e.message;
  return String(e);
}
