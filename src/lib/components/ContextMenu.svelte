<script context="module" lang="ts">
  export interface MenuItem {
    label?: string;
    icon?: string;
    hint?: string;
    danger?: boolean;
    disabled?: boolean;
    separator?: boolean;
    action?: () => void;
  }
</script>

<script lang="ts">
  import { onMount, tick } from 'svelte';
  import Icons from './Icons.svelte';

  export let x: number;
  export let y: number;
  export let items: MenuItem[] = [];
  export let onClose: () => void = () => {};

  let el: HTMLDivElement;
  let left = x;
  let top = y;

  onMount(async () => {
    await tick();
    const r = el.getBoundingClientRect();
    left = Math.min(x, window.innerWidth - r.width - 6);
    top = Math.min(y, window.innerHeight - r.height - 6);
  });

  function run(item: MenuItem) {
    if (item.disabled || item.separator) return;
    onClose();
    item.action?.();
  }

  function onWindowDown(e: MouseEvent) {
    if (el && !el.contains(e.target as Node)) onClose();
  }
  function onKey(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      e.preventDefault();
      onClose();
    }
  }
</script>

<svelte:window on:mousedown|capture={onWindowDown} on:keydown={onKey} on:blur={onClose} on:resize={onClose} />

<div class="menu" bind:this={el} style="left: {left}px; top: {top}px" role="menu">
  {#each items as item}
    {#if item.separator}
      <div class="sep"></div>
    {:else}
      <button class="item" class:danger={item.danger} disabled={item.disabled} on:click={() => run(item)} role="menuitem">
        <span class="ico">{#if item.icon}<Icons name={item.icon} size={13} />{/if}</span>
        <span class="label">{item.label}</span>
        {#if item.hint}<span class="hint">{item.hint}</span>{/if}
      </button>
    {/if}
  {/each}
</div>

<style>
  .menu {
    position: fixed;
    z-index: 2000;
    min-width: 190px;
    padding: 4px;
    background: var(--bg-raised);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-lg);
    box-shadow: var(--shadow-md);
    animation: fadeIn 0.08s ease;
  }
  .item {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 8px;
    height: 26px;
    padding: 0 8px;
    border: none;
    background: none;
    border-radius: var(--radius-sm);
    font-size: 12px;
    color: var(--text-primary);
    cursor: pointer;
    text-align: left;
  }
  .item:hover:not(:disabled) { background: var(--accent); color: #fff; }
  .item:hover:not(:disabled) .hint, .item:hover:not(:disabled) .ico { color: #fff; }
  .item.danger { color: var(--error); }
  .item.danger:hover:not(:disabled) { background: var(--error); color: #fff; }
  .item:disabled { opacity: 0.4; cursor: default; }
  .ico { width: 14px; display: inline-flex; color: var(--text-muted); }
  .label { flex: 1; }
  .hint { font-size: 11px; color: var(--text-muted); }
  .sep { height: 1px; background: var(--border); margin: 4px 2px; }
</style>
