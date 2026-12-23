<script lang="ts">
  import { onMount } from 'svelte';
  import { getVersion } from '@tauri-apps/api/app';
  import {
    savedConnections,
    connectionTabs,
    activeConnectionId,
    connectingIds,
    connectSaved,
    disconnectRedis,
    switchConnection,
    duplicateConnection,
    removeConnection,
    moveConnection,
  } from '$lib/stores/redis';
  import { notifyError } from '$lib/stores/toast';
  import { connColor, colorVar, hostLabel } from '$lib/connColors';
  import type { SavedConnection } from '$lib/types';
  import Icons from './Icons.svelte';
  import AboutModal from './AboutModal.svelte';
  import ContextMenu, { type MenuItem } from './ContextMenu.svelte';
  import ConfirmDialog from './ConfirmDialog.svelte';

  /** Opens the connection manager: 'new' or a saved connection id. */
  export let onManage: (id: string | 'new') => void = () => {};

  let appVersion = '';
  let showAbout = false;
  let query = '';
  let menu: { x: number; y: number; items: MenuItem[] } | null = null;
  let confirmDelete: SavedConnection | null = null;
  let dragId: string | null = null;
  let dropIndex: number | null = null;

  onMount(async () => {
    try {
      appVersion = await getVersion();
    } catch {}
  });

  $: openIds = new Set($connectionTabs.map((t) => t.id));
  $: q = query.trim().toLowerCase();
  $: list = q
    ? $savedConnections.filter((c) => c.name.toLowerCase().includes(q) || c.url.toLowerCase().includes(q))
    : $savedConnections;
  $: openCount = $connectionTabs.length;

  async function activate(c: SavedConnection) {
    if (openIds.has(c.id)) {
      await switchConnection(c.id);
      return;
    }
    try {
      await connectSaved(c);
    } catch (e) {
      notifyError(`${c.name}: ${e}`);
    }
  }

  function openMenu(e: MouseEvent, c: SavedConnection) {
    e.preventDefault();
    const open = openIds.has(c.id);
    menu = {
      x: e.clientX,
      y: e.clientY,
      items: [
        open
          ? { label: 'Disconnect', icon: 'unplug', action: () => disconnectRedis(c.id) }
          : { label: 'Connect', icon: 'plug', action: () => activate(c) },
        { label: 'Edit…', icon: 'edit', action: () => onManage(c.id) },
        { label: 'Duplicate', icon: 'duplicate', action: () => duplicateConnection(c.id) },
        { separator: true },
        { label: 'Copy host', icon: 'copy', action: () => navigator.clipboard.writeText(c.url) },
        { separator: true },
        { label: 'Delete…', icon: 'trash', danger: true, action: () => (confirmDelete = c) },
      ],
    };
  }

  function onDragStart(e: DragEvent, id: string) {
    dragId = id;
    e.dataTransfer?.setData('text/plain', id);
    if (e.dataTransfer) e.dataTransfer.effectAllowed = 'move';
  }
  function onDragOver(e: DragEvent, index: number) {
    if (!dragId || q) return;
    e.preventDefault();
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    dropIndex = e.clientY < r.top + r.height / 2 ? index : index + 1;
  }
  function onDrop() {
    if (dragId && dropIndex !== null) {
      const from = $savedConnections.findIndex((c) => c.id === dragId);
      moveConnection(dragId, from < dropIndex ? dropIndex - 1 : dropIndex);
    }
    dragId = null;
    dropIndex = null;
  }
</script>

