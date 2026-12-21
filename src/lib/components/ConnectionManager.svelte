<script lang="ts">
  import { onMount, tick } from 'svelte';
  import {
    savedConnections,
    connectionTabs,
    activeConnectionId,
    connectingIds,
    saveConnectionWithSecret,
    removeConnection,
    duplicateConnection,
    connectSaved,
    reconnectSaved,
    testConnection,
    generateId,
    getSaved,
    isTauriEnvironment,
  } from '$lib/stores/redis';
  import { notifySuccess, errorText } from '$lib/stores/toast';
  import { CONN_COLORS, connColor, colorVar, hostLabel } from '$lib/connColors';
  import type { ConnColor, SavedConnection } from '$lib/types';
  import Icons from './Icons.svelte';
  import ConfirmDialog from './ConfirmDialog.svelte';

  /** 'new' opens an empty form; null selects the first saved connection. */
  export let initialId: string | null = null;
  export let variant: 'page' | 'modal' = 'page';
  export let onConnected: () => void = () => {};
  export let onClose: () => void = () => {};

  const isTauri = isTauriEnvironment();

  let query = '';
  let selectedId: string = 'new';

  // form
  let name = '';
  let url = '';
  let username = '';
  /** Newly typed password; empty = keep whatever is stored. */
  let password = '';
  /** User asked to remove the stored password. */
  let pwCleared = false;
  let color: ConnColor = 'none';
  let showPassword = false;
  let original = '';

  let testState: { kind: 'idle' | 'testing' | 'ok' | 'fail'; text?: string } = { kind: 'idle' };
  let formError = '';
  let busy = false;
  let confirmDelete = false;
  let pendingSelect: string | null = null;
  let nameInput: HTMLInputElement;
  let hostInput: HTMLInputElement;

  const snapshot = () => JSON.stringify({ name: name.trim(), url: url.trim(), username, password, pwCleared, color });

  $: dirty = snapshot() !== original;
  $: isNew = selectedId === 'new';
  $: isOpen = !isNew && $connectionTabs.some((t) => t.id === selectedId);
  $: isActive = isOpen && $activeConnectionId === selectedId;
  $: savedEntry = isNew ? undefined : $savedConnections.find((c) => c.id === selectedId);
  $: hasStoredPw = !!(savedEntry?.hasPassword || savedEntry?.password) && !pwCleared;
  $: needsReconnect =
    isOpen &&
    !!savedEntry &&
    (savedEntry.url.trim() !== url.trim() || (savedEntry.username || '') !== username.trim() || password !== '' || pwCleared);
  $: isConnecting = !isNew && $connectingIds.has(selectedId);
  $: hosts = url.split(',').map((s) => s.trim()).filter(Boolean);

  $: q = query.trim().toLowerCase();
  $: filtered = q
    ? $savedConnections.filter((c) => c.name.toLowerCase().includes(q) || c.url.toLowerCase().includes(q))
    : $savedConnections;

  $: primaryLabel = isOpen
    ? needsReconnect
      ? 'Save & Reconnect'
      : dirty
        ? 'Save'
        : isActive
          ? 'Opened'
          : 'Open'
    : dirty && !isNew
      ? 'Save & Connect'
      : 'Connect';

  onMount(() => {
    const list = $savedConnections;
    if (initialId && initialId !== 'new' && list.some((c) => c.id === initialId)) load(initialId);
    else if (initialId === 'new' || list.length === 0) load('new');
    else load(list[0].id);
  });

  async function load(id: string) {
    selectedId = id;
    formError = '';
    testState = { kind: 'idle' };
    showPassword = false;
    const c = id === 'new' ? null : getSaved(id);
    name = c?.name ?? '';
    url = c?.url ?? (id === 'new' ? '127.0.0.1:6379' : '');
    username = c?.username ?? '';
    password = '';
    pwCleared = false;
    color = c?.color ?? (c ? connColor(c) : 'none');
    original = snapshot();
    await tick();
    if (id === 'new') nameInput?.focus();
  }

  /** Close, asking first when the form has unsaved edits. */
  export function requestClose() {
    if (dirty && url.trim()) pendingSelect = CLOSE;
    else onClose();
  }

  const CLOSE = '__close__';

  function select(id: string) {
    if (id === selectedId) return;
    if (dirty) pendingSelect = id;
    else load(id);
  }

  /** Accepts pasted URIs like redis://user:pass@host:6379 and splits them into fields. */
  function normalizeHost() {
    const m = url.trim().match(/^redis:\/\/(?:([^:@/]*)(?::([^@/]*))?@)?([^/?#]+)\/?$/);
    if (m) {
      if (m[1]) username = decodeURIComponent(m[1]);
      if (m[2]) {
        password = decodeURIComponent(m[2]);
        pwCleared = false;
      }
      url = m[3];
    }
    url = url
      .split(/[,\s]+/)
      .map((s) => s.trim())
      .filter(Boolean)
      .join(',');
  }

  function buildConn(): SavedConnection | null {
    normalizeHost();
    formError = '';
    if (!url.trim()) {
      formError = 'Host is required';
      hostInput?.focus();
      return null;
    }
    const id = isNew ? generateId() : selectedId;
    const prev = isNew ? undefined : getSaved(id);
    return {
      ...(prev ?? {}),
      id,
      name: name.trim() || hosts[0] || 'Redis',
      url: url.trim(),
      username: username.trim() || undefined,
      color,
    };
  }

  async function save(silent = false): Promise<SavedConnection | null> {
    const conn = buildConn();
    if (!conn) return null;
    const secret = password !== '' ? password : pwCleared ? '' : undefined;
    try {
      await saveConnectionWithSecret(conn, secret);
    } catch (e) {
      formError = errorText(e);
      return null;
    }
    selectedId = conn.id;
    name = conn.name;
    password = '';
    pwCleared = false;
    showPassword = false;
    original = snapshot();
    if (!silent) notifySuccess(`Saved “${conn.name}”`);
    return getSaved(conn.id) ?? conn;
  }

  async function primary() {
    if (busy) return;
    const reconnect = needsReconnect;
    const wasOpen = isOpen;
    const conn = await save(true);
    if (!conn) return;
    busy = true;
    formError = '';
    try {
      if (wasOpen && reconnect) {
        await reconnectSaved(conn);
        notifySuccess(`Reconnected “${conn.name}”`);
      } else {
        await connectSaved(conn);
      }
      onConnected();
    } catch (e) {
      formError = errorText(e);
    } finally {
      busy = false;
    }
  }

  async function connectFromList(c: SavedConnection) {
    if (dirty && c.id === selectedId) return primary();
    try {
      await connectSaved(c);
      onConnected();
    } catch (e) {
      if (c.id !== selectedId) await load(c.id);
      formError = errorText(e);
    }
  }

  async function runTest() {
    normalizeHost();
    if (!url.trim()) {
      formError = 'Host is required';
      return;
    }
    testState = { kind: 'testing' };
    formError = '';
    try {
      const ms = await testConnection(
        url.trim(),
        username.trim(),
        password || undefined,
        !password && hasStoredPw ? selectedId : undefined
      );
      testState = { kind: 'ok', text: `Connected · ${ms} ms` };
    } catch (e) {
      testState = { kind: 'fail', text: errorText(e) };
    }
  }

  async function doDelete() {
    const id = selectedId;
    const nm = name;
    confirmDelete = false;
    await removeConnection(id);
    notifySuccess(`Deleted “${nm}”`);
    const list = $savedConnections;
    original = '';
    await load(list[0]?.id ?? 'new');
  }

  async function doDuplicate() {
    const copy = await duplicateConnection(selectedId);
    if (copy) load(copy.id);
  }

  function newConnection() {
    select('new');
  }

  function onKey(e: KeyboardEvent) {
    const mod = e.ctrlKey || e.metaKey;
    if (mod && e.key.toLowerCase() === 's') {
      e.preventDefault();
      if (dirty) save();
    } else if (mod && e.key === 'Enter') {
      e.preventDefault();
      primary();
    } else if (mod && e.key.toLowerCase() === 'n' && variant === 'page') {
      e.preventDefault();
      newConnection();
    }
  }
</script>

<svelte:window on:keydown={onKey} />

<div class="cm" class:page={variant === 'page'}>
  <!-- ─── List column ─────────────────────────────── -->
  <aside class="list-col">
    {#if variant === 'page'}
      <div class="brand">
        <img src="/favicon.png" alt="" class="logo" />
        <div>
          <div class="brand-name">Redis Manager</div>
          <div class="brand-sub">Saved connections</div>
        </div>
      </div>
    {/if}

    <div class="list-tools">
      <div class="search">
        <Icons name="search" size={12} />
        <input class="search-input" bind:value={query} placeholder="Filter connections…" spellcheck="false" />
        {#if query}
          <button class="icon-btn tiny" on:click={() => (query = '')} title="Clear"><Icons name="close" size={11} /></button>
        {/if}
      </div>
      <button class="icon-btn" on:click={newConnection} title="New connection (Ctrl+N)"><Icons name="plus" size={14} /></button>
    </div>

    <div class="list">
      {#if isNew}
        <div class="item selected new-item">
          <span class="dot" style="background: {colorVar(color)}"></span>
          <div class="item-text">
            <span class="item-name">{name.trim() || 'New connection'}</span>
            <span class="item-host">{hostLabel(url) || 'not saved yet'}</span>
          </div>
        </div>
      {/if}

      {#each filtered as c (c.id)}
        {@const open = $connectionTabs.some((t) => t.id === c.id)}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div
          class="item"
          class:selected={c.id === selectedId}
          on:click={() => select(c.id)}
          on:dblclick={() => connectFromList(c)}
          title="Double-click to connect"
        >
          <span class="dot" style="background: {colorVar(c.id === selectedId ? color : connColor(c))}"></span>
          <div class="item-text">
            <span class="item-name">{c.id === selectedId && name.trim() ? name.trim() : c.name}</span>
            <span class="item-host">{hostLabel(c.url)}</span>
          </div>
          {#if $connectingIds.has(c.id)}
            <span class="animate-spin state"><Icons name="refresh" size={12} /></span>
          {:else if open}
            <span class="live" title="Connected"></span>
          {:else}
            <button class="icon-btn quick" on:click|stopPropagation={() => connectFromList(c)} title="Connect">
              <Icons name="play" size={10} />
            </button>
          {/if}
        </div>
      {/each}

      {#if $savedConnections.length === 0 && !isNew}
        <div class="list-empty">No saved connections</div>
      {:else if q && filtered.length === 0}
        <div class="list-empty">No match for “{query}”</div>
      {/if}
    </div>

    <div class="list-foot">{$savedConnections.length} saved</div>
  </aside>

  <!-- ─── Form column ─────────────────────────────── -->
  <section class="form-col">
    <div class="form-head">
      <div class="form-title">
        <h2>{isNew ? 'New connection' : 'Edit connection'}</h2>
        {#if isOpen}
          <span class="pill ok">{isActive ? 'Active' : 'Connected'}</span>
        {/if}
        {#if dirty && !isNew}
          <span class="pill">Unsaved</span>
        {/if}
      </div>
      {#if variant === 'modal'}
        <button class="icon-btn" on:click={requestClose} title="Close (Esc)"><Icons name="close" size={14} /></button>
      {/if}
    </div>

    <div class="form-body">
      {#if !isTauri}
        <div class="notice warn">
          <Icons name="alert" size={14} />
          <span>Web preview: the browser cannot open Redis sockets. Run <code>npm run dev:app</code> to use the desktop app.</span>
        </div>
      {/if}

      <div class="field">
        <label class="field-label" for="cm-name">Name</label>
        <input id="cm-name" class="input" bind:this={nameInput} bind:value={name} placeholder="e.g. Orders — PROD" spellcheck="false" />
      </div>

      <div class="field">
        <label class="field-label" for="cm-host">
          Host
          <span class="mode-hint">
            {#if hosts.length > 1}
              Cluster · {hosts.length} seed nodes
            {:else}
              Standalone (cluster auto-detected)
            {/if}
          </span>
        </label>
        <input
          id="cm-host"
          class="input input-mono"
          bind:this={hostInput}
          bind:value={url}
          on:blur={normalizeHost}
          placeholder="127.0.0.1:6379  or  node1:7000,node2:7001"
          spellcheck="false"
        />
        <span class="field-hint">Separate several nodes with commas. A full <code>redis://user:pass@host:port</code> URI is split automatically.</span>
      </div>

      <div class="row-2">
        <div class="field">
          <label class="field-label" for="cm-user">Username <span class="opt">optional · ACL</span></label>
          <input id="cm-user" class="input" bind:value={username} placeholder="default" spellcheck="false" autocomplete="off" />
        </div>
        <div class="field">
          <label class="field-label" for="cm-pass">
            Password
            {#if hasStoredPw && !password}
              <span class="opt keychain" title="Stored encrypted in the operating system's credential store"><Icons name="key" size={10} /> in system keychain</span>
            {/if}
          </label>
          <div class="pw">
            {#if showPassword}
              <input id="cm-pass" class="input input-mono" type="text" bind:value={password} placeholder={hasStoredPw ? 'Unchanged' : 'none'} autocomplete="off" spellcheck="false" on:input={() => (pwCleared = false)} />
            {:else}
              <input id="cm-pass" class="input input-mono" type="password" bind:value={password} placeholder={hasStoredPw ? '••••••••  (unchanged)' : 'none'} autocomplete="off" on:input={() => (pwCleared = false)} />
            {/if}
            {#if password}
              <button class="icon-btn pw-toggle" type="button" on:click={() => (showPassword = !showPassword)} title={showPassword ? 'Hide' : 'Show'}>
                <Icons name={showPassword ? 'eye-off' : 'eye'} size={13} />
              </button>
            {:else if hasStoredPw}
              <button class="icon-btn pw-toggle" type="button" on:click={() => (pwCleared = true)} title="Remove stored password">
                <Icons name="close" size={12} />
              </button>
            {/if}
          </div>
          {#if pwCleared}<span class="field-hint">The stored password will be removed when you save.</span>{/if}
        </div>
      </div>

      <div class="field">
        <span class="field-label">Colour tag</span>
        <div class="swatches">
          {#each CONN_COLORS as c}
            <button
              type="button"
              class="swatch"
              class:on={color === c.id}
              class:none={c.id === 'none'}
              style="--c: {colorVar(c.id)}"
              title={c.label}
              on:click={() => (color = c.id)}
            >
              {#if color === c.id}<Icons name="check" size={11} strokeWidth={3} />{/if}
            </button>
          {/each}
        </div>
        <span class="field-hint">Shown next to the connection and in the status bar so you always know which server you're on.</span>
      </div>

      {#if needsReconnect}
        <div class="notice info">
          <Icons name="info" size={14} />
          <span>Host or credentials changed. <strong>Save & Reconnect</strong> re-opens this connection with the new settings.</span>
        </div>
      {/if}

      {#if testState.kind === 'ok'}
        <div class="notice ok"><Icons name="check" size={14} /><span>{testState.text}</span></div>
      {:else if testState.kind === 'fail'}
        <div class="notice err"><Icons name="alert" size={14} /><span class="selectable">{testState.text}</span></div>
      {/if}
      {#if formError}
        <div class="notice err"><Icons name="alert" size={14} /><span class="selectable">{formError}</span></div>
      {/if}
    </div>

    <div class="form-foot">
      <div class="left">
        {#if !isNew}
          <button class="btn btn-ghost btn-sm" on:click={() => (confirmDelete = true)} title="Delete connection">
            <Icons name="trash" size={13} /> Delete
          </button>
          <button class="btn btn-ghost btn-sm" on:click={doDuplicate} title="Duplicate">
            <Icons name="duplicate" size={13} /> Duplicate
          </button>
        {/if}
      </div>
      <div class="right">
        <button class="btn" on:click={runTest} disabled={testState.kind === 'testing' || !url.trim()}>
          {#if testState.kind === 'testing'}
            <span class="animate-spin"><Icons name="refresh" size={13} /></span> Testing…
          {:else}
            Test
          {/if}
        </button>
        <button class="btn" on:click={() => save()} disabled={!dirty || !url.trim()} title="Save (Ctrl+S)">Save</button>
        <button
          class="btn btn-primary"
          on:click={primary}
          disabled={busy || isConnecting || !url.trim() || (isActive && !dirty)}
          title="Ctrl+Enter"
        >
          {#if busy || isConnecting}
            <span class="animate-spin"><Icons name="refresh" size={13} /></span> Connecting…
          {:else}
            {primaryLabel}
          {/if}
        </button>
      </div>
    </div>
  </section>
</div>

{#if confirmDelete}
  <ConfirmDialog title="Delete connection" confirmLabel="Delete" danger onConfirm={doDelete} onCancel={() => (confirmDelete = false)}>
    Delete saved connection <strong>{name || url}</strong>?
    {#if isOpen}It is currently open and will be disconnected.{/if}
  </ConfirmDialog>
{/if}

{#if pendingSelect}
  <ConfirmDialog
    title="Discard changes?"
    confirmLabel="Discard"
    danger
    onConfirm={() => {
      const id = pendingSelect;
      pendingSelect = null;
      if (id === CLOSE) onClose();
      else if (id) load(id);
    }}
    onCancel={() => (pendingSelect = null)}
  >
    You have unsaved changes to <strong>{name || 'this connection'}</strong>.
  </ConfirmDialog>
{/if}

<style>
  .cm {
    display: grid;
    grid-template-columns: 260px 1fr;
    height: 100%;
    min-height: 0;
    background: var(--bg-panel);
  }

  /* list column */
  .list-col {
    display: flex;
    flex-direction: column;
    min-height: 0;
    border-right: 1px solid var(--border);
    background: var(--bg-app);
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 16px 14px 12px;
  }
  .logo { width: 28px; height: 28px; border-radius: 6px; }
  .brand-name { font-size: 13.5px; font-weight: 600; }
  .brand-sub { font-size: 11px; color: var(--text-muted); }

  .list-tools {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 10px 10px 8px;
  }
  .search {
    flex: 1;
    display: flex;
    align-items: center;
    gap: 6px;
    height: 28px;
    padding: 0 6px 0 9px;
    background: var(--bg-input);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-md);
    color: var(--text-muted);
  }
  .search:focus-within { border-color: var(--border-focus); }
  .search-input {
    flex: 1;
    min-width: 0;
    border: none;
    background: none;
    outline: none;
    color: var(--text-primary);
    font-size: 12px;
  }
  .search-input::placeholder { color: var(--text-faint); }
  .icon-btn.tiny { width: 18px; height: 18px; }

  .list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 2px 6px 6px;
  }
  .item {
    display: flex;
    align-items: center;
    gap: 9px;
    padding: 6px 8px;
    border-radius: var(--radius-md);
    cursor: pointer;
    position: relative;
  }
  .item:hover { background: var(--bg-hover); }
  .item.selected { background: var(--bg-selected); }
  .new-item { cursor: default; border: 1px dashed var(--border-strong); margin-bottom: 2px; }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex-shrink: 0;
  }
  .item-text { flex: 1; min-width: 0; display: flex; flex-direction: column; }
  .item-name { font-size: 12.5px; font-weight: 500; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .item-host {
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .live {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--success);
    flex-shrink: 0;
    margin-right: 6px;
  }
  .state { color: var(--text-muted); margin-right: 4px; }
  .quick { opacity: 0; width: 22px; height: 22px; }
  .item:hover .quick { opacity: 1; }
  .quick:hover { color: var(--success) !important; }
  .list-empty { padding: 16px 8px; text-align: center; font-size: 12px; color: var(--text-muted); }
  .list-foot {
    padding: 8px 14px;
    border-top: 1px solid var(--border);
    font-size: 11px;
    color: var(--text-muted);
  }

  /* form column */
  .form-col {
    display: flex;
    flex-direction: column;
    min-height: 0;
    min-width: 0;
  }
  .form-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 14px 14px 10px 22px;
  }
  .form-title { display: flex; align-items: center; gap: 8px; }
  .form-title h2 { font-size: 15px; font-weight: 600; }
  .pill {
    font-size: 10.5px;
    padding: 1px 7px;
    border-radius: 999px;
    background: var(--bg-active);
    color: var(--text-secondary);
  }
  .pill.ok { background: var(--success-weak); color: var(--success); }

  .form-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 6px 22px 16px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .row-2 { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; }
  .mode-hint { margin-left: auto; font-weight: 400; color: var(--text-muted); font-size: 11px; }
  .opt { font-weight: 400; color: var(--text-faint); }
  .keychain { margin-left: auto; display: inline-flex; align-items: center; gap: 4px; color: var(--success); font-size: 10.5px; }
  .field-hint code, .notice code {
    font-family: var(--font-mono);
    font-size: 10.5px;
    background: var(--bg-active);
    padding: 0 4px;
    border-radius: 3px;
  }

  .pw { position: relative; }
  .pw .input { padding-right: 32px; }
  .pw-toggle { position: absolute; right: 3px; top: 3px; }

  .swatches { display: flex; gap: 8px; }
  .swatch {
    width: 22px;
    height: 22px;
    border-radius: 50%;
    border: 2px solid transparent;
    background: var(--c);
    color: #fff;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.3) inset;
  }
  .swatch.none { background: transparent; border: 2px dashed var(--border-strong); color: var(--text-secondary); }
  .swatch.on { outline: 2px solid var(--text-primary); outline-offset: 2px; }

  .notice {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    padding: 8px 10px;
    border-radius: var(--radius-md);
    font-size: 12px;
    line-height: 1.45;
    word-break: break-word;
  }
  .notice :global(svg) { margin-top: 1px; }
  .notice.ok { background: var(--success-weak); color: var(--success); }
  .notice.err { background: var(--error-weak); color: #f08a83; }
  .notice.warn { background: var(--warning-weak); color: var(--warning); }
  .notice.info { background: var(--accent-weak); color: var(--accent-text); }

  .form-foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 12px 22px;
    border-top: 1px solid var(--border);
  }
  .form-foot .left, .form-foot .right { display: flex; gap: 6px; }

  /* full-page welcome variant */
  .cm.page {
    width: min(920px, calc(100vw - 48px));
    height: min(600px, calc(100vh - 48px));
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-xl);
    overflow: hidden;
    box-shadow: var(--shadow-lg);
  }
</style>
