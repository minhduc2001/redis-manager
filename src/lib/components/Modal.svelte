<script context="module" lang="ts">
  // Stack of open modals: only the top-most one reacts to Escape.
  const stack: number[] = [];
  let seq = 0;
</script>

<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import Icons from './Icons.svelte';

  export let title = '';
  export let width: number | string = 480;
  export let onClose: () => void = () => {};
  /** Form dialogs must not close on a stray click outside. */
  export let closeOnBackdrop = false;
  export let padded = true;
  export let maxHeight = '86vh';

  const id = ++seq;
  let pressedOnBackdrop = false;

  onMount(() => stack.push(id));
  onDestroy(() => {
    const i = stack.indexOf(id);
    if (i >= 0) stack.splice(i, 1);
  });

  function onKey(e: KeyboardEvent) {
    if (e.key !== 'Escape' || e.defaultPrevented) return;
    if (stack[stack.length - 1] !== id) return;
    e.preventDefault();
    onClose();
  }

  function onDown(e: MouseEvent) {
    pressedOnBackdrop = e.target === e.currentTarget;
  }
  function onUp(e: MouseEvent) {
    // Require press AND release on the backdrop, so selecting text in an input
    // and releasing outside never closes the dialog.
    if (closeOnBackdrop && pressedOnBackdrop && e.target === e.currentTarget) onClose();
    pressedOnBackdrop = false;
  }

  $: w = typeof width === 'number' ? `${width}px` : width;
</script>

<svelte:window on:keydown={onKey} />

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="overlay" on:mousedown={onDown} on:mouseup={onUp}>
  <div class="dialog" style="width: {w}; max-height: {maxHeight};" role="dialog" aria-modal="true" aria-label={title}>
    {#if title || $$slots.header}
      <div class="header">
        <slot name="header"><h3>{title}</h3></slot>
        <button class="icon-btn" on:click={onClose} title="Close (Esc)"><Icons name="close" size={14} /></button>
      </div>
    {/if}
    <div class="body" class:padded>
      <slot />
    </div>
    {#if $$slots.footer}
      <div class="footer"><slot name="footer" /></div>
    {/if}
  </div>
</div>

<style>
  .overlay {
    position: fixed;
    inset: 0;
    background: rgba(5, 6, 8, 0.62);
    display: flex;
    align-items: center;
    justify-content: center;
    z-index: 1000;
    padding: 24px;
    animation: fadeIn 0.12s ease;
  }
  .dialog {
    max-width: 100%;
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-xl);
    box-shadow: var(--shadow-lg);
    overflow: hidden;
    animation: popIn 0.14s ease;
  }
  .header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 12px 12px 12px 18px;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }
  .header :global(h3) {
    font-size: 13.5px;
    font-weight: 600;
  }
  .body {
    flex: 1;
    min-height: 0;
    overflow: auto;
  }
  .body.padded {
    padding: 16px 18px;
  }
  .footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 8px;
    padding: 12px 18px;
    border-top: 1px solid var(--border);
    background: var(--bg-app);
    flex-shrink: 0;
  }
</style>
