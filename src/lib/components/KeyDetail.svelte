<script lang="ts">
  import { onDestroy, tick } from 'svelte';
  import {
    keyDetail,
    isLoadingDetail,
    selectedKey,
    updateKeyValue,
    updateHashField,
    renameHashField,
    removeHashField,
    updateKeyTtl,
    renameRedisKey,
    addListItem,
    setListItem,
    deleteListIndex,
    addSetMember,
    deleteSetMember,
    addZSetMember,
    deleteZSetMember,
    deleteSelectedKeys,
    activeReadOnly,
    loadKeyDetail,
  } from '$lib/stores/redis';
  import { notifySuccess } from '$lib/stores/toast';
  import type { HashField, ZSetMember } from '$lib/types';
  import Icons from './Icons.svelte';
  import ConfirmDialog from './ConfirmDialog.svelte';
  import StreamView from './StreamView.svelte';
  import ContextMenu, { type MenuItem } from './ContextMenu.svelte';
  import { exporting, exportKey, cancelExport, exportLayout, canExport } from '$lib/stores/export';

  const MAX_HIGHLIGHT = 300_000;
  const PAGE = 200;

  // ─── helpers ──────────────────────────────────────────
  const esc = (s: string) =>
    (s ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
  const reEsc = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

  /** Match on the raw text, then escape each piece (never matches inside an entity like &amp;). */
  function highlightText(text: string, q: string): string {
    if (!q) return esc(text);
    return (text ?? '')
      .split(new RegExp(`(${reEsc(q)})`, 'gi'))
      .map((part, i) => (i % 2 ? `<mark>${esc(part)}</mark>` : esc(part)))
      .join('');
  }
  function highlightHtml(html: string, q: string): string {
    if (!q) return html;
    return html.replace(new RegExp(`(?![^<]*>)(${reEsc(esc(q))})`, 'gi'), '<mark>$1</mark>');
  }
  function countMatches(text: string, q: string): number {
    if (!q || !text) return 0;
    return text.match(new RegExp(reEsc(q), 'gi'))?.length ?? 0;
  }
  function highlightJson(json: string): string {
    return json.replace(
      /("(?:[^"\\]|\\.)*")(\s*:)?|\b(true|false)\b|\b(null)\b|(-?\d+\.?\d*(?:[eE][+-]?\d+)?)/g,
      (m, str, colon, bool, nil, num) => {
        if (str) return colon ? `<span class="j-key">${esc(str)}</span>${colon}` : `<span class="j-str">${esc(str)}</span>`;
        if (bool) return `<span class="j-bool">${bool}</span>`;
        if (nil) return `<span class="j-null">${nil}</span>`;
        if (num) return `<span class="j-num">${num}</span>`;
        return esc(m);
      }
    );
  }
  function parseJson(s: string): unknown | undefined {
    const t = s?.trim();
    if (!t || (t[0] !== '{' && t[0] !== '[')) return undefined;
    try {
      return JSON.parse(t);
    } catch {
      return undefined;
    }
  }
  function pretty(s: string): string {
    const v = parseJson(s);
    return v === undefined ? s : JSON.stringify(v, null, 2);
  }
  function fmtBytes(n: number) {
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
    return `${(n / 1024 / 1024).toFixed(2)} MB`;
  }
  function fmtTtl(s: number): string {
    if (s < 0) return 'No expiry';
    if (s < 60) return `${s}s`;
    if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`;
    if (s < 86400) return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
    return `${Math.floor(s / 86400)}d ${Math.floor((s % 86400) / 3600)}h`;
  }
  function typeClass(t: string) {
    return ['string', 'hash', 'list', 'set', 'zset', 'stream'].includes(t) ? `badge-${t}` : 'badge-unknown';
  }

  async function copy(text: string, what = 'Copied') {
    await navigator.clipboard.writeText(text);
    notifySuccess(what);
  }

  // ─── per-key state ────────────────────────────────────
  let filter = '';
  let filterEl: HTMLInputElement | null = null;
  let limit = PAGE;
  let expandedRow: string | null = null;
  let armed: string | null = null;
  let armTimer: ReturnType<typeof setTimeout>;

  let renaming = false;
  let newName = '';
  let editingTtl = false;
  let ttlInput = '';
  let editing = false;
  let editValue = '';
  let viewAs: 'text' | 'json' = 'json';
  let wrap = true;
  let showDeleteKey = false;

  let rowEdit: { id: string; a: string; b: string } | null = null;
  let adding = false;
  let addA = '';
  let addB = '';

  let lastKey: string | null = null;
  $: if ($keyDetail?.key !== lastKey) {
    lastKey = $keyDetail?.key ?? null;
    filter = '';
    limit = PAGE;
    expandedRow = null;
    renaming = false;
    editingTtl = false;
    editing = false;
    rowEdit = null;
    adding = false;
    armed = null;
  }

  // Live TTL countdown
  let now = Date.now();
  let loadedAt = Date.now();
  $: if ($keyDetail) loadedAt = Date.now();
  const clock = setInterval(() => (now = Date.now()), 1000);
  onDestroy(() => clearInterval(clock));
  $: liveTtl = $keyDetail
    ? $keyDetail.ttl > 0
      ? Math.max(0, $keyDetail.ttl - Math.floor((now - loadedAt) / 1000))
      : $keyDetail.ttl
    : -1;

  $: d = $keyDetail;
  $: q = filter.trim();
  $: ql = q.toLowerCase();

  // String
  $: strVal = d?.value.type === 'String' ? d.value.data : '';
  $: strJson = d?.value.type === 'String' && strVal.length <= MAX_HIGHLIGHT ? parseJson(strVal) : undefined;
  $: isJson = strJson !== undefined;
  $: strPretty = isJson ? JSON.stringify(strJson, null, 2) : strVal;
  $: strHtml =
    d?.value.type !== 'String'
      ? ''
      : isJson && viewAs === 'json'
        ? highlightHtml(highlightJson(strPretty), q)
        : strVal.length > MAX_HIGHLIGHT
          ? esc(strVal)
          : highlightText(strVal, q);
  $: strMatches = d?.value.type === 'String' && q ? countMatches(isJson && viewAs === 'json' ? strPretty : strVal, q) : 0;

  // Collections
  $: hashRows =
    d?.value.type === 'Hash'
      ? (d.value.data as HashField[]).filter((r) => !ql || r.field.toLowerCase().includes(ql) || r.value.toLowerCase().includes(ql))
      : [];
  $: listRows =
    d?.value.type === 'List' || d?.value.type === 'Set'
      ? (d.value.data as string[]).map((v, i) => ({ v, i })).filter((r) => !ql || r.v.toLowerCase().includes(ql))
      : [];
  $: zRows =
    d?.value.type === 'ZSet'
      ? (d.value.data as ZSetMember[]).filter((r) => !ql || r.member.toLowerCase().includes(ql) || String(r.score).includes(ql))
      : [];
  $: loadedCount =
    d?.value.type === 'Stream'
      ? d.value.data.entries.length
      : d && d.value.type !== 'String' && d.value.type !== 'Unknown'
        ? (d.value.data as unknown[]).length
        : 0;
  $: shownCount = d?.value.type === 'Hash' ? hashRows.length : d?.value.type === 'ZSet' ? zRows.length : listRows.length;

  // ─── actions ──────────────────────────────────────────
  // Read-only (safe) mode: write controls are hidden and any open editor closes.
  $: if ($activeReadOnly) {
    renaming = editing = editingTtl = adding = false;
    rowEdit = null;
  }

  function arm(id: string, fn: () => void) {
    if ($activeReadOnly) return;
    if (armed === id) {
      armed = null;
      clearTimeout(armTimer);
      fn();
      return;
    }
    armed = id;
    clearTimeout(armTimer);
    armTimer = setTimeout(() => (armed = null), 2500);
  }

  async function startRename() {
    if (!d || $activeReadOnly) return;
    newName = d.key;
    renaming = true;
    await tick();
    (document.getElementById('kd-rename') as HTMLInputElement | null)?.select();
  }
  async function saveRename() {
    if (!d) return;
    const n = newName.trim();
    if (!n || n === d.key) {
      renaming = false;
      return;
    }
    if (await renameRedisKey(d.key, n)) renaming = false;
  }

  async function startTtl() {
    if (!d || $activeReadOnly) return;
    ttlInput = liveTtl > 0 ? String(liveTtl) : '';
    editingTtl = true;
    await tick();
    (document.getElementById('kd-ttl') as HTMLInputElement | null)?.select();
  }
  async function saveTtl(persist = false) {
    if (!d) return;
    const v = ttlInput.trim();
    const n = persist || !v ? -1 : Number(v);
    if (!Number.isInteger(n) || (n < 1 && n !== -1)) return;
    if (await updateKeyTtl(d.key, n)) editingTtl = false;
  }

  function startEdit() {
    if (!d || d.value.type !== 'String' || d.truncated || $activeReadOnly) return;
    editValue = strVal;
    editing = true;
  }
  async function saveEdit() {
    if (!d) return;
    const ttl = liveTtl > 0 ? liveTtl : undefined; // SET would otherwise drop the expiry
    if (await updateKeyValue(d.key, editValue, ttl)) editing = false;
  }
  function formatEdit(minify: boolean) {
    const v = parseJson(editValue);
    if (v !== undefined) editValue = minify ? JSON.stringify(v) : JSON.stringify(v, null, 2);
  }
  $: editIsJson = editing && parseJson(editValue) !== undefined;

  function startRowEdit(id: string, a: string, b: string) {
    if ($activeReadOnly) return;
    rowEdit = { id, a, b };
    expandedRow = null;
  }
  async function saveRowEdit() {
    if (!d || !rowEdit) return;
    const { id, a, b } = rowEdit;
    let ok = false;
    if (d.value.type === 'Hash') {
      const oldField = id.slice(2);
      ok = a === oldField ? await updateHashField(d.key, a, b) : await renameHashField(d.key, oldField, a, b);
    } else if (d.value.type === 'List') {
      ok = await setListItem(d.key, Number(id.slice(2)), b);
    } else if (d.value.type === 'ZSet') {
      const score = Number(a);
      if (!Number.isFinite(score)) return;
      ok = await addZSetMember(d.key, score, b);
    }
    if (ok) rowEdit = null;
  }

  async function openAdd() {
    if ($activeReadOnly) return;
    adding = true;
    addA = d?.value.type === 'ZSet' ? '0' : '';
    addB = '';
    await tick();
    (document.getElementById('kd-add-first') as HTMLInputElement | null)?.focus();
  }
  async function saveAdd() {
    if (!d) return;
    let ok = false;
    switch (d.value.type) {
      case 'Hash':
        if (!addA.trim()) return;
        ok = await updateHashField(d.key, addA.trim(), addB);
        break;
      case 'List':
        ok = await addListItem(d.key, addB);
        break;
      case 'Set':
        if (!addB) return;
        ok = await addSetMember(d.key, addB);
        break;
      case 'ZSet': {
        const s = Number(addA || '0');
        if (!addB || !Number.isFinite(s)) return;
        ok = await addZSetMember(d.key, s, addB);
        break;
      }
    }
    if (ok) {
      addA = d.value.type === 'ZSet' ? '0' : '';
      addB = '';
      (document.getElementById('kd-add-first') as HTMLInputElement | null)?.focus();
    }
  }

  function valueForCopy(): string {
    if (!d) return '';
    if (d.value.type === 'String') return strVal;
    if (d.value.type === 'Hash') return JSON.stringify(Object.fromEntries((d.value.data as HashField[]).map((r) => [r.field, r.value])), null, 2);
    if (d.value.type === 'Stream') return JSON.stringify(d.value.data.entries.map((e) => ({ id: e.id, fields: e.fields })), null, 2);
    return JSON.stringify(d.value.data, null, 2);
  }

  // ─── export ───────────────────────────────────────────
  let exportMenu: { x: number; y: number; items: MenuItem[] } | null = null;
  function openExportMenu(e: MouseEvent) {
    if (!d) return;
    const key = d.key;
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    exportMenu = {
      x: r.left,
      y: r.bottom + 4,
      items: [
        { label: 'Excel (.xlsx)', icon: 'download', action: () => exportKey(key, 'xlsx') },
        { label: 'CSV (.csv)', icon: 'download', action: () => exportKey(key, 'csv') },
        { separator: true },
        { label: `Columns: ${exportLayout(d.key_type)}`, icon: 'bars', disabled: true },
      ],
    };
  }

  function onKey(e: KeyboardEvent) {
    if (!d) return;
    const mod = e.ctrlKey || e.metaKey;
    if (mod && e.key.toLowerCase() === 'f' && filterEl) {
      e.preventDefault();
      filterEl.focus();
      filterEl.select();
    } else if (mod && e.key.toLowerCase() === 's' && editing) {
      e.preventDefault();
      saveEdit();
    } else if (e.key === 'F2' && !renaming) {
      e.preventDefault();
      startRename();
    }
  }

  function rowKeydown(e: KeyboardEvent) {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      saveRowEdit();
    } else if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      rowEdit = null;
    }
  }
  function addKeydown(e: KeyboardEvent) {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      saveAdd();
    } else if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      adding = false;
    }
  }
</script>

<svelte:window on:keydown={onKey} />

<div class="kd" class:ro={$activeReadOnly}>
  {#if $isLoadingDetail}<div class="progress"></div>{/if}

  {#if !d}
    <div class="empty">
      {#if $isLoadingDetail}
        <span class="animate-spin"><Icons name="refresh" size={18} /></span>
      {:else}
        <Icons name="key" size={28} strokeWidth={1.5} />
        <p>Select a key to inspect it</p>
        <div class="shortcuts">
          <span><kbd>Ctrl</kbd> <kbd>K</kbd> search keys</span>
          <span><kbd>↑</kbd> <kbd>↓</kbd> move in list</span>
          <span><kbd>Space</kbd> check</span>
          <span><kbd>Del</kbd> delete</span>
          <span><kbd>Ctrl</kbd> <kbd>N</kbd> new key</span>
          <span><kbd>F5</kbd> reload keys</span>
        </div>
      {/if}
    </div>
  {:else}
    <!-- ─── Header ───────────────────────────────── -->
    <header class="head">
      <div class="title-row">
        <span class="type-tag {typeClass(d.key_type)}">{d.key_type}</span>
        {#if renaming}
          <input
            id="kd-rename"
            class="input input-mono input-sm rename"
            bind:value={newName}
            on:keydown={(e) => {
              if (e.key === 'Enter') saveRename();
              if (e.key === 'Escape') { e.stopPropagation(); renaming = false; }
            }}
            spellcheck="false"
          />
          <button class="btn btn-sm btn-primary" on:click={saveRename}>Rename</button>
          <button class="btn btn-sm" on:click={() => (renaming = false)}>Cancel</button>
        {:else}
          <h2 class="key selectable" title={d.key}>{d.key}</h2>
          <div class="actions">
            <button class="icon-btn" on:click={() => copy(d?.key ?? '', 'Key name copied')} title="Copy key name"><Icons name="copy" size={13} /></button>
            <button class="icon-btn w" on:click={startRename} title="Rename (F2)"><Icons name="edit" size={13} /></button>
            <button class="icon-btn" on:click={() => d && loadKeyDetail(d.key)} title="Reload"><Icons name="refresh" size={13} /></button>
            <button class="icon-btn danger w" on:click={() => (showDeleteKey = true)} title="Delete key"><Icons name="trash" size={13} /></button>
          </div>
        {/if}
      </div>

      <div class="meta">
        <span class="chip" title="Size">
          {d.key_type === 'string' ? fmtBytes(d.size) : `${d.size.toLocaleString()} ${d.key_type === 'hash' ? 'fields' : d.key_type === 'stream' ? 'entries' : 'items'}`}
        </span>
        {#if editingTtl}
          <span class="ttl-edit">
            <Icons name="clock" size={12} />
            <input
              id="kd-ttl"
              class="input input-mono input-sm"
              bind:value={ttlInput}
              placeholder="seconds"
              inputmode="numeric"
              on:keydown={(e) => {
                if (e.key === 'Enter') saveTtl();
                if (e.key === 'Escape') { e.stopPropagation(); editingTtl = false; }
              }}
            />
            <button class="btn btn-sm btn-primary" on:click={() => saveTtl()}>Set</button>
            {#if d.ttl > 0}<button class="btn btn-sm" on:click={() => saveTtl(true)} title="Remove expiry (PERSIST)">Persist</button>{/if}
            <button class="icon-btn" on:click={() => (editingTtl = false)}><Icons name="close" size={12} /></button>
          </span>
        {:else}
          <button class="chip clickable" class:expiring={liveTtl >= 0 && liveTtl < 60} on:click={startTtl} title="Click to change TTL">
            <Icons name="clock" size={11} />
            {fmtTtl(liveTtl)}
          </button>
        {/if}
        {#if d.truncated}
          <span class="chip warn" title="Only part of this value was loaded">
            <Icons name="alert" size={11} />
            {#if d.key_type === 'string'}
              Showing first {fmtBytes(strVal.length)} — read only
            {:else}
              Loaded {loadedCount.toLocaleString()} of {d.size.toLocaleString()}
            {/if}
          </span>
          {#if d.key_type !== 'string' && loadedCount < 20000}
            <button class="btn btn-sm btn-ghost" on:click={() => d && loadKeyDetail(d.key, Math.min(20000, Math.max(5000, loadedCount * 4)))}>Load more</button>
          {/if}
        {/if}
      </div>
    </header>

    <!-- ─── Toolbar ──────────────────────────────── -->
    {#if d.value.type !== 'Unknown' && !editing}
      <div class="toolbar">
        <div class="filter">
          <Icons name="search" size={12} />
          <input
            bind:this={filterEl}
            bind:value={filter}
            placeholder={d.value.type === 'String' ? 'Find in value (Ctrl+F)' : 'Filter (Ctrl+F)'}
            spellcheck="false"
            on:keydown={(e) => { if (e.key === 'Escape' && filter) { e.stopPropagation(); filter = ''; } }}
          />
          {#if q}
            {#if d.value.type !== 'Stream'}<span class="matches" class:none={(d.value.type === 'String' ? strMatches : shownCount) === 0}>
              {#if d.value.type === 'String'}{strMatches} match{strMatches === 1 ? '' : 'es'}{:else}{shownCount} / {loadedCount}{/if}
            </span>{/if}
            <button class="icon-btn tiny" on:click={() => (filter = '')}><Icons name="close" size={10} /></button>
          {/if}
        </div>
        <!-- Wraps to its own line when the panel is narrow (nothing gets clipped). -->
        <div class="tools">
        {#if d.value.type === 'String'}
          {#if isJson}
            <div class="seg">
              <button class:on={viewAs === 'json'} on:click={() => (viewAs = 'json')}>JSON</button>
              <button class:on={viewAs === 'text'} on:click={() => (viewAs = 'text')}>Raw</button>
            </div>
          {/if}
          <button class="icon-btn" class:active={wrap} on:click={() => (wrap = !wrap)} title="Word wrap"><Icons name="wrap" size={13} /></button>
          <button class="btn btn-sm" on:click={() => copy(valueForCopy(), 'Value copied')}><Icons name="copy" size={12} /> Copy</button>
          <button class="btn btn-sm w" on:click={startEdit} disabled={d.truncated} title={d.truncated ? 'Value too large to edit here' : 'Edit value'}>
            <Icons name="edit" size={12} /> Edit
          </button>
        {:else}
          <button class="btn btn-sm" on:click={() => copy(valueForCopy(), 'Copied as JSON')} title="Copy loaded items as JSON"><Icons name="copy" size={12} /> Copy</button>
          <button class="btn btn-sm w" on:click={openAdd}>
            <Icons name="plus" size={12} />
            {d.value.type === 'Hash' ? 'Add field' : d.value.type === 'List' ? 'Push' : d.value.type === 'Stream' ? 'Add entry' : 'Add member'}
          </button>
        {/if}
        {#if $exporting}
          <button class="btn btn-sm exporting" on:click={cancelExport} title="Exporting {$exporting.key} — click to cancel">
            <span class="animate-spin"><Icons name="refresh" size={12} /></span>
            {#if $exporting.rows}
              {$exporting.rows.toLocaleString()}{#if $exporting.total > $exporting.rows} / {$exporting.total.toLocaleString()}{/if}
            {:else}
              Exporting…
            {/if}
            <Icons name="close" size={11} />
          </button>
        {:else if canExport(d.key_type)}
          <button class="btn btn-sm" on:click={openExportMenu} title="Export the whole key to Excel or CSV">
            <Icons name="download" size={12} /> Export
          </button>
        {/if}
        </div>
      </div>
    {/if}

    <!-- ─── Body ─────────────────────────────────── -->
    <div class="body">
      {#if d.value.type === 'String'}
        {#if editing}
          <div class="editor">
            <textarea class="code-area selectable" bind:value={editValue} spellcheck="false"></textarea>
            <div class="editor-bar">
              {#if editIsJson}
                <button class="btn btn-sm btn-ghost" on:click={() => formatEdit(false)}><Icons name="braces" size={12} /> Format</button>
                <button class="btn btn-sm btn-ghost" on:click={() => formatEdit(true)}>Minify</button>
              {/if}
              <span class="spacer"></span>
              <span class="hint">{fmtBytes(new Blob([editValue]).size)} · <kbd>Ctrl</kbd>+<kbd>S</kbd></span>
              <button class="btn btn-sm" on:click={() => (editing = false)}>Cancel</button>
              <button class="btn btn-sm btn-primary" on:click={saveEdit}><Icons name="save" size={12} /> Save</button>
            </div>
          </div>
        {:else}
          <pre class="code selectable" class:wrap class:json={isJson && viewAs === 'json'}>{@html strHtml || '<span class="j-null">(empty string)</span>'}</pre>
        {/if}

      {:else if d.value.type === 'Hash' || d.value.type === 'List' || d.value.type === 'Set' || d.value.type === 'ZSet'}
        {@const kind = d.value.type}
        <div class="table">
          <div class="thead">
            {#if kind === 'Hash'}<span class="c-a">Field</span><span class="c-b">Value</span>
            {:else if kind === 'List'}<span class="c-idx">#</span><span class="c-b">Element</span>
            {:else if kind === 'Set'}<span class="c-b">Member</span>
            {:else}<span class="c-score">Score</span><span class="c-b">Member</span>{/if}
            <span class="c-act"></span>
          </div>

          {#if adding}
            <div class="tr editing">
              {#if kind === 'Hash'}
                <input id="kd-add-first" class="input input-mono input-sm c-a" bind:value={addA} placeholder="field" on:keydown={addKeydown} />
                <textarea class="input input-mono c-b" rows="1" bind:value={addB} placeholder="value" on:keydown={addKeydown}></textarea>
              {:else if kind === 'ZSet'}
                <input id="kd-add-first" class="input input-mono input-sm c-score" bind:value={addA} placeholder="score" on:keydown={addKeydown} />
                <input class="input input-mono input-sm c-b" bind:value={addB} placeholder="member" on:keydown={addKeydown} />
              {:else}
                {#if kind === 'List'}<span class="c-idx muted">new</span>{/if}
                <input id="kd-add-first" class="input input-mono input-sm c-b" bind:value={addB} placeholder={kind === 'List' ? 'value (RPUSH)' : 'member'} on:keydown={addKeydown} />
              {/if}
              <span class="c-act">
                <button class="icon-btn ok" on:click={saveAdd} title="Add (Enter)"><Icons name="check" size={13} /></button>
                <button class="icon-btn" on:click={() => (adding = false)} title="Cancel (Esc)"><Icons name="close" size={13} /></button>
              </span>
            </div>
          {/if}

          {#if kind === 'Hash'}
            {#each hashRows.slice(0, limit) as r (r.field)}
              {@const id = `h:${r.field}`}
              {#if rowEdit?.id === id}
                <div class="tr editing">
                  <input class="input input-mono input-sm c-a" bind:value={rowEdit.a} on:keydown={rowKeydown} />
                  <textarea class="input input-mono c-b" rows={Math.min(10, rowEdit.b.split('\n').length + 1)} bind:value={rowEdit.b} on:keydown={rowKeydown}></textarea>
                  <span class="c-act">
                    <button class="icon-btn ok" on:click={saveRowEdit} title="Save (Enter)"><Icons name="check" size={13} /></button>
                    <button class="icon-btn" on:click={() => (rowEdit = null)} title="Cancel (Esc)"><Icons name="close" size={13} /></button>
                  </span>
                </div>
              {:else}
                <!-- svelte-ignore a11y_click_events_have_key_events -->
                <!-- svelte-ignore a11y_no_static_element_interactions -->
                <div class="tr" class:open={expandedRow === id} on:click={() => (expandedRow = expandedRow === id ? null : id)} on:dblclick={() => startRowEdit(id, r.field, r.value)}>
                  <span class="c-a cell">{@html highlightText(r.field, q)}</span>
                  {#if expandedRow === id}
                    <pre class="c-b cell full selectable">{pretty(r.value)}</pre>
                  {:else}
                    <span class="c-b cell">{@html highlightText(r.value.length > 400 ? r.value.slice(0, 400) + '…' : r.value, q)}</span>
                  {/if}
                  <span class="c-act">
                    <button class="icon-btn" on:click|stopPropagation={() => copy(r.value, 'Value copied')} title="Copy value"><Icons name="copy" size={12} /></button>
                    <button class="icon-btn w" on:click|stopPropagation={() => startRowEdit(id, r.field, r.value)} title="Edit"><Icons name="edit" size={12} /></button>
                    <button class="icon-btn danger w" class:armed={armed === id} on:click|stopPropagation={() => arm(id, () => d && removeHashField(d.key, r.field))} title={armed === id ? 'Click again to delete' : 'Delete field'}>
                      <Icons name={armed === id ? 'check' : 'trash'} size={12} />
                    </button>
                  </span>
                </div>
              {/if}
            {/each}

          {:else if kind === 'List' || kind === 'Set'}
            {#each listRows.slice(0, limit) as r (r.i)}
              {@const id = `l:${r.i}`}
              {#if rowEdit?.id === id}
                <div class="tr editing">
                  <span class="c-idx muted">{r.i}</span>
                  <textarea class="input input-mono c-b" rows={Math.min(10, rowEdit.b.split('\n').length + 1)} bind:value={rowEdit.b} on:keydown={rowKeydown}></textarea>
                  <span class="c-act">
                    <button class="icon-btn ok" on:click={saveRowEdit}><Icons name="check" size={13} /></button>
                    <button class="icon-btn" on:click={() => (rowEdit = null)}><Icons name="close" size={13} /></button>
                  </span>
                </div>
              {:else}
                <!-- svelte-ignore a11y_click_events_have_key_events -->
                <!-- svelte-ignore a11y_no_static_element_interactions -->
                <div class="tr" class:open={expandedRow === id} on:click={() => (expandedRow = expandedRow === id ? null : id)} on:dblclick={() => kind === 'List' && startRowEdit(id, '', r.v)}>
                  {#if kind === 'List'}<span class="c-idx muted">{r.i}</span>{/if}
                  {#if expandedRow === id}
                    <pre class="c-b cell full selectable">{pretty(r.v)}</pre>
                  {:else}
                    <span class="c-b cell">{@html highlightText(r.v.length > 400 ? r.v.slice(0, 400) + '…' : r.v, q)}</span>
                  {/if}
                  <span class="c-act">
                    <button class="icon-btn" on:click|stopPropagation={() => copy(r.v, 'Copied')} title="Copy"><Icons name="copy" size={12} /></button>
                    {#if kind === 'List'}
                      <button class="icon-btn w" on:click|stopPropagation={() => startRowEdit(id, '', r.v)} title="Edit (LSET)"><Icons name="edit" size={12} /></button>
                    {/if}
                    <button class="icon-btn danger w" class:armed={armed === id} on:click|stopPropagation={() => arm(id, () => d && (kind === 'List' ? deleteListIndex(d.key, r.i) : deleteSetMember(d.key, r.v)))} title={armed === id ? 'Click again to delete' : 'Delete'}>
                      <Icons name={armed === id ? 'check' : 'trash'} size={12} />
                    </button>
                  </span>
                </div>
              {/if}
            {/each}

          {:else}
            {#each zRows.slice(0, limit) as r (r.member)}
              {@const id = `z:${r.member}`}
              {#if rowEdit?.id === id}
                <div class="tr editing">
                  <input class="input input-mono input-sm c-score" bind:value={rowEdit.a} on:keydown={rowKeydown} inputmode="decimal" />
                  <span class="c-b cell">{r.member}</span>
                  <span class="c-act">
                    <button class="icon-btn ok" on:click={saveRowEdit}><Icons name="check" size={13} /></button>
                    <button class="icon-btn" on:click={() => (rowEdit = null)}><Icons name="close" size={13} /></button>
                  </span>
                </div>
              {:else}
                <!-- svelte-ignore a11y_click_events_have_key_events -->
                <!-- svelte-ignore a11y_no_static_element_interactions -->
                <div class="tr" class:open={expandedRow === id} on:click={() => (expandedRow = expandedRow === id ? null : id)}>
                  <span class="c-score cell num">{@html highlightText(String(r.score), q)}</span>
                  {#if expandedRow === id}
                    <pre class="c-b cell full selectable">{pretty(r.member)}</pre>
                  {:else}
                    <span class="c-b cell">{@html highlightText(r.member, q)}</span>
                  {/if}
                  <span class="c-act">
                    <button class="icon-btn" on:click|stopPropagation={() => copy(r.member, 'Copied')} title="Copy member"><Icons name="copy" size={12} /></button>
                    <button class="icon-btn w" on:click|stopPropagation={() => startRowEdit(id, String(r.score), r.member)} title="Edit score"><Icons name="edit" size={12} /></button>
                    <button class="icon-btn danger w" class:armed={armed === id} on:click|stopPropagation={() => arm(id, () => d && deleteZSetMember(d.key, r.member))} title={armed === id ? 'Click again to delete' : 'Delete member'}>
                      <Icons name={armed === id ? 'check' : 'trash'} size={12} />
                    </button>
                  </span>
                </div>
              {/if}
            {/each}
          {/if}

          {#if shownCount === 0 && !adding}
            <div class="none">{q ? `Nothing matches “${filter}”` : 'Empty'}</div>
          {/if}
        </div>
        {#if shownCount > limit}
          <div class="more">
            <button class="btn btn-sm" on:click={() => (limit += PAGE * 2)}>Show more ({limit.toLocaleString()} of {shownCount.toLocaleString()})</button>
          </div>
        {/if}

      {:else if d.value.type === 'Stream'}
        <StreamView detail={d} {filter} bind:adding readOnly={$activeReadOnly} />

      {:else}
        <div class="unsupported">
          <Icons name="info" size={16} />
          <span>{d.value.data}</span>
        </div>
      {/if}
    </div>
  {/if}
</div>

{#if exportMenu}
  <ContextMenu x={exportMenu.x} y={exportMenu.y} items={exportMenu.items} onClose={() => (exportMenu = null)} />
{/if}

{#if showDeleteKey && d}
  {@const key = d.key}
  <ConfirmDialog
    title="Delete key"
    confirmLabel="Delete"
    danger
    onConfirm={async () => {
      showDeleteKey = false;
      await deleteSelectedKeys([key]);
    }}
    onCancel={() => (showDeleteKey = false)}
  >
    Delete <strong class="mono">{key}</strong>? This cannot be undone.
  </ConfirmDialog>
{/if}

<style>
  .kd {
    position: relative;
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--bg-app);
  }
  .progress {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    height: 2px;
    background: linear-gradient(90deg, transparent, var(--accent), transparent);
    background-size: 50% 100%;
    background-repeat: no-repeat;
    animation: slide 0.9s linear infinite;
    z-index: 5;
  }
  @keyframes slide {
    from { background-position: -50% 0; }
    to { background-position: 150% 0; }
  }

  .empty {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    color: var(--text-muted);
  }
  .empty p { font-size: 13px; color: var(--text-secondary); }
  .shortcuts {
    display: grid;
    grid-template-columns: auto auto;
    gap: 6px 22px;
    margin-top: 8px;
    font-size: 11.5px;
  }

  .head {
    padding: 12px 14px 10px;
    border-bottom: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    gap: 8px;
    flex-shrink: 0;
  }
  .title-row { display: flex; align-items: center; gap: 8px; min-width: 0; }
  .key {
    flex: 1;
    min-width: 0;
    font-family: var(--font-mono);
    font-size: 13.5px;
    font-weight: 500;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .rename { flex: 1; }
  .actions { display: flex; gap: 2px; }
  .meta { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
  .chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 22px;
    padding: 0 8px;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    font-size: 11.5px;
    color: var(--text-secondary);
    font-variant-numeric: tabular-nums;
  }
  .chip.clickable { cursor: pointer; }
  .chip.clickable:hover { border-color: var(--border-strong); color: var(--text-primary); }
  .chip.expiring { color: var(--warning); }
  .chip.warn { color: var(--warning); border-color: rgba(224, 164, 58, 0.3); }
  .ttl-edit { display: inline-flex; align-items: center; gap: 4px; color: var(--text-muted); }
  .ttl-edit .input { width: 110px; }

  .toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    padding: 6px 14px;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }
  .spacer { flex: 1; }
  .tools {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: 6px;
    margin-left: auto;
  }
  .exporting { font-variant-numeric: tabular-nums; }
  .filter {
    display: flex;
    align-items: center;
    gap: 6px;
    height: 26px;
    flex: 1 1 160px;
    min-width: 140px;
    max-width: 320px;
    padding: 0 4px 0 8px;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-input);
    color: var(--text-muted);
  }
  .filter:focus-within { border-color: var(--border-focus); }
  .filter input { flex: 1; min-width: 0; border: none; outline: none; background: none; color: var(--text-primary); font-size: 12px; }
  .filter input::placeholder { color: var(--text-faint); }
  .matches { font-size: 10.5px; color: var(--accent-text); white-space: nowrap; }
  .matches.none { color: var(--error); }
  .icon-btn.tiny { width: 18px; height: 18px; }
  .seg { display: flex; padding: 2px; gap: 1px; background: var(--bg-raised); border-radius: var(--radius-sm); }
  .seg button {
    border: none;
    background: none;
    color: var(--text-muted);
    font-size: 11px;
    padding: 1px 8px;
    border-radius: 3px;
    cursor: pointer;
  }
  .seg button.on { background: var(--bg-active); color: var(--text-primary); }

  .body {
    flex: 1;
    min-height: 0;
    overflow: auto;
    padding: 12px 14px 16px;
    display: flex;
    flex-direction: column;
  }

  .code {
    flex: 1;
    margin: 0;
    padding: 12px 14px;
    background: var(--bg-panel);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.6;
    white-space: pre;
    overflow: auto;
    tab-size: 2;
    color: var(--text-primary);
  }
  .code.wrap { white-space: pre-wrap; word-break: break-all; }
  .code :global(.j-key) { color: #8cb4ff; }
  .code :global(.j-str) { color: #a5c98a; }
  .code :global(.j-num) { color: #d9a86c; }
  .code :global(.j-bool) { color: #c39ad8; }
  .code :global(.j-null) { color: var(--text-muted); font-style: italic; }
  .kd :global(mark) {
    background: rgba(224, 164, 58, 0.3);
    color: inherit;
    border-radius: 2px;
    box-shadow: 0 0 0 1px rgba(224, 164, 58, 0.5);
  }

  .editor { flex: 1; display: flex; flex-direction: column; gap: 8px; min-height: 0; }
  .code-area {
    flex: 1;
    min-height: 200px;
    padding: 12px 14px;
    background: var(--bg-input);
    border: 1px solid var(--border-focus);
    border-radius: var(--radius-md);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.6;
    resize: none;
    outline: none;
    tab-size: 2;
  }
  .editor-bar { display: flex; align-items: center; gap: 6px; }
  .hint { font-size: 11px; color: var(--text-muted); margin-right: 4px; }

  /* collection table */
  .table {
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    overflow: hidden;
  }
  .thead, .tr {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    padding: 0 8px 0 12px;
  }
  .thead {
    height: 28px;
    align-items: center;
    background: var(--bg-raised);
    border-bottom: 1px solid var(--border);
    font-size: 11px;
    font-weight: 500;
    color: var(--text-muted);
    position: sticky;
    top: 0;
  }
  .tr {
    min-height: 30px;
    border-bottom: 1px solid var(--border);
    cursor: default;
  }
  .tr:last-of-type { border-bottom: none; }
  .tr:hover { background: var(--bg-hover); }
  .tr.open { background: var(--bg-raised); }
  .tr.editing { padding-top: 4px; padding-bottom: 4px; align-items: flex-start; background: var(--bg-raised); }
  .tr.editing textarea { resize: vertical; min-height: 26px; padding: 4px 8px; }

  .c-a { width: 32%; min-width: 120px; flex-shrink: 0; }
  .c-b { flex: 1; min-width: 0; }
  .c-idx { width: 44px; flex-shrink: 0; font-variant-numeric: tabular-nums; }
  .c-score { width: 120px; flex-shrink: 0; }
  .c-act { display: flex; gap: 1px; flex-shrink: 0; align-self: center; visibility: hidden; }
  .thead .c-act { width: 72px; }
  .tr:hover .c-act, .tr.editing .c-act, .c-act:has(.armed) { visibility: visible; }
  .cell {
    padding: 6px 0;
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.5;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cell.full { white-space: pre-wrap; word-break: break-all; margin: 0; }
  .num { color: #d9a86c; }
  .muted { color: var(--text-muted); font-family: var(--font-mono); font-size: 11px; padding: 7px 0; }
  .icon-btn.ok:hover { color: var(--success); }
  .icon-btn.armed { background: var(--error); color: #fff; }
  .icon-btn.armed:hover { background: var(--error); color: #fff; }

  .none { padding: 18px; text-align: center; color: var(--text-muted); font-size: 12px; }
  .more { display: flex; justify-content: center; padding-top: 10px; }
  .unsupported {
    display: flex;
    gap: 8px;
    align-items: center;
    padding: 12px;
    color: var(--text-secondary);
    background: var(--bg-panel);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    font-size: 12px;
  }
  /* Read-only (safe) mode */
  .kd.ro .w { display: none !important; }
  .kd.ro .chip.clickable { pointer-events: none; }
</style>
