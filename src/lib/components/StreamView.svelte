<script lang="ts">
  import { tick } from 'svelte';
  import type { KeyDetail, StreamData, StreamEntry } from '$lib/types';
  import { addStreamEntry, deleteStreamEntry, loadOlderStreamEntries } from '$lib/stores/redis';
  import { notifySuccess } from '$lib/stores/toast';
  import Icons from './Icons.svelte';

  export let detail: KeyDetail;
  /** Filter text from the KeyDetail toolbar. */
  export let filter = '';
  /** Add-entry form visibility (toggled by the KeyDetail toolbar). */
  export let adding = false;
  export let readOnly = false;

  const MAX_CELL = 160;

  $: data = (detail.value.type === 'Stream' ? detail.value.data : null) as StreamData | null;
  $: q = filter.trim().toLowerCase();
  $: rows = data ? (q ? data.entries.filter((e) => matches(e, q)) : data.entries) : [];

  // ─── per-key state ────────────────────────────────────
  let lastKey = '';
  let expanded: string | null = null;
  let armed: string | null = null;
  let armTimer: ReturnType<typeof setTimeout>;
  let groupsOpen = true;
  let loadingOlder = false;
  let addRows: { f: string; v: string }[] = [{ f: '', v: '' }];
  let maxlen = '';
  let saving = false;

  $: if (detail.key !== lastKey) {
    lastKey = detail.key;
    expanded = null;
    armed = null;
    adding = false;
  }
  $: if (readOnly && adding) adding = false;

  // Fresh form each time it opens.
  let wasAdding = false;
  $: if (adding !== wasAdding) {
    wasAdding = adding;
    if (adding) {
      addRows = [{ f: '', v: '' }];
      maxlen = '';
      focusField(0);
    }
  }

  // ─── helpers ──────────────────────────────────────────
  const esc = (s: string) =>
    (s ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
  const reEsc = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  /** Match on the raw text, then escape each piece (never matches inside an entity like &amp;). */
  function hl(text: string, q: string): string {
    if (!q) return esc(text);
    return (text ?? '')
      .split(new RegExp(`(${reEsc(q)})`, 'gi'))
      .map((part, i) => (i % 2 ? `<mark>${esc(part)}</mark>` : esc(part)))
      .join('');
  }
  function matches(e: StreamEntry, query: string) {
    return e.id.includes(query) || e.fields.some(([f, v]) => f.toLowerCase().includes(query) || v.toLowerCase().includes(query));
  }
  function clip(s: string) {
    return s.length > MAX_CELL ? s.slice(0, MAX_CELL) + '…' : s;
  }
  function compact(e: StreamEntry): string {
    return e.fields.map(([f, v]) => `<span class="f">${hl(f, filter.trim())}</span>=${hl(clip(v), filter.trim())}`).join('<span class="sep">  </span>');
  }
  function idTime(id: string): string {
    const ms = Number(id.split('-')[0]);
    if (!Number.isFinite(ms)) return '';
    const d = new Date(ms);
    const p = (n: number, w = 2) => String(n).padStart(w, '0');
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}.${p(d.getMilliseconds(), 3)}`;
  }
  function parseMaybeJson(v: string): unknown {
    const t = v.trim();
    if (t[0] === '{' || t[0] === '[') {
      try {
        return JSON.parse(t);
      } catch {}
    }
    return v;
  }
  /** Fields as an object (JSON values expanded); an array of pairs when a field repeats. */
  function entryObject(e: StreamEntry): unknown {
    const names = new Set(e.fields.map(([f]) => f));
    if (names.size !== e.fields.length) return e.fields.map(([f, v]) => [f, parseMaybeJson(v)]);
    return Object.fromEntries(e.fields.map(([f, v]) => [f, parseMaybeJson(v)]));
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
  async function copy(text: string, what: string) {
    await navigator.clipboard.writeText(text);
    notifySuccess(what);
  }

  // ─── actions ──────────────────────────────────────────
  function arm(id: string, fn: () => void) {
    clearTimeout(armTimer);
    if (armed === id) {
      armed = null;
      fn();
      return;
    }
    armed = id;
    armTimer = setTimeout(() => (armed = null), 2500);
  }

  async function focusField(i: number) {
    await tick();
    (document.getElementById(`sv-f-${i}`) as HTMLInputElement | null)?.focus();
  }
  function addRow() {
    addRows = [...addRows, { f: '', v: '' }];
    focusField(addRows.length - 1);
  }
  function removeRow(i: number) {
    addRows = addRows.length > 1 ? addRows.filter((_, j) => j !== i) : [{ f: '', v: '' }];
  }
  $: validRows = addRows.filter((r) => r.f.trim() !== '');
  $: maxlenNum = maxlen.trim() === '' ? undefined : Number(maxlen);
  $: maxlenOk = maxlenNum === undefined || (Number.isInteger(maxlenNum) && maxlenNum > 0);

  async function save() {
    if (!validRows.length || !maxlenOk || saving) return;
    saving = true;
    const ok = await addStreamEntry(detail.key, validRows.map((r) => [r.f.trim(), r.v] as [string, string]), maxlenNum);
    saving = false;
    if (ok) adding = false;
  }
  function formKeydown(e: KeyboardEvent, i: number, isValue: boolean) {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      adding = false;
    } else if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      save();
    } else if (e.key === 'Enter' && isValue && i === addRows.length - 1) {
      e.preventDefault();
      addRow();
    }
  }

  async function older() {
    if (loadingOlder) return;
    loadingOlder = true;
    await loadOlderStreamEntries(detail.key);
    loadingOlder = false;
  }

  function lagText(lag: number | null, entriesRead: number | null) {
    if (lag !== null) return lag.toLocaleString();
    return entriesRead === null ? '—' : '?';
  }
</script>

{#if data}
  <div class="sv">
    <div class="facts">
      <div class="fact"><span class="k">Entries</span><span class="v">{data.length.toLocaleString()}</span></div>
      <div class="fact"><span class="k">First ID</span><span class="v mono selectable">{data.first_id ?? '—'}</span></div>
      <div class="fact"><span class="k">Last ID</span><span class="v mono selectable">{data.last_id ?? '—'}</span></div>
      {#if data.last_generated_id && data.last_generated_id !== data.last_id}
        <div class="fact" title="Last ID generated by XADD (entries after it may have been deleted)">
          <span class="k">Last generated</span><span class="v mono selectable">{data.last_generated_id}</span>
        </div>
      {/if}
      <div class="fact"><span class="k">Groups</span><span class="v">{data.groups.length}</span></div>
    </div>

    {#if data.groups.length}
      <section class="block">
        <button class="block-head" on:click={() => (groupsOpen = !groupsOpen)} aria-expanded={groupsOpen}>
          <Icons name={groupsOpen ? 'chevron-down' : 'chevron-right'} size={12} />
          Consumer groups <span class="count">{data.groups.length}</span>
        </button>
        {#if groupsOpen}
          <div class="grid groups">
            <div class="gh">Group</div>
            <div class="gh num">Consumers</div>
            <div class="gh num">Pending</div>
            <div class="gh">Last delivered</div>
            <div class="gh num" title="Entries not yet delivered to the group (Redis 7+)">Lag</div>
            {#each data.groups as g (g.name)}
              <div class="gc mono selectable" title={g.name}>{g.name}</div>
              <div class="gc num">{g.consumers.toLocaleString()}</div>
              <div class="gc num" class:warn={g.pending > 0}>{g.pending.toLocaleString()}</div>
              <div class="gc mono selectable" title={g.last_delivered_id}>{g.last_delivered_id}</div>
              <div class="gc num" class:warn={(g.lag ?? 0) > 0}>{lagText(g.lag, g.entries_read)}</div>
            {/each}
          </div>
        {/if}
      </section>
    {/if}

    {#if adding && !readOnly}
      <section class="block add">
        <div class="add-title">New entry <span class="muted">ID is generated by Redis (*)</span></div>
        {#each addRows as r, i}
          <div class="add-row">
            <input id="sv-f-{i}" class="input input-mono input-sm af" bind:value={r.f} placeholder="field" spellcheck="false" on:keydown={(e) => formKeydown(e, i, false)} />
            <input class="input input-mono input-sm av" bind:value={r.v} placeholder="value" spellcheck="false" on:keydown={(e) => formKeydown(e, i, true)} />
            <button class="icon-btn" on:click={() => removeRow(i)} title="Remove field"><Icons name="minus" size={12} /></button>
          </div>
        {/each}
        <div class="add-bar">
          <button class="btn btn-sm btn-ghost" on:click={addRow}><Icons name="plus" size={12} /> Field</button>
          <label class="maxlen" title="Trim the stream to about this many entries (MAXLEN ~)">
            Cap length
            <input class="input input-mono input-sm" class:bad={!maxlenOk} bind:value={maxlen} placeholder="none" inputmode="numeric" />
          </label>
          <span class="spacer"></span>
          <span class="hint"><kbd>Ctrl</kbd>+<kbd>Enter</kbd></span>
          <button class="btn btn-sm" on:click={() => (adding = false)}>Cancel</button>
          <button class="btn btn-sm btn-primary" on:click={save} disabled={!validRows.length || !maxlenOk || saving}>
            <Icons name="check" size={12} /> Add entry
          </button>
        </div>
      </section>
    {/if}

    <div class="table">
      <div class="thead">
        <span class="c-id">ID</span>
        <span class="c-time">Time</span>
        <span class="c-fields">Fields</span>
        <span class="c-act"></span>
      </div>
      {#each rows as e (e.id)}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div class="tr" class:open={expanded === e.id} on:click={() => (expanded = expanded === e.id ? null : e.id)}>
          <span class="c-id cell mono" title="{e.id}  {idTime(e.id)}">{@html hl(e.id, filter.trim())}</span>
          <span class="c-time cell muted">{idTime(e.id)}</span>
          {#if expanded === e.id}
            <pre class="c-fields cell full selectable">{@html highlightJson(JSON.stringify(entryObject(e), null, 2))}</pre>
          {:else}
            <span class="c-fields cell">{@html compact(e)}</span>
          {/if}
          <span class="c-act">
            <button class="icon-btn" on:click|stopPropagation={() => copy(JSON.stringify(entryObject(e), null, 2), 'Entry copied')} title="Copy fields as JSON">
              <Icons name="copy" size={12} />
            </button>
            <button class="icon-btn" on:click|stopPropagation={() => copy(e.id, 'ID copied')} title="Copy ID"><Icons name="key" size={12} /></button>
            {#if !readOnly}
              <button
                class="icon-btn danger"
                class:armed={armed === e.id}
                on:click|stopPropagation={() => arm(e.id, () => deleteStreamEntry(detail.key, e.id))}
                title={armed === e.id ? 'Click again to delete (XDEL)' : 'Delete entry'}
              >
                <Icons name={armed === e.id ? 'check' : 'trash'} size={12} />
              </button>
            {/if}
          </span>
        </div>
      {/each}
      {#if rows.length === 0}
        <div class="none">{q ? `No loaded entry matches “${filter}”` : 'Empty stream'}</div>
      {/if}
    </div>

    <div class="foot">
      <span class="muted">
        {#if q}{rows.length.toLocaleString()} match{rows.length === 1 ? '' : 'es'} in {/if}{data.entries.length.toLocaleString()} of {data.length.toLocaleString()} loaded, newest first
      </span>
      {#if data.next_before}
        <button class="btn btn-sm" on:click={older} disabled={loadingOlder}>
          {#if loadingOlder}<span class="animate-spin"><Icons name="refresh" size={12} /></span>{/if}
          Load older
        </button>
      {/if}
    </div>
  </div>
{/if}

<style>
  .sv { display: flex; flex-direction: column; gap: 10px; container-type: inline-size; min-width: 0; }
  .facts {
    display: flex;
    flex-wrap: wrap;
    gap: 1px;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--border);
    overflow: hidden;
  }
  .fact {
    flex: 1 1 120px;
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 7px 10px;
    background: var(--bg-panel);
    min-width: 0;
  }
  .fact .k { font-size: 10.5px; color: var(--text-muted); }
  .fact .v { font-size: 12px; color: var(--text-primary); font-variant-numeric: tabular-nums; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

  .block { border: 1px solid var(--border); border-radius: var(--radius-md); background: var(--bg-panel); overflow: hidden; }
  .block-head {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    height: 28px;
    padding: 0 10px;
    border: none;
    background: var(--bg-raised);
    color: var(--text-secondary);
    font-size: 11.5px;
    font-weight: 500;
    cursor: pointer;
    text-align: left;
  }
  .block-head:hover { color: var(--text-primary); }
  .count { color: var(--text-muted); font-weight: 400; }

  .grid.groups {
    display: grid;
    grid-template-columns: minmax(90px, 1.4fr) 76px 70px minmax(110px, 1.2fr) 56px;
    font-size: 12px;
  }
  @container (max-width: 460px) {
    .grid.groups { grid-template-columns: minmax(70px, 1fr) 64px 58px minmax(90px, 1fr) 44px; }
    .gh, .gc { padding-left: 6px; padding-right: 6px; }
  }
  .gh { padding: 5px 10px; font-size: 10.5px; color: var(--text-muted); border-bottom: 1px solid var(--border); }
  .gc { padding: 6px 10px; border-bottom: 1px solid var(--border); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-variant-numeric: tabular-nums; }
  .num { text-align: right; }
  .warn { color: var(--warning); }

  .add { padding: 10px; display: flex; flex-direction: column; gap: 6px; background: var(--bg-raised); }
  .add-title { font-size: 11.5px; color: var(--text-secondary); font-weight: 500; }
  .add-row { display: flex; gap: 6px; align-items: center; }
  .af { width: 32%; min-width: 110px; }
  .av { flex: 1; min-width: 0; }
  .add-bar { display: flex; align-items: center; gap: 6px; margin-top: 2px; }
  .maxlen { display: inline-flex; align-items: center; gap: 6px; font-size: 11px; color: var(--text-muted); }
  .maxlen .input { width: 90px; }
  .maxlen .input.bad { border-color: var(--error); }
  .spacer { flex: 1; }
  .hint { font-size: 11px; color: var(--text-muted); margin-right: 4px; }

  .table { border: 1px solid var(--border); border-radius: var(--radius-md); background: var(--bg-panel); overflow: hidden; }
  .thead, .tr { display: flex; align-items: flex-start; gap: 10px; padding: 0 8px 0 12px; }
  .thead {
    height: 28px;
    align-items: center;
    background: var(--bg-raised);
    border-bottom: 1px solid var(--border);
    font-size: 11px;
    font-weight: 500;
    color: var(--text-muted);
  }
  .tr { min-height: 30px; border-bottom: 1px solid var(--border); cursor: default; }
  .tr:last-of-type { border-bottom: none; }
  .tr:hover { background: var(--bg-hover); }
  .tr.open { background: var(--bg-raised); }
  .c-id { width: 168px; flex-shrink: 0; }
  .c-time { width: 150px; flex-shrink: 0; }
  .c-fields { flex: 1; min-width: 100px; }
  /* Narrow panel: the time moves into the ID tooltip. */
  @container (max-width: 560px) {
    .c-time { display: none; }
    .c-id { width: 150px; }
  }
  .c-act { display: flex; gap: 1px; flex-shrink: 0; align-self: center; visibility: hidden; width: 72px; justify-content: flex-end; }
  .tr:hover .c-act, .c-act:has(:global(.armed)) { visibility: visible; }
  .cell {
    padding: 6px 0;
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.5;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cell.muted { font-size: 11px; color: var(--text-muted); padding-top: 7px; }
  .cell.full { white-space: pre-wrap; word-break: break-all; margin: 0; }
  .cell :global(.f) { color: var(--accent-text); }
  .cell :global(.sep) { white-space: pre; }
  .cell :global(.j-key) { color: #8cb4ff; }
  .cell :global(.j-str) { color: #a5c98a; }
  .cell :global(.j-num) { color: #d9a86c; }
  .cell :global(.j-bool) { color: #c39ad8; }
  .cell :global(.j-null) { color: var(--text-muted); font-style: italic; }
  .icon-btn.armed { background: var(--error); color: #fff; }
  .none { padding: 18px; text-align: center; color: var(--text-muted); font-size: 12px; }
  .foot { display: flex; align-items: center; justify-content: space-between; gap: 8px; font-size: 11.5px; }
  .muted { color: var(--text-muted); }
</style>
