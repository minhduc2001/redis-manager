<script lang="ts">
  import { onDestroy } from 'svelte';
  import { toasts, dismissToast, notify } from '$lib/stores/toast';
  import { error } from '$lib/stores/redis';
  import Icons from './Icons.svelte';

  // Bridge the legacy `error` store into toasts.
  const unsub = error.subscribe((msg) => {
    if (msg) {
      notify(msg, 'error');
      error.set(null);
    }
  });
  onDestroy(unsub);

  const icon = { info: 'info', success: 'check', error: 'alert' } as const;
</script>

<div class="toaster" aria-live="polite">
  {#each $toasts as t (t.id)}
    <!-- svelte-ignore a11y_click_events_have_key_events -->
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div class="toast {t.kind}" on:click={() => dismissToast(t.id)} title="Click to dismiss">
      <span class="ico"><Icons name={icon[t.kind]} size={14} /></span>
      <span class="msg selectable">{t.message}</span>
      {#if t.action}
        <button
          class="act"
          on:click|stopPropagation={() => { t.action?.run(); dismissToast(t.id); }}
        >{t.action.label}</button>
      {/if}
    </div>
  {/each}
</div>

<style>
  .toaster {
    position: fixed;
    right: 14px;
    bottom: 34px;
    z-index: 3000;
    display: flex;
    flex-direction: column;
    gap: 6px;
    align-items: flex-end;
    pointer-events: none;
  }
  .toast {
    pointer-events: auto;
    display: flex;
    align-items: flex-start;
    gap: 8px;
    max-width: 420px;
    padding: 8px 12px;
    background: var(--bg-raised);
    border: 1px solid var(--border-strong);
    border-left-width: 3px;
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-md);
    font-size: 12px;
    cursor: pointer;
    animation: popIn 0.15s ease;
  }
  .toast.success { border-left-color: var(--success); }
  .toast.success .ico { color: var(--success); }
  .toast.error { border-left-color: var(--error); }
  .toast.error .ico { color: var(--error); }
  .toast.info { border-left-color: var(--accent); }
  .toast.info .ico { color: var(--accent); }
  .ico { display: inline-flex; padding-top: 1px; }
  .msg { line-height: 1.45; word-break: break-word; }
  .act {
    flex-shrink: 0;
    margin: -2px -4px -2px 4px;
    padding: 2px 8px;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--accent);
    font-size: 11.5px;
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }
  .act:hover { background: var(--bg-hover); }
</style>