<div class="sidebar">
  <div class="brand">
    <img src="/favicon.png" alt="" class="logo" />
    <span class="title">Redis Manager</span>
    <button class="icon-btn" on:click={() => (showAbout = true)} title="About">
      <Icons name="info" size={13} />
    </button>
  </div>

  <div class="section-head">
    <span class="section-label">Connections</span>
    {#if openCount > 0}<span class="count" title="Open connections">{openCount} open</span>{/if}
    <span class="spacer"></span>
    <button class="icon-btn" on:click={() => onManage($activeConnectionId ?? 'new')} title="Manage connections">
      <Icons name="settings" size={13} />
    </button>
    <button class="icon-btn" on:click={() => onManage('new')} title="New connection">
      <Icons name="plus" size={14} />
    </button>
  </div>

  {#if $savedConnections.length > 5}
    <div class="filter">
      <Icons name="search" size={12} />
      <input bind:value={query} placeholder="Filter…" spellcheck="false" />
      {#if query}
        <button class="icon-btn tiny" on:click={() => (query = '')}><Icons name="close" size={10} /></button>
      {/if}
    </div>
  {/if}

  <div class="conn-list" on:dragend={onDrop} role="list">
    {#each list as c, i (c.id)}
      {@const open = openIds.has(c.id)}
      {@const active = $activeConnectionId === c.id}
      {@const busy = $connectingIds.has(c.id)}
      {#if dropIndex === i && dragId}<div class="drop-line"></div>{/if}
      <!-- svelte-ignore a11y_click_events_have_key_events -->
      <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
      <div
        class="conn"
        class:open
        class:active
        role="listitem"
        draggable={!q}
        on:dragstart={(e) => onDragStart(e, c.id)}
        on:dragover={(e) => onDragOver(e, i)}
        on:drop|preventDefault={onDrop}
        on:click={() => activate(c)}
        on:contextmenu={(e) => openMenu(e, c)}
        title="{c.name}\n{c.url}"
      >
        <span class="tag" style="background: {colorVar(connColor(c))}"></span>
        <div class="conn-text">
          <span class="conn-name">
            {c.name}
            {#if c.readOnly}<span class="ro" title="Read-only (safe mode)"><Icons name="lock" size={10} /></span>{/if}
          </span>
          <span class="conn-host">{hostLabel(c.url)}</span>
        </div>
        <div class="conn-right">
          {#if busy}
            <span class="animate-spin muted"><Icons name="refresh" size={12} /></span>
          {:else}
            <span class="status" class:on={open} title={open ? 'Connected' : 'Not connected'}></span>
          {/if}
          <div class="hover-actions">
            <button class="icon-btn" on:click|stopPropagation={() => onManage(c.id)} title="Edit connection">
              <Icons name="edit" size={12} />
            </button>
            {#if open}
              <button class="icon-btn danger" on:click|stopPropagation={() => disconnectRedis(c.id)} title="Disconnect">
                <Icons name="unplug" size={12} />
              </button>
            {/if}
          </div>
        </div>
      </div>
    {/each}
    {#if dropIndex === list.length && dragId}<div class="drop-line"></div>{/if}

    {#if list.length === 0}
      <div class="empty">
        {#if q}No match for “{query}”{:else}No saved connections{/if}
      </div>
    {/if}
  </div>

  <button class="footer" on:click={() => (showAbout = true)} title="About">
    <span>Ngô Minh Đức</span>
    {#if appVersion}<span class="ver">v{appVersion}</span>{/if}
  </button>
</div>

{#if menu}
  <ContextMenu x={menu.x} y={menu.y} items={menu.items} onClose={() => (menu = null)} />
{/if}

{#if confirmDelete}
  {@const c = confirmDelete}
  <ConfirmDialog
    title="Delete connection"
    confirmLabel="Delete"
    danger
    onConfirm={async () => {
      confirmDelete = null;
      await removeConnection(c.id);
    }}
    onCancel={() => (confirmDelete = null)}
  >
    Delete saved connection <strong>{c.name}</strong>?
  </ConfirmDialog>
{/if}

{#if showAbout}
  <AboutModal onClose={() => (showAbout = false)} />
{/if}

<style>
  .sidebar {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--bg-app);
    border-right: 1px solid var(--border);
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 40px;
    padding: 0 8px 0 12px;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }
  .logo { width: 18px; height: 18px; border-radius: 4px; }
  .title { flex: 1; font-size: 12.5px; font-weight: 600; letter-spacing: -0.1px; }

  .section-head {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 10px 6px 6px 12px;
    flex-shrink: 0;
  }
  .count { font-size: 10.5px; color: var(--success); }
  .spacer { flex: 1; }

  .filter {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0 8px 6px;
    height: 26px;
    padding: 0 4px 0 8px;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-input);
    color: var(--text-muted);
    flex-shrink: 0;
  }
  .filter:focus-within { border-color: var(--border-focus); }
  .filter input {
    flex: 1;
    min-width: 0;
    border: none;
    outline: none;
    background: none;
    font-size: 12px;
    color: var(--text-primary);
  }
  .filter input::placeholder { color: var(--text-faint); }
  .icon-btn.tiny { width: 18px; height: 18px; }

  .conn-list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 0 6px 8px;
  }
  .conn {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 5px 6px 5px 4px;
    border-radius: var(--radius-md);
    cursor: pointer;
    position: relative;
  }
  .conn:hover { background: var(--bg-hover); }
  .conn.active { background: var(--bg-selected); }
  .tag {
    width: 3px;
    align-self: stretch;
    border-radius: 2px;
    flex-shrink: 0;
    opacity: 0.9;
  }
  .conn-text { flex: 1; min-width: 0; display: flex; flex-direction: column; line-height: 1.3; }
  .conn-name {
    font-size: 12.5px;
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .conn.open .conn-name { color: var(--text-primary); }
  .conn.active .conn-name { font-weight: 600; }
  .conn-host {
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .conn-right { display: flex; align-items: center; flex-shrink: 0; }
  .status {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    border: 1px solid var(--text-faint);
    margin: 0 4px;
  }
  .status.on { background: var(--success); border-color: var(--success); }
  .muted { color: var(--text-muted); margin: 0 2px; }
  .hover-actions { display: none; }
  .conn:hover .hover-actions { display: flex; }
  .conn:hover .status, .conn:hover .muted { display: none; }
  .hover-actions .icon-btn { width: 22px; height: 22px; }

  .drop-line { height: 2px; background: var(--accent); border-radius: 1px; margin: 0 4px; }
  .empty { padding: 16px 8px; text-align: center; color: var(--text-muted); font-size: 12px; }

  .footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    height: 30px;
    padding: 0 12px;
    border: none;
    border-top: 1px solid var(--border);
    background: none;
    color: var(--text-muted);
    font-size: 11px;
    cursor: pointer;
    flex-shrink: 0;
  }
  .footer:hover { color: var(--text-secondary); }
  .ver { font-family: var(--font-mono); font-size: 10.5px; }
  .ro { display: inline-flex; vertical-align: -1px; margin-left: 4px; color: var(--warning); }
</style>
