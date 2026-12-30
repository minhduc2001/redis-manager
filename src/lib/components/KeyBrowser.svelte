<script lang="ts">
  import {
    keys,
    selectedKey,
    selectedKeys,
    loadKeys,
    loadKeyDetail,
    deleteSelectedKeys,
    selectAllKeys,
    deselectAllKeys,
    invertSelection,
    selectKeys,
    deselectKeys,
    hasMore,
    isLoading,
    isSearching,
    searchProgress,
    stopSearch,
    continueSearch,
    searchPattern,
    filterByFolder,
    activeConnectionId,
    activeReadOnly,
  } from '$lib/stores/redis';
  import { notifySuccess } from '$lib/stores/toast';
  import {
    buildTree,
    flattenTree,
    flatRows,
    collectKeys,
    collectFolderPaths,
    selectedCountByFolder,
    type Row,
    type TreeNode,
  } from '$lib/keyTree';
  import SearchBar from './SearchBar.svelte';
  import CreateKeyModal from './CreateKeyModal.svelte';
  import ConfirmDialog from './ConfirmDialog.svelte';
  import ContextMenu, { type MenuItem } from './ContextMenu.svelte';
  import { exportKey, canExport } from '$lib/stores/export';
  import Icons from './Icons.svelte';

  const ROW_H = 26;
  const OVERSCAN = 10;
  const PREFS = 'redis-manager-browser-prefs';

  let searchBar: SearchBar;
  let listEl: HTMLDivElement;
  let scrollTop = 0;
  let viewH = 400;

  let viewMode: 'tree' | 'flat' = 'tree';
  let delimiter = ':';
  try {
    const p = JSON.parse(localStorage.getItem(PREFS) || '{}');
    if (p.viewMode === 'flat' || p.viewMode === 'tree') viewMode = p.viewMode;
    if (typeof p.delimiter === 'string' && p.delimiter) delimiter = p.delimiter;
  } catch {}
  $: try {
    localStorage.setItem(PREFS, JSON.stringify({ viewMode, delimiter }));
  } catch {}

  let expanded = new Set<string>();
  let cursorId: string | null = null;
  let anchorName: string | null = null;
  let showCreate = false;
  let createPrefix = '';
  let pendingDelete: string[] | null = null;
  let menu: { x: number; y: number; items: MenuItem[] } | null = null;
  let detailTimer: ReturnType<typeof setTimeout>;

  export function focusSearch() {
    searchBar?.focus();
  }
  export function openCreate() {
    if ($activeReadOnly) return;
    createPrefix = currentFolderPrefix();
    showCreate = true;
  }
  export function refresh() {
    handleRefresh();
  }

  // Reset view state when switching connection.
  let lastConn: string | null = null;
  $: if ($activeConnectionId !== lastConn) {
    lastConn = $activeConnectionId;
    expanded = new Set();
    cursorId = null;
    anchorName = null;
    if (listEl) listEl.scrollTop = 0;
  }

  $: tree = viewMode === 'tree' ? buildTree($keys, delimiter) : null;

  // While searching with a small result set, open every folder so matches are visible.
  $: if (tree && $searchPattern !== '*' && $keys.length > 0 && $keys.length <= 400) {
    expanded = new Set(collectFolderPaths(tree));
  }

  $: rows = tree ? flattenTree(tree, expanded, delimiter) : flatRows($keys);
  $: selCounts = tree ? selectedCountByFolder($selectedKeys, delimiter) : new Map<string, number>();

  $: start = Math.max(0, Math.floor(scrollTop / ROW_H) - OVERSCAN);
  $: end = Math.min(rows.length, Math.ceil((scrollTop + viewH) / ROW_H) + OVERSCAN);
  $: visible = rows.slice(start, end);

  $: allChecked = $keys.length > 0 && $selectedKeys.size >= $keys.length;
  $: someChecked = $selectedKeys.size > 0 && !allChecked;

  function folderState(node: TreeNode, counts: Map<string, number>): 'on' | 'mixed' | '' {
    const n = counts.get(node.path) ?? 0;
    return n === 0 ? '' : n >= node.count ? 'on' : 'mixed';
  }

  // ─── actions ──────────────────────────────────────────
  function currentFolderPrefix(): string {
    const row = rows.find((r) => r.id === cursorId);
    if (row?.kind === 'folder') return row.node.path + delimiter;
    if (row?.kind === 'key' && row.depth > 0) return row.key.name.slice(0, row.key.name.length - row.label.length);
    return '';
  }

  function toggleFolder(path: string, open?: boolean) {
    const next = new Set(expanded);
    const willOpen = open ?? !next.has(path);
    if (willOpen) next.add(path);
    else next.delete(path);
    expanded = next;
  }

  function setAllExpanded(open: boolean, node: TreeNode | null = tree) {
    if (!node) return;
    const paths = collectFolderPaths(node);
    const next = new Set(expanded);
    for (const p of paths) open ? next.add(p) : next.delete(p);
    expanded = next;
  }

  function openKey(name: string, immediate = true) {
    clearTimeout(detailTimer);
    if (immediate) loadKeyDetail(name);
    else detailTimer = setTimeout(() => loadKeyDetail(name), 140);
  }

  function toggleCheck(name: string) {
    if ($selectedKeys.has(name)) deselectKeys([name]);
    else selectKeys([name]);
    anchorName = name;
  }

  function toggleFolderCheck(node: TreeNode) {
    const names = collectKeys(node);
    if (folderState(node, selCounts) === 'on') deselectKeys(names);
    else selectKeys(names);
  }

  function rangeCheck(toName: string) {
    const keyRows = rows.filter((r): r is Extract<Row, { kind: 'key' }> => r.kind === 'key');
    const a = keyRows.findIndex((r) => r.key.name === anchorName);
    const b = keyRows.findIndex((r) => r.key.name === toName);
    if (a < 0 || b < 0) return toggleCheck(toName);
    const [lo, hi] = a < b ? [a, b] : [b, a];
    selectKeys(keyRows.slice(lo, hi + 1).map((r) => r.key.name));
  }

  function onRowClick(e: MouseEvent, row: Row) {
    cursorId = row.id;
    listEl?.focus({ preventScroll: true });
    if (row.kind === 'folder') {
      toggleFolder(row.node.path);
      return;
    }
    if (e.shiftKey && anchorName) rangeCheck(row.key.name);
    else if (e.ctrlKey || e.metaKey) toggleCheck(row.key.name);
    else {
      anchorName = row.key.name;
      openKey(row.key.name);
    }
  }

  function handleRefresh() {
    expanded = new Set();
    loadKeys(undefined, true);
  }

  async function copyText(text: string, msg: string) {
    await navigator.clipboard.writeText(text);
    notifySuccess(msg);
  }

  function askDelete(names: string[]) {
    if (names.length && !$activeReadOnly) pendingDelete = names;
  }

  async function doDelete() {
    const names = pendingDelete ?? [];
    pendingDelete = null;
    await deleteSelectedKeys(names);
    listEl?.focus({ preventScroll: true });
  }

  // ─── keyboard navigation ──────────────────────────────
  function ensureVisible(index: number) {
    if (!listEl) return;
    const top = index * ROW_H;
    if (top < listEl.scrollTop) listEl.scrollTop = top;
    else if (top + ROW_H > listEl.scrollTop + viewH) listEl.scrollTop = top + ROW_H - viewH;
  }

  function moveTo(index: number, openDetail = true) {
    if (rows.length === 0) return;
    const i = Math.max(0, Math.min(rows.length - 1, index));
    const row = rows[i];
    cursorId = row.id;
    ensureVisible(i);
    if (openDetail && row.kind === 'key') {
      anchorName = row.key.name;
      openKey(row.key.name, false);
    }
  }

  function onListKey(e: KeyboardEvent) {
    const idx = cursorId ? rows.findIndex((r) => r.id === cursorId) : -1;
    const row = idx >= 0 ? rows[idx] : null;
    const page = Math.max(1, Math.floor(viewH / ROW_H) - 1);
    const mod = e.ctrlKey || e.metaKey;

    switch (e.key) {
      case 'ArrowDown': moveTo(idx + 1); break;
      case 'ArrowUp': moveTo(idx < 0 ? 0 : idx - 1); break;
      case 'PageDown': moveTo(idx + page); break;
      case 'PageUp': moveTo(idx - page); break;
      case 'Home': moveTo(0); break;
      case 'End': moveTo(rows.length - 1); break;
      case 'ArrowRight':
        if (row?.kind === 'folder') {
          if (!row.expanded) toggleFolder(row.node.path, true);
          else moveTo(idx + 1);
        }
        break;
      case 'ArrowLeft':
        if (row?.kind === 'folder' && row.expanded) toggleFolder(row.node.path, false);
        else if (row && row.depth > 0) {
          for (let i = idx - 1; i >= 0; i--) {
            const r = rows[i];
            if (r.kind === 'folder' && r.depth === row.depth - 1) {
              moveTo(i, false);
              break;
            }
          }
        }
        break;
      case 'Enter':
        if (row?.kind === 'folder') toggleFolder(row.node.path);
        else if (row) openKey(row.key.name);
        break;
      case ' ':
        if (row?.kind === 'folder') toggleFolderCheck(row.node);
        else if (row) toggleCheck(row.key.name);
        break;
      case 'Delete':
        if ($selectedKeys.size > 0) askDelete([...$selectedKeys]);
        else if (row?.kind === 'key') askDelete([row.key.name]);
        break;
      case 'c':
      case 'C':
        if (!mod) return;
        if ($selectedKeys.size > 0) copyText([...$selectedKeys].join('\n'), `Copied ${$selectedKeys.size} key names`);
        else if (row?.kind === 'key') copyText(row.key.name, 'Key name copied');
        else if (row?.kind === 'folder') copyText(row.node.path + delimiter, 'Prefix copied');
        break;
      case 'a':
      case 'A':
        if (!mod) return;
        selectAllKeys();
        break;
      case 'Escape':
        if ($selectedKeys.size === 0) return;
        deselectAllKeys();
        break;
      default:
        return;
    }
    e.preventDefault();
  }

  // ─── context menu ─────────────────────────────────────
  function onRowMenu(e: MouseEvent, row: Row) {
    e.preventDefault();
    cursorId = row.id;
    const items: MenuItem[] =
      row.kind === 'key'
        ? [
            { label: 'Open', icon: 'chevron-right', action: () => openKey(row.key.name) },
            { label: 'Copy key name', icon: 'copy', hint: 'Ctrl+C', action: () => copyText(row.key.name, 'Key name copied') },
            {
              label: $selectedKeys.has(row.key.name) ? 'Uncheck' : 'Check',
              icon: 'check',
              hint: 'Space',
              action: () => toggleCheck(row.key.name),
            },
            ...(canExport(row.key.key_type)
              ? [
                  { separator: true },
                  { label: 'Export to Excel…', icon: 'download', action: () => exportKey(row.key.name, 'xlsx') },
                  { label: 'Export to CSV…', icon: 'download', action: () => exportKey(row.key.name, 'csv') },
                ]
              : []),
            { separator: true },
            {
              label: $selectedKeys.size > 1 && $selectedKeys.has(row.key.name) ? `Delete ${$selectedKeys.size} checked…` : 'Delete…',
              icon: 'trash',
              danger: true,
              hint: 'Del',
              action: () =>
                askDelete($selectedKeys.size > 1 && $selectedKeys.has(row.key.name) ? [...$selectedKeys] : [row.key.name]),
            },
          ]
        : [
            { label: row.expanded ? 'Collapse' : 'Expand', icon: row.expanded ? 'chevron-down' : 'chevron-right', action: () => toggleFolder(row.node.path) },
            { label: 'Expand all below', icon: 'expand', action: () => setAllExpanded(true, row.node) },
            { label: 'Collapse all below', icon: 'collapse', action: () => setAllExpanded(false, row.node) },
            { separator: true },
            { label: `Scan Redis for ${row.node.path}${delimiter}*`, icon: 'search', action: () => filterByFolder(row.node.path, delimiter) },
            { label: 'New key here…', icon: 'plus', action: () => { createPrefix = row.node.path + delimiter; showCreate = true; } },
            { label: 'Check all keys in folder', icon: 'check', action: () => selectKeys(collectKeys(row.node)) },
            { label: 'Copy prefix', icon: 'copy', action: () => copyText(row.node.path + delimiter, 'Prefix copied') },
            { separator: true },
            { label: `Delete ${row.node.count} loaded keys…`, icon: 'trash', danger: true, action: () => askDelete(collectKeys(row.node)) },
          ];
    menu = { x: e.clientX, y: e.clientY, items: $activeReadOnly ? withoutWrites(items) : items };
  }

  /** Read-only mode: drop create / delete entries (and a separator left dangling at the end). */
  function withoutWrites(items: MenuItem[]): MenuItem[] {
    const out = items.filter((i) => i.icon !== 'trash' && i.icon !== 'plus');
    while (out.length && out[out.length - 1].separator) out.pop();
    return out;
  }

  function typeClass(t: string) {
    return ['string', 'hash', 'list', 'set', 'zset', 'stream'].includes(t) ? `badge-${t}` : 'badge-unknown';
  }
  function typeLabel(t: string) {
    return ({ string: 'STR', hash: 'HASH', list: 'LIST', set: 'SET', zset: 'ZSET', stream: 'STRM' } as Record<string, string>)[t] ?? t.slice(0, 4).toUpperCase();
  }
