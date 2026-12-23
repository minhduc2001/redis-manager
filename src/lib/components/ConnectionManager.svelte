<script lang="ts">
  import { onMount, tick } from 'svelte';
  import {
    savedConnections,
    connectionTabs,
    activeConnectionId,
    connectingIds,
    saveConnectionWithSecret,
    setConnectionReadOnly,
    removeConnection,
    duplicateConnection,
    connectSaved,
    reconnectSaved,
    testConnection,
    connectOptions,
    forgetSshHostKey,
    generateId,
    getSaved,
    isTauriEnvironment,
  } from '$lib/stores/redis';
  import { notifySuccess, notifyError, errorText } from '$lib/stores/toast';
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

  type Section = 'general' | 'tls' | 'ssh' | 'advanced';
  const SECTIONS: { id: Section; label: string }[] = [
    { id: 'general', label: 'General' },
    { id: 'tls', label: 'TLS' },
    { id: 'ssh', label: 'SSH tunnel' },
    { id: 'advanced', label: 'Advanced' },
  ];

  let query = '';
  let selectedId: string = 'new';
  let section: Section = 'general';

  // form — general
  let name = '';
  let url = '';
  let username = '';
  /** Newly typed password; empty = keep whatever is stored. */
  let password = '';
  /** User asked to remove the stored password. */
  let pwCleared = false;
  let color: ConnColor = 'none';
  let showPassword = false;
  let connType: 'direct' | 'sentinel' = 'direct';
  let masterName = '';
  // TLS
  let tlsEnabled = false;
  let tlsSkipVerify = false;
  let caFile = '';
  let certFile = '';
  let keyFile = '';
  // SSH
  let sshEnabled = false;
  let sshHost = '';
  let sshPort = '22';
  let sshUser = '';
  let sshAuth: 'password' | 'key' = 'password';
  let sshKeyPath = '';
  /** Newly typed SSH password / key passphrase (keychain `<id>__ssh`). */
  let sshSecret = '';
  let sshSecretCleared = false;
  // Advanced
  let db = '0';
  let readOnly = false;
  /** Read-only was set by hand: stop guessing it from colour / name. */
  let readOnlyTouched = false;
  let sentinelUser = '';
  let sentinelPw = '';
  let sentinelPwCleared = false;

  let original = '';

  let testState: { kind: 'idle' | 'testing' | 'ok' | 'fail'; text?: string } = { kind: 'idle' };
  let formError = '';
  /** Set by the first save / test / connect: only then are invalid sections flagged. */
  let attempted = false;
  /** Save / connect in progress: a second click must not start another one. */
  let busy = false;
  let saving = false;
  /** Bumped on every test and on switching connection: drops stale test results. */
  let testSeq = 0;
  let confirmDelete = false;
  let pendingSelect: string | null = null;
  /** Connect this one after the user agreed to discard the current edits. */
  let pendingConnect: SavedConnection | null = null;
  let nameInput: HTMLInputElement;
  let hostInput: HTMLInputElement;

  const snapshot = () =>
    JSON.stringify({
      name: name.trim(), url: url.trim(), username, password, pwCleared, color,
      connType, masterName: masterName.trim(),
      tlsEnabled, tlsSkipVerify, caFile: caFile.trim(), certFile: certFile.trim(), keyFile: keyFile.trim(),
      sshEnabled, sshHost: sshHost.trim(), sshPort: String(sshPort).trim(), sshUser: sshUser.trim(), sshAuth,
      sshKeyPath: sshKeyPath.trim(), sshSecret, sshSecretCleared,
      db: String(db).trim(), readOnly, sentinelUser: sentinelUser.trim(), sentinelPw, sentinelPwCleared,
    });

  // Every form field, listed so that `$:` statements calling snapshot() / formConn()
  // re-run on each edit (Svelte only tracks variables named in the statement itself).
  $: formState = [
    name, url, username, password, pwCleared, color, connType, masterName,
    tlsEnabled, tlsSkipVerify, caFile, certFile, keyFile,
    sshEnabled, sshHost, sshPort, sshUser, sshAuth, sshKeyPath, sshSecret, sshSecretCleared,
    db, readOnly, sentinelUser, sentinelPw, sentinelPwCleared,
  ];
  /** Names its arguments as dependencies of a `$:` statement. */
  const track = (..._deps: unknown[]) => true;
  $: dirty = track(formState) && snapshot() !== original;
  $: isNew = selectedId === 'new';
  $: isOpen = !isNew && $connectionTabs.some((t) => t.id === selectedId);
  $: isActive = isOpen && $activeConnectionId === selectedId;
  $: savedEntry = isNew ? undefined : $savedConnections.find((c) => c.id === selectedId);
  $: hasStoredPw = !!(savedEntry?.hasPassword || savedEntry?.password) && !pwCleared;
  $: hasStoredSsh = !!savedEntry?.ssh?.hasSecret && !sshSecretCleared;
  $: hasStoredSentinelPw = !!savedEntry?.sentinel?.hasPassword && !sentinelPwCleared;
  /** Server identity a saved secret is bound to (the backend's binding, roughly). */
  const serverKey = (c: SavedConnection) =>
    JSON.stringify([
      c.url.split(',').map((h) => h.trim().toLowerCase()).filter(Boolean).sort(),
      c.username || '',
      c.tls?.enabled || /^rediss:\/\//i.test(c.url.trim()) ? (c.tls?.skipVerify ? 'insecure' : 'tls') : '',
      c.ssh?.enabled ? [c.ssh.host.trim().toLowerCase(), c.ssh.port || 22, c.ssh.username.trim()] : '',
      c.sentinel?.enabled ? [c.sentinel.masterName.trim(), c.sentinel.username || ''] : '',
    ]);
  /** Saved secrets that are kept (not re-typed) while the server they belong to changes. */
  $: movesSecrets =
    track(formState) &&
    !!savedEntry &&
    serverKey(formConn()) !== serverKey(savedEntry) &&
    ((hasStoredPw && !password) || (sshEnabled && hasStoredSsh && !sshSecret) || (isSentinel && hasStoredSentinelPw && !sentinelPw));
  $: isConnecting = !isNew && $connectingIds.has(selectedId);
  $: hosts = url.split(',').map((s) => s.trim()).filter(Boolean);
  $: isSentinel = connType === 'sentinel';
  $: clusterLike = !isSentinel && hosts.length > 1;
  $: dbNum = Number(String(db).trim() || '0');
  $: dbValid = Number.isInteger(dbNum) && dbNum >= 0 && dbNum <= 9999;

  // New connections tagged red or named like production start in safe mode.
  $: looksProd = color === 'red' || (color === 'none' && connColor({ name }) === 'red');
  $: if (isNew && !readOnlyTouched) readOnly = looksProd;

  /** Options that need a reconnect when changed (read-only is applied live). */
  const optionsKey = (c: SavedConnection | undefined) => {
    if (!c) return '';
    const { readOnly: _ro, ...rest } = connectOptions(c);
    return JSON.stringify(rest);
  };
  $: formOptionsKey = track(formState) && optionsKey(formConn());
  $: needsReconnect =
    isOpen &&
    !!savedEntry &&
    (savedEntry.url.trim() !== url.trim() ||
      (savedEntry.username || '') !== username.trim() ||
      password !== '' ||
      pwCleared ||
      sshSecret !== '' ||
      sentinelPw !== '' ||
      optionsKey(savedEntry) !== formOptionsKey);

  // Section indicators: a dot when something is configured there.
  $: marks = {
    general: false,
    tls: tlsEnabled,
    ssh: sshEnabled,
    advanced: (dbValid && dbNum !== 0) || readOnly || (isSentinel && (!!sentinelUser.trim() || hasStoredSentinelPw || !!sentinelPw)),
  } as Record<Section, boolean>;
  // Which sections hold an invalid field (shown in red after a first attempt).
  $: invalid = (attempted ? {
    general: isSentinel && !masterName.trim(),
    tls: tlsEnabled && !!certFile.trim() !== !!keyFile.trim(),
    ssh: sshEnabled && (!sshHost.trim() || !sshUser.trim() || (sshAuth === 'key' && !sshKeyPath.trim())),
    advanced: !dbValid,
  } : {}) as Record<Section, boolean>;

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
    attempted = false;
    testSeq++;
    testState = { kind: 'idle' };
    showPassword = false;
    section = 'general';
    const c = id === 'new' ? null : getSaved(id);
    name = c?.name ?? '';
    url = c?.url ?? (id === 'new' ? '127.0.0.1:6379' : '');
    username = c?.username ?? '';
    password = '';
    pwCleared = false;
    color = c?.color ?? (c ? connColor(c) : 'none');
    connType = c?.sentinel?.enabled ? 'sentinel' : 'direct';
    masterName = c?.sentinel?.masterName ?? '';
    sentinelUser = c?.sentinel?.username ?? '';
    sentinelPw = '';
    sentinelPwCleared = false;
    tlsEnabled = !!c?.tls?.enabled || /^rediss:\/\//.test(c?.url ?? '');
    tlsSkipVerify = !!c?.tls?.skipVerify;
    caFile = c?.tls?.caFile ?? '';
    certFile = c?.tls?.certFile ?? '';
    keyFile = c?.tls?.keyFile ?? '';
    sshEnabled = !!c?.ssh?.enabled;
    sshHost = c?.ssh?.host ?? '';
    sshPort = String(c?.ssh?.port ?? 22);
    sshUser = c?.ssh?.username ?? '';
    sshAuth = c?.ssh?.authMethod ?? 'password';
    sshKeyPath = c?.ssh?.privateKeyPath ?? '';
    sshSecret = '';
    sshSecretCleared = false;
    db = String(c?.db ?? 0);
    readOnly = !!c?.readOnly;
    readOnlyTouched = !!c;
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

  /** Accepts pasted URIs like redis[s]://user:pass@host:6379/2 and splits them into fields. */
  function normalizeHost() {
    const m = url.trim().match(/^(rediss?):\/\/(?:([^:@/]*)(?::([^@/]*))?@)?([^/?#]+)(?:\/(\d+))?\/?$/);
    if (m) {
      if (m[1] === 'rediss') tlsEnabled = true;
      if (m[2]) username = decodeURIComponent(m[2]);
      if (m[3]) {
        password = decodeURIComponent(m[3]);
        pwCleared = false;
      }
      if (m[5]) db = m[5];
      url = m[4];
    }
    url = url
      .split(/[,\s]+/)
      .map((s) => s.trim())
      .filter(Boolean)
      .join(',');
  }

  function setReadOnly(on: boolean) {
    readOnly = on;
    readOnlyTouched = true;
  }

  /** The connection as currently described by the form (non-secret fields only). */
  function formConn(): SavedConnection {
    const id = selectedId === 'new' ? '' : selectedId;
    const prev = id ? getSaved(id) : undefined;
    // Computed here, not from `$:` values, so the result is never one edit behind.
    const hs = url.split(',').map((s) => s.trim()).filter(Boolean);
    const n = Number(String(db).trim() || '0');
    const dbOk = Number.isInteger(n) && n >= 0 && n <= 9999;
    const sentinel = connType === 'sentinel';
    return {
      ...(prev ?? {}),
      id,
      name: name.trim() || hs[0] || 'Redis',
      url: url.trim(),
      username: username.trim() || undefined,
      color,
      readOnly,
      db: dbOk && (sentinel || hs.length <= 1) ? n : 0,
      tls: {
        enabled: tlsEnabled,
        skipVerify: tlsSkipVerify || undefined,
        caFile: caFile.trim() || undefined,
        certFile: certFile.trim() || undefined,
        keyFile: keyFile.trim() || undefined,
      },
      ssh: {
        enabled: sshEnabled,
        host: sshHost.trim(),
        port: Number(String(sshPort).trim()) || 22,
        username: sshUser.trim(),
        authMethod: sshAuth,
        privateKeyPath: sshKeyPath.trim() || undefined,
        hasSecret: prev?.ssh?.hasSecret,
      },
      sentinel: {
        enabled: sentinel,
        masterName: masterName.trim(),
        username: sentinelUser.trim() || undefined,
        hasPassword: prev?.sentinel?.hasPassword,
      },
    };
  }

  /** Validates the form; jumps to the section with the first problem. */
  function validate(): boolean {
    normalizeHost();
    formError = '';
    attempted = true;
    const fail = (s: Section, msg: string) => {
      section = s;
      formError = msg;
      return false;
    };
    if (!url.trim()) {
      section = 'general';
      formError = isSentinel ? 'Enter at least one sentinel address' : 'Host is required';
      tick().then(() => hostInput?.focus());
      return false;
    }
    if (isSentinel && !masterName.trim()) return fail('general', 'Sentinel master name is required');
    if (tlsEnabled && !!certFile.trim() !== !!keyFile.trim())
      return fail('tls', 'Mutual TLS needs both a client certificate and a private key');
    if (sshEnabled && (!sshHost.trim() || !sshUser.trim())) return fail('ssh', 'SSH host and user are required');
    if (sshEnabled && sshAuth === 'key' && !sshKeyPath.trim()) return fail('ssh', 'Choose the SSH private key file');
    if (sshEnabled && !isSentinel && hosts.length > 1)
      return fail('ssh', 'An SSH tunnel reaches a single node: Redis Cluster over SSH is not supported');
    if (!dbValid) return fail('advanced', 'Database index must be a whole number between 0 and 9999');
    return true;
  }

  /** Save button / Ctrl+S: not while a save or connect is running. */
  function onSave() {
    if (!busy && !saving) save();
  }

  async function save(silent = false): Promise<SavedConnection | null> {
    if (saving || !validate()) return null;
    saving = true;
    try {
      return await saveForm(silent);
    } finally {
      saving = false;
    }
  }

  async function saveForm(silent: boolean): Promise<SavedConnection | null> {
    const conn = formConn();
    if (isNew) conn.id = generateId();
    const secret = password !== '' ? password : pwCleared ? '' : undefined;
    const extra = {
      ssh: sshSecret !== '' ? sshSecret : sshSecretCleared ? '' : undefined,
      sentinel: sentinelPw !== '' ? sentinelPw : sentinelPwCleared ? '' : undefined,
    };
    const roChanged = !isNew && !!getSaved(conn.id)?.readOnly !== readOnly;
    try {
      await saveConnectionWithSecret(conn, secret, extra);
      // Safe mode is applied to an open connection right away (no reconnect).
      if (roChanged) await setConnectionReadOnly(conn.id, readOnly);
    } catch (e) {
      formError = errorText(e);
      return null;
    }
    selectedId = conn.id;
    name = conn.name;
    password = '';
    pwCleared = false;
    sshSecret = '';
    sshSecretCleared = false;
    sentinelPw = '';
    sentinelPwCleared = false;
    showPassword = false;
    readOnlyTouched = true;
    original = snapshot();
    if (!silent) notifySuccess(`Saved “${conn.name}”`);
    return getSaved(conn.id) ?? conn;
  }

  /** Shows a connect error on the form it belongs to (a toast if the user moved on). */
  function connectError(id: string, e: unknown) {
    if (selectedId === id) formError = errorText(e);
    else notifyError(e);
  }

  async function primary() {
    if (busy || saving) return;
    busy = true;
    formError = '';
    try {
      const reconnect = needsReconnect;
      const wasOpen = isOpen;
      const conn = await save(true);
      if (!conn) return;
      try {
        if (wasOpen && reconnect) {
          await reconnectSaved(conn);
          notifySuccess(`Reconnected “${conn.name}”`);
        } else {
          await connectSaved(conn);
        }
        onConnected();
      } catch (e) {
        connectError(conn.id, e);
      }
    } finally {
      busy = false;
    }
  }

  async function connectFromList(c: SavedConnection) {
    if (busy || saving) return;
    if (dirty && c.id === selectedId) return primary();
    // Connecting leaves (or reloads) the form: never drop edits silently.
    if (dirty) {
      pendingConnect = c;
      pendingSelect = c.id;
      return;
    }
    busy = true;
    try {
      await connectSaved(c);
      onConnected();
    } catch (e) {
      if (c.id !== selectedId && !dirty) await load(c.id);
      connectError(c.id, e);
    } finally {
      busy = false;
    }
  }

  async function runTest() {
    if (!validate()) return;
    const seq = ++testSeq;
    testState = { kind: 'testing' };
    let result: typeof testState;
    try {
      const ms = await testConnection(
        formConn(),
        { password: password || undefined, ssh: sshSecret || undefined, sentinel: sentinelPw || undefined },
        isNew ? undefined : selectedId,
        hasStoredPw
      );
      result = { kind: 'ok', text: `Connected · ${ms} ms` };
    } catch (e) {
      result = { kind: 'fail', text: errorText(e) };
    }
    // Another connection was opened (or another test started) meanwhile.
    if (seq === testSeq) testState = result;
  }

  $: hostKeyChanged = [testState.text ?? '', formError].some((t) => t.includes('host key for'));

  async function forgetHostKey() {
    try {
      const port = Number(String(sshPort).trim()) || 22;
      const had = await forgetSshHostKey(sshHost.trim(), port);
      notifySuccess(had ? `Forgot the stored host key of ${sshHost.trim()}:${port}` : 'No stored host key');
      testState = { kind: 'idle' };
      formError = '';
    } catch (e) {
      notifyError(e);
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
      if (dirty) onSave();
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
        {#if readOnly}
          <span class="pill ro" title="Read-only (safe mode): writes are refused"><Icons name="lock" size={10} /> Read-only</span>
        {/if}
      </div>
      {#if variant === 'modal'}
        <button class="icon-btn" on:click={requestClose} title="Close (Esc)"><Icons name="close" size={14} /></button>
      {/if}
    </div>

    <div class="tabs" role="tablist" aria-label="Connection settings">
      {#each SECTIONS as s}
        <button
          type="button"
          role="tab"
          class="tab"
          class:on={section === s.id}
          aria-selected={section === s.id}
          on:click={() => (section = s.id)}
        >
          {s.label}
          {#if invalid[s.id]}
            <span class="mark bad" title="Needs attention"></span>
          {:else if marks[s.id]}
            <span class="mark" title="Configured"></span>
          {/if}
        </button>
      {/each}
    </div>

    <div class="form-body">
      {#if !isTauri}
        <div class="notice warn">
          <Icons name="alert" size={14} />
          <span>Web preview: the browser cannot open Redis sockets. Run <code>npm run dev:app</code> to use the desktop app.</span>
        </div>
      {/if}

      {#if section === 'general'}
        <div class="row-name">
          <div class="field">
            <label class="field-label" for="cm-name">Name</label>
            <input id="cm-name" class="input" bind:this={nameInput} bind:value={name} placeholder="e.g. Orders — PROD" spellcheck="false" />
          </div>
          <div class="field">
            <span class="field-label">Type</span>
            <div class="seg-ctl" role="radiogroup" aria-label="Connection type">
              <button type="button" role="radio" aria-checked={connType === 'direct'} class:on={connType === 'direct'} on:click={() => (connType = 'direct')}>Direct</button>
              <button type="button" role="radio" aria-checked={connType === 'sentinel'} class:on={connType === 'sentinel'} on:click={() => (connType = 'sentinel')}>Sentinel</button>
            </div>
          </div>
        </div>

        <div class="field">
          <label class="field-label" for="cm-host">
            {isSentinel ? 'Sentinel nodes' : 'Host'}
            <span class="mode-hint">
              {#if isSentinel}
                Master resolved via {hosts.length || 0} sentinel{hosts.length === 1 ? '' : 's'}
              {:else if hosts.length > 1}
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
            placeholder={isSentinel ? '10.0.0.1:26379, 10.0.0.2:26379' : '127.0.0.1:6379  or  node1:7000,node2:7001'}
            spellcheck="false"
          />
          <span class="field-hint">
            {#if isSentinel}
              Comma-separated; the first sentinel that knows the master wins.
            {:else}
              Separate several nodes with commas. A <code>redis[s]://user:pass@host:port/db</code> URI is split automatically.
            {/if}
          </span>
        </div>

        {#if isSentinel}
          <div class="field">
            <label class="field-label" for="cm-master">Master name</label>
            <input id="cm-master" class="input input-mono" bind:value={masterName} placeholder="mymaster" spellcheck="false" />
          </div>
        {/if}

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
      {:else if section === 'tls'}
        <label class="toggle-row">
          <input type="checkbox" class="switch" bind:checked={tlsEnabled} />
          <span>
            <span class="toggle-title">Use TLS</span>
            <span class="field-hint">Encrypt the connection (<code>rediss://</code>). Applies to every node and to sentinels.</span>
          </span>
        </label>

        <fieldset class="group" disabled={!tlsEnabled}>
          <div class="field">
            <label class="field-label" for="cm-ca">CA certificate <span class="opt">optional · PEM file</span></label>
            <input id="cm-ca" class="input input-mono" bind:value={caFile} placeholder="System trust store" spellcheck="false" />
            <span class="field-hint">Path on this computer. Needed for self-signed or private CAs.</span>
          </div>
          <div class="row-2">
            <div class="field">
              <label class="field-label" for="cm-cert">Client certificate <span class="opt">mTLS</span></label>
              <input id="cm-cert" class="input input-mono" bind:value={certFile} placeholder="client.crt" spellcheck="false" />
            </div>
            <div class="field">
              <label class="field-label" for="cm-key">Client private key <span class="opt">mTLS</span></label>
              <input id="cm-key" class="input input-mono" bind:value={keyFile} placeholder="client.key" spellcheck="false" />
            </div>
          </div>
          <label class="toggle-row compact">
            <input type="checkbox" class="cbx" bind:checked={tlsSkipVerify} />
            <span class="toggle-title">Skip certificate verification</span>
          </label>
          {#if tlsEnabled && tlsSkipVerify}
            <div class="notice warn">
              <Icons name="alert" size={14} />
              <span>Insecure: any certificate is accepted, so the connection can be intercepted. Use only for testing.</span>
            </div>
          {/if}
        </fieldset>
      {:else if section === 'ssh'}
        <label class="toggle-row">
          <input type="checkbox" class="switch" bind:checked={sshEnabled} />
          <span>
            <span class="toggle-title">Connect through an SSH tunnel</span>
            <span class="field-hint">Redis host and port are resolved from the SSH server. Standalone and Sentinel only (not Redis Cluster).</span>
          </span>
        </label>

        <fieldset class="group" disabled={!sshEnabled}>
          <div class="row-host">
            <div class="field">
              <label class="field-label" for="cm-ssh-host">SSH host</label>
              <input id="cm-ssh-host" class="input input-mono" bind:value={sshHost} placeholder="bastion.example.com" spellcheck="false" />
            </div>
            <div class="field">
              <label class="field-label" for="cm-ssh-port">Port</label>
              <input id="cm-ssh-port" class="input input-mono" bind:value={sshPort} placeholder="22" inputmode="numeric" />
            </div>
            <div class="field">
              <label class="field-label" for="cm-ssh-user">User</label>
              <input id="cm-ssh-user" class="input input-mono" bind:value={sshUser} placeholder="ubuntu" spellcheck="false" autocomplete="off" />
            </div>
          </div>

          <div class="field">
            <span class="field-label">Authentication</span>
            <div class="seg-ctl" role="radiogroup" aria-label="SSH authentication">
              <button type="button" role="radio" aria-checked={sshAuth === 'password'} class:on={sshAuth === 'password'} on:click={() => (sshAuth = 'password')}>Password</button>
              <button type="button" role="radio" aria-checked={sshAuth === 'key'} class:on={sshAuth === 'key'} on:click={() => (sshAuth = 'key')}>Private key</button>
            </div>
          </div>

          {#if sshAuth === 'key'}
            <div class="field">
              <label class="field-label" for="cm-ssh-key">Private key file <span class="opt">OpenSSH / PEM</span></label>
              <input id="cm-ssh-key" class="input input-mono" bind:value={sshKeyPath} placeholder="~/.ssh/id_ed25519" spellcheck="false" />
            </div>
          {/if}
          <div class="field">
            <label class="field-label" for="cm-ssh-secret">
              {sshAuth === 'key' ? 'Key passphrase' : 'SSH password'}
              {#if sshAuth === 'key'}<span class="opt">if the key is encrypted</span>{/if}
              {#if hasStoredSsh && !sshSecret}
                <span class="opt keychain"><Icons name="key" size={10} /> in system keychain</span>
              {/if}
            </label>
            <div class="pw">
              <input
                id="cm-ssh-secret"
                class="input input-mono"
                type="password"
                bind:value={sshSecret}
                placeholder={hasStoredSsh ? '••••••••  (unchanged)' : 'none'}
                autocomplete="off"
                on:input={() => (sshSecretCleared = false)}
              />
              {#if !sshSecret && hasStoredSsh}
                <button class="icon-btn pw-toggle" type="button" on:click={() => (sshSecretCleared = true)} title="Remove stored secret">
                  <Icons name="close" size={12} />
                </button>
              {/if}
            </div>
            {#if sshSecretCleared}<span class="field-hint">The stored secret will be removed when you save.</span>{/if}
          </div>
          <div class="host-key">
            <span class="field-hint">
              Host keys are trusted on first use and remembered (SHA-256); a changed key is refused.
            </span>
            {#if sshHost.trim()}
              <button type="button" class="btn btn-ghost btn-sm" on:click={forgetHostKey} title="Forget the remembered host key of this server">
                Forget host key
              </button>
            {/if}
          </div>
        </fieldset>
      {:else if section === 'advanced'}
        <div class="field db-field">
          <label class="field-label" for="cm-db">Default database</label>
          <input
            id="cm-db"
            class="input input-mono"
            bind:value={db}
            inputmode="numeric"
            disabled={clusterLike}
            class:bad={!dbValid}
          />
          <span class="field-hint">
            {#if clusterLike}Redis Cluster only has database 0.{:else}Usually 0–15. You can switch databases later from the status bar.{/if}
          </span>
        </div>

        <label class="toggle-row">
          <input type="checkbox" class="switch" checked={readOnly} on:change={(e) => setReadOnly(e.currentTarget.checked)} />
          <span>
            <span class="toggle-title">Read-only (safe mode)</span>
            <span class="field-hint">
              Every write (set, delete, rename, TTL, write commands in the CLI) is refused by the app.
              {#if isNew && !readOnlyTouched && looksProd}On by default for production-looking connections.{/if}
            </span>
          </span>
        </label>

        {#if isSentinel}
          <div class="sub-head">Sentinel authentication</div>
          <div class="row-2">
            <div class="field">
              <label class="field-label" for="cm-s-user">Sentinel user <span class="opt">optional</span></label>
              <input id="cm-s-user" class="input" bind:value={sentinelUser} placeholder="default" spellcheck="false" autocomplete="off" />
            </div>
            <div class="field">
              <label class="field-label" for="cm-s-pass">
                Sentinel password
                {#if hasStoredSentinelPw && !sentinelPw}
                  <span class="opt keychain"><Icons name="key" size={10} /> in system keychain</span>
                {/if}
              </label>
              <div class="pw">
                <input
                  id="cm-s-pass"
                  class="input input-mono"
                  type="password"
                  bind:value={sentinelPw}
                  placeholder={hasStoredSentinelPw ? '••••••••  (unchanged)' : 'none'}
                  autocomplete="off"
                  on:input={() => (sentinelPwCleared = false)}
                />
                {#if !sentinelPw && hasStoredSentinelPw}
                  <button class="icon-btn pw-toggle" type="button" on:click={() => (sentinelPwCleared = true)} title="Remove stored password">
                    <Icons name="close" size={12} />
                  </button>
                {/if}
              </div>
            </div>
          </div>
          <span class="field-hint">The Redis username / password on the General tab are used for the master itself.</span>
        {/if}
      {/if}

      {#if needsReconnect}
        <div class="notice info">
          <Icons name="info" size={14} />
          <span>Connection settings changed. <strong>Save & Reconnect</strong> re-opens this connection with the new settings.</span>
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
      {#if movesSecrets}
        <div class="notice info">
          <Icons name="key" size={14} />
          <span>The server changed. A saved password is only sent to the server it was saved for: when you save, a system
            dialog asks you to confirm that it may be used for the new one. Or type it again.</span>
        </div>
      {/if}
      {#if hostKeyChanged}
        <div class="notice warn">
          <Icons name="alert" size={14} />
          <span>Only forget the stored key if you know the server key was replaced.
            <button type="button" class="link-btn" on:click={forgetHostKey}>Forget host key</button></span>
        </div>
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
        <button class="btn" on:click={runTest} disabled={testState.kind === 'testing' || !url.trim()} title="Test with all settings (TLS, SSH, Sentinel)">
          {#if testState.kind === 'testing'}
            <span class="animate-spin"><Icons name="refresh" size={13} /></span> Testing…
          {:else}
            Test
          {/if}
        </button>
        <button class="btn" on:click={onSave} disabled={busy || saving || !dirty || !url.trim()} title="Save (Ctrl+S)">Save</button>
        <button
          class="btn btn-primary"
          on:click={primary}
          disabled={busy || saving || isConnecting || !url.trim() || (isActive && !dirty)}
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
    onConfirm={async () => {
      const id = pendingSelect;
      const then = pendingConnect;
      pendingSelect = null;
      pendingConnect = null;
      if (id === CLOSE) onClose();
      else if (id) {
        await load(id);
        if (then) connectFromList(then);
      }
    }}
    onCancel={() => {
      pendingSelect = null;
      pendingConnect = null;
    }}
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

  /* section tabs */
  .tabs {
    display: flex;
    gap: 2px;
    padding: 0 22px;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }
  .tab {
    position: relative;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 10px;
    border: none;
    background: none;
    color: var(--text-muted);
    font-size: 12px;
    cursor: pointer;
    border-bottom: 2px solid transparent;
    margin-bottom: -1px;
  }
  .tab:hover { color: var(--text-primary); }
  .tab.on { color: var(--text-primary); border-bottom-color: var(--accent); }
  .mark { width: 6px; height: 6px; border-radius: 50%; background: var(--accent); }
  .mark.bad { background: var(--error); }

  .row-name { display: grid; grid-template-columns: 1fr auto; gap: 12px; align-items: end; }
  .row-host { display: grid; grid-template-columns: 1fr 72px 1fr; gap: 12px; }
  .seg-ctl {
    display: inline-flex;
    align-self: flex-start;
    height: 30px;
    padding: 2px;
    background: var(--bg-input);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-md);
  }
  .seg-ctl button {
    border: none;
    background: none;
    color: var(--text-muted);
    font-size: 12px;
    padding: 0 12px;
    border-radius: 4px;
    cursor: pointer;
  }
  .seg-ctl button:hover { color: var(--text-primary); }
  .seg-ctl button.on { background: var(--bg-active); color: var(--text-primary); }

  .toggle-row {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    cursor: pointer;
  }
  .toggle-row > span { display: flex; flex-direction: column; gap: 2px; }
  .toggle-row.compact { align-items: center; }
  .toggle-title { font-size: 12.5px; font-weight: 500; color: var(--text-primary); }
  .switch {
    appearance: none;
    flex-shrink: 0;
    width: 28px;
    height: 16px;
    margin-top: 1px;
    border-radius: 999px;
    background: var(--bg-active);
    border: 1px solid var(--border-strong);
    position: relative;
    cursor: pointer;
    transition: background 0.12s;
  }
  .switch::after {
    content: '';
    position: absolute;
    top: 2px;
    left: 2px;
    width: 10px;
    height: 10px;
    border-radius: 50%;
    background: var(--text-secondary);
    transition: transform 0.12s;
  }
  .switch:checked { background: var(--accent); border-color: var(--accent); }
  .switch:checked::after { transform: translateX(12px); background: #fff; }
  .switch:focus-visible, .cbx:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 2px; }
  .cbx { width: 14px; height: 14px; accent-color: var(--accent); cursor: pointer; }

  .group {
    border: none;
    margin: 0;
    padding: 0;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .group:disabled { opacity: 0.45; }
  .host-key { display: flex; align-items: center; justify-content: space-between; gap: 10px; }
  .sub-head {
    font-size: 11px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.4px;
    color: var(--text-muted);
    margin-top: 4px;
  }
  .db-field .input { width: 120px; }
  .input.bad { border-color: var(--error); }
  .pill.ro { display: inline-flex; align-items: center; gap: 4px; background: var(--warning-weak); color: var(--warning); }
  .link-btn {
    border: none;
    background: none;
    padding: 0;
    margin-left: 4px;
    color: inherit;
    text-decoration: underline;
    cursor: pointer;
    font: inherit;
  }
</style>