</script>

<div class="kb">
  <div class="head">
    <SearchBar bind:this={searchBar} />

    <div class="toolbar">
      <button class="check-all" on:click={() => (allChecked ? deselectAllKeys() : selectAllKeys())} title={allChecked ? 'Uncheck all' : 'Check all loaded keys (Ctrl+A)'}>
        <span class="cb" class:on={allChecked} class:mixed={someChecked}>
          {#if allChecked}<Icons name="check" size={10} strokeWidth={3.5} />{:else if someChecked}<Icons name="minus" size={10} strokeWidth={3.5} />{/if}
        </span>
      </button>
      <span class="count">
        {#if $selectedKeys.size > 0}
          <strong>{$selectedKeys.size.toLocaleString()}</strong> of {$keys.length.toLocaleString()}
        {:else}
          {$keys.length.toLocaleString()}{$hasMore ? '+' : ''} keys
        {/if}
      </span>
      <span class="spacer"></span>

      <div class="seg">
        <button class="icon-btn" class:active={viewMode === 'tree'} on:click={() => (viewMode = 'tree')} title="Tree view"><Icons name="tree" size={13} /></button>
        <button class="icon-btn" class:active={viewMode === 'flat'} on:click={() => (viewMode = 'flat')} title="List view"><Icons name="flat" size={13} /></button>
      </div>
      {#if viewMode === 'tree'}
        <select class="delim" bind:value={delimiter} title="Folder delimiter">
          <option value=":">:</option>
          <option value=".">.</option>
          <option value="/">/</option>
          <option value="|">|</option>
          <option value="-">-</option>
          <option value="_">_</option>
        </select>
        <button class="icon-btn" on:click={() => setAllExpanded(expanded.size === 0)} title={expanded.size === 0 ? 'Expand all' : 'Collapse all'}>
          <Icons name={expanded.size === 0 ? 'expand' : 'collapse'} size={12} />
        </button>
      {/if}
      {#if !$activeReadOnly}
        <button class="icon-btn" on:click={openCreate} title="New key (Ctrl+N)"><Icons name="plus" size={14} /></button>
      {/if}
      <button class="icon-btn" on:click={handleRefresh} title="Reload keys (F5)">
        <span class:animate-spin={$isLoading}><Icons name="refresh" size={13} /></span>
      </button>
    </div>

    {#if $selectedKeys.size > 0}
      <div class="batch">
        <button class="link" on:click={invertSelection}>Invert</button>
        <button class="link" on:click={deselectAllKeys}>Clear</button>
        <span class="spacer"></span>
        <button class="btn btn-sm" on:click={() => copyText([...$selectedKeys].join('\n'), `Copied ${$selectedKeys.size} key names`)}>
          <Icons name="copy" size={12} /> Copy
        </button>
        {#if !$activeReadOnly}
          <button class="btn btn-sm btn-danger" on:click={() => askDelete([...$selectedKeys])}>
            <Icons name="trash" size={12} /> Delete {$selectedKeys.size.toLocaleString()}
          </button>
        {/if}
      </div>
    {/if}
  </div>

  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div
    class="list"
    bind:this={listEl}
    bind:clientHeight={viewH}
    on:scroll={() => (scrollTop = listEl.scrollTop)}
    on:keydown={onListKey}
    tabindex="0"
    role="tree"
    aria-label="Keys"
  >
    {#if rows.length === 0}
      <div class="empty">
        {#if $isLoading || $isSearching}
          <span class="animate-spin"><Icons name="refresh" size={16} /></span>
          <span>Scanning…</span>
        {:else if $searchPattern !== '*'}
          <Icons name="search" size={22} />
          <span>No keys match <code>{$searchPattern}</code></span>
          {#if $hasMore}<span class="hint">Not all keys have been scanned yet.</span>{/if}
        {:else}
          <Icons name="database" size={22} />
          <span>This database is empty</span>
          {#if !$activeReadOnly}
            <button class="btn btn-sm" on:click={openCreate}><Icons name="plus" size={12} /> New key</button>
          {/if}
        {/if}
      </div>
    {:else}
      <div class="spacer-box" style="height: {rows.length * ROW_H}px">
        {#each visible as row, i (row.id)}
          {@const top = (start + i) * ROW_H}
          {#if row.kind === 'folder'}
            {@const st = folderState(row.node, selCounts)}
            <!-- svelte-ignore a11y_click_events_have_key_events -->
            <div
              class="row folder"
              class:cursor={cursorId === row.id}
              style="top: {top}px; padding-left: {8 + row.depth * 14}px"
              role="treeitem"
              aria-expanded={row.expanded}
              aria-selected="false"
              tabindex="-1"
              on:click={(e) => onRowClick(e, row)}
              on:contextmenu={(e) => onRowMenu(e, row)}
            >
              <span class="chev"><Icons name={row.expanded ? 'chevron-down' : 'chevron-right'} size={12} /></span>
              <!-- svelte-ignore a11y_click_events_have_key_events -->
              <!-- svelte-ignore a11y_no_static_element_interactions -->
              <span class="cb" class:on={st === 'on'} class:mixed={st === 'mixed'} on:click|stopPropagation={() => toggleFolderCheck(row.node)}>
                {#if st === 'on'}<Icons name="check" size={10} strokeWidth={3.5} />{:else if st === 'mixed'}<Icons name="minus" size={10} strokeWidth={3.5} />{/if}
              </span>
              <span class="fico"><Icons name={row.expanded ? 'folder-open' : 'folder'} size={13} /></span>
              <span class="fname">{row.node.name || '(empty)'}</span>
              <span class="fcount">{row.node.count.toLocaleString()}</span>
              <button class="icon-btn scan" on:click|stopPropagation={() => filterByFolder(row.node.path, delimiter)} title="Scan Redis for {row.node.path}{delimiter}*">
                <Icons name="search" size={11} />
              </button>
            </div>
          {:else}
            {@const checked = $selectedKeys.has(row.key.name)}
            <!-- svelte-ignore a11y_click_events_have_key_events -->
            <div
              class="row key"
              class:selected={$selectedKey === row.key.name}
              class:checked
              class:cursor={cursorId === row.id}
              style="top: {top}px; padding-left: {8 + row.depth * 14 + (viewMode === 'tree' ? 16 : 0)}px"
              role="treeitem"
              aria-selected={$selectedKey === row.key.name}
              tabindex="-1"
              on:click={(e) => onRowClick(e, row)}
              on:contextmenu={(e) => onRowMenu(e, row)}
              title={row.key.name}
            >
              <!-- svelte-ignore a11y_click_events_have_key_events -->
              <!-- svelte-ignore a11y_no_static_element_interactions -->
              <span class="cb" class:on={checked} on:click|stopPropagation={(e) => (e.shiftKey && anchorName ? rangeCheck(row.key.name) : toggleCheck(row.key.name))}>
                {#if checked}<Icons name="check" size={10} strokeWidth={3.5} />{/if}
              </span>
              <span class="type-tag {typeClass(row.key.key_type)}">{typeLabel(row.key.key_type)}</span>
              <span class="kname">{row.label || '(empty)'}</span>
            </div>
          {/if}
        {/each}
      </div>
    {/if}
  </div>

  <div class="foot">
    {#if $isSearching}
      <span class="muted">
        <span class="animate-spin"><Icons name="refresh" size={11} /></span>
        Searching… {($searchProgress?.found ?? 0).toLocaleString()} found
      </span>
    {:else if $searchPattern !== '*'}
      <span class="muted" title={$searchPattern}>Filter <code>{$searchPattern}</code></span>
    {:else}
      <span class="muted">{$hasMore ? 'Partial scan' : 'All keys loaded'}</span>
    {/if}
    <span class="spacer"></span>
    {#if $isSearching}
      <button class="btn btn-sm" on:click={stopSearch} title="Stop scanning (Esc)">Stop</button>
    {:else if $hasMore}
      <button class="btn btn-sm" on:click={() => ($searchPattern !== '*' ? continueSearch() : loadKeys())} disabled={$isLoading || $isSearching} title="Continue SCAN from the current cursor">
        {#if $isLoading}<span class="animate-spin"><Icons name="refresh" size={11} /></span>{/if}
        Load more
      </button>
    {/if}
  </div>
</div>

{#if menu}
  <ContextMenu x={menu.x} y={menu.y} items={menu.items} onClose={() => (menu = null)} />
{/if}

{#if pendingDelete}
  <ConfirmDialog
    title="Delete {pendingDelete.length.toLocaleString()} key{pendingDelete.length === 1 ? '' : 's'}"
    confirmLabel="Delete"
    danger
    onConfirm={doDelete}
    onCancel={() => (pendingDelete = null)}
  >
    <div class="del-list">
      {#each pendingDelete.slice(0, 10) as k}
        <div class="mono truncate">{k}</div>
      {/each}
      {#if pendingDelete.length > 10}
        <div class="text-muted">… and {(pendingDelete.length - 10).toLocaleString()} more</div>
      {/if}
    </div>
    This cannot be undone.
  </ConfirmDialog>
{/if}

{#if showCreate}
  <CreateKeyModal initialName={createPrefix} onClose={() => (showCreate = false)} />
{/if}

<style>
  .kb {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--bg-panel);
  }
  .head {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 10px 10px 6px;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }
  .toolbar { display: flex; align-items: center; gap: 2px; height: 24px; }
  .check-all {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 24px;
    height: 24px;
    border: none;
    background: none;
    cursor: pointer;
  }
  .count { font-size: 11.5px; color: var(--text-muted); margin-left: 2px; white-space: nowrap; }
  .count strong { color: var(--accent-text); font-weight: 600; }
  .spacer { flex: 1; }
  .seg { display: flex; gap: 1px; padding: 1px; border-radius: var(--radius-sm); background: var(--bg-raised); margin-right: 2px; }
  .seg .icon-btn { width: 22px; height: 20px; }
  .delim {
    height: 22px;
    width: 30px;
    padding: 0 4px;
    margin-right: 2px;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: 12px;
    text-align: center;
    cursor: pointer;
    appearance: none;
  }

  .batch {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 4px 6px;
    background: var(--accent-weak);
    border-radius: var(--radius-md);
  }
  .link {
    border: none;
    background: none;
    color: var(--accent-text);
    font-size: 11.5px;
    cursor: pointer;
    padding: 0 2px;
  }
  .link:hover { text-decoration: underline; }

  .list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overflow-x: hidden;
    outline: none;
    position: relative;
  }
  .spacer-box { position: relative; width: 100%; }
  .row {
    position: absolute;
    left: 0;
    right: 0;
    height: 26px;
    display: flex;
    align-items: center;
    gap: 6px;
    padding-right: 8px;
    cursor: pointer;
    white-space: nowrap;
  }
  .row:hover { background: var(--bg-hover); }
  .row.checked { background: rgba(76, 141, 255, 0.06); }
  .row.selected { background: var(--bg-selected); }
  .list:focus .row.cursor { box-shadow: inset 0 0 0 1px var(--border-focus); }
  .row.key.selected::before {
    content: '';
    position: absolute;
    left: 0;
    top: 0;
    bottom: 0;
    width: 2px;
    background: var(--accent);
  }

  .chev { display: inline-flex; color: var(--text-muted); width: 12px; }
  .fico { display: inline-flex; color: #c9a45c; }
  .fname { font-size: 12.5px; color: var(--text-primary); overflow: hidden; text-overflow: ellipsis; min-width: 0; flex: 1; }
  .fcount {
    font-size: 10.5px;
    color: var(--text-muted);
    font-variant-numeric: tabular-nums;
  }
  .scan { width: 20px; height: 20px; opacity: 0; }
  .row:hover .scan { opacity: 1; }

  .kname {
    font-family: var(--font-mono);
    font-size: 12px;
    overflow: hidden;
    text-overflow: ellipsis;
    min-width: 0;
    flex: 1;
    color: var(--text-primary);
  }
  .row .cb { width: 13px; height: 13px; opacity: 0.55; }
  .row:hover .cb, .row .cb.on, .row .cb.mixed { opacity: 1; }

  .empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
    padding: 48px 16px;
    color: var(--text-muted);
    font-size: 12px;
    text-align: center;
  }
  .empty .hint { font-size: 11px; color: var(--text-faint); }
  code {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-secondary);
    background: var(--bg-raised);
    padding: 0 4px;
    border-radius: 3px;
  }

  .foot {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 32px;
    padding: 0 8px 0 10px;
    border-top: 1px solid var(--border);
    font-size: 11px;
    flex-shrink: 0;
  }
  .muted { color: var(--text-muted); display: inline-flex; align-items: center; gap: 5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

  .del-list {
    max-height: 180px;
    overflow: auto;
    margin-bottom: 10px;
    padding: 6px 8px;
    background: var(--bg-input);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    color: var(--text-primary);
  }
  .del-list :global(.mono) { font-size: 11.5px; line-height: 1.7; }
</style>
