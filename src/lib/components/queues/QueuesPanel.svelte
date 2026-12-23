<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { get } from 'svelte/store';
  import { activeConnectionId, activeScope } from '$lib/stores/redis';
  import {
    queues,
    discovery,
    counts,
    countsError,
    selectedQueue,
    showCached,
    discoverQueues,
    stopDiscovery,
    refreshCounts,
    qkey,
    fmtCount,
    relTime,
    type QueueInfo,
    type QueueCounts,
  } from '$lib/stores/queues';
  import Icons from '../Icons.svelte';
  import QueueDetail from './QueueDetail.svelte';

  /** True while the Queues tab is the visible right-panel tab. */
  export let visible = false;

  const REFRESH_MS = 5000;
  type SortKey = 'name' | 'waiting' | 'active' | 'delayed' | 'completed' | 'failed';

  let docVisible = true;
  let filter = '';
  let sortKey: SortKey = 'name';
  let loadedConn: string | null | undefined = undefined;
  const autoScanned = new Set<string>();
  let timer: ReturnType<typeof setInterval> | null = null;
  let refreshing = false;
  let now = Date.now();

  // Connection switch: show that connection's cached list; scan the first time it is viewed.
  $: syncConnection($activeScope, visible);
  function syncConnection(id: string | null, vis: boolean) {
    if (id !== loadedConn) {
      loadedConn = id;
      showCached(id);
    }
    if (vis && id && !autoScanned.has(id)) {
      autoScanned.add(id);
      if (!get(discovery).scannedAt) discoverQueues(true);
    }
  }

  // Live counts while the tab is visible and the window is not hidden.
  $: live = visible && docVisible && !!$activeConnectionId;
  $: live ? startTimer() : stopTimer();
  function startTimer() {
    if (timer) return;
    tick();
    timer = setInterval(tick, REFRESH_MS);
  }
  function stopTimer() {
    if (timer) clearInterval(timer);
    timer = null;
  }
  async function tick() {
    now = Date.now();
    if (refreshing) return;
    refreshing = true;
    try {
      const sel = get(selectedQueue);
      await refreshCounts(sel ? [sel] : undefined);
    } finally {
      refreshing = false;
    }
  }

  // Newly discovered queues get their counts right away.
  let lastLen = 0;
  $: if (live && $queues.length !== lastLen) {
    lastLen = $queues.length;
    if (lastLen > 0 && !refreshing) tick();
  }

  function onVisibility() {
    docVisible = !document.hidden;
  }
  onMount(() => {
    docVisible = !document.hidden;
    document.addEventListener('visibilitychange', onVisibility);
  });
  onDestroy(() => {
    stopTimer();
    if (typeof document !== 'undefined') document.removeEventListener('visibilitychange', onVisibility);
  });

  const waiting = (c?: QueueCounts) => (c ? c.wait + c.paused + c.prioritized : undefined);
  function sortVal(q: QueueInfo, k: SortKey): number {
    const c = $counts[qkey(q)];
    if (!c) return -1;
    if (k === 'waiting') return waiting(c) ?? -1;
    return c[k as 'active' | 'delayed' | 'completed' | 'failed'];
  }

  $: needle = filter.trim().toLowerCase();
  $: rows = $queues
    .filter((q) => !needle || `${q.prefix}:${q.name}`.toLowerCase().includes(needle))
    .sort((a, b) => (sortKey === 'name' ? 0 : sortVal(b, sortKey) - sortVal(a, sortKey)) || a.name.localeCompare(b.name));
  $: failingQueues = $queues.filter((q) => ($counts[qkey(q)]?.failed ?? 0) > 0).length;

  function open(q: QueueInfo) {
    selectedQueue.set(q);
    refreshCounts([q]);
  }
  function back() {
    selectedQueue.set(null);
    tick();
  }
  const sortBy = (k: SortKey) => (sortKey = sortKey === k ? 'name' : k);

  // Responsive columns: the queue name always keeps room; less important
  // counts collapse first (Done, Delayed), then Waiting/Active merge into one cell.
  let pw = 0;
  $: mode = pw === 0 || pw >= 560 ? 'wide' : pw >= 430 ? 'mid' : 'narrow';

  function summary(q: QueueInfo, c?: QueueCounts): string {
    const head = `${q.prefix}:${q.name}${q.version ? ` (${q.version})` : ''}`;
    if (!c) return head;
    return `${head}\nwaiting ${c.wait} · paused ${c.paused} · prioritized ${c.prioritized} · active ${c.active}\ndelayed ${c.delayed} · children ${c.waiting_children} · completed ${c.completed} · failed ${c.failed}`;
  }
</script>

<div class="panel" bind:clientWidth={pw}>
  {#if $selectedQueue}
    {#key qkey($selectedQueue)}
      <QueueDetail queue={$selectedQueue} counts={$counts[qkey($selectedQueue)]} onBack={back} />
    {/key}
  {:else}
    <div class="head">
      <div class="title">
        <Icons name="queue" size={14} />
        <span>Queues</span>
        {#if $queues.length}
          <span class="sub truncate">{$queues.length} found{#if failingQueues}{' · '}<span class="text-error">{failingQueues} failing</span>{/if}</span>
        {/if}
      </div>
      <div class="controls">
        <input class="input input-sm filter" placeholder="Filter queues" bind:value={filter} spellcheck="false" />
        {#if $discovery.running}
          <button class="btn btn-sm" on:click={stopDiscovery} title="Stop scanning">Stop</button>
        {:else}
          <button class="icon-btn" on:click={() => discoverQueues(true)} title="Rescan the keyspace for queues" disabled={!$activeConnectionId}>
            <Icons name="refresh" size={13} />
          </button>
        {/if}
      </div>
    </div>

    <div class="status">
      {#if $discovery.running}
        <span class="animate-spin"><Icons name="refresh" size={11} /></span>
        <span class="truncate">Scanning for BullMQ queues… round {$discovery.rounds}, {$queues.length} found</span>
      {:else if $discovery.scannedAt && !$discovery.complete}
        <Icons name="alert" size={11} />
        <span class="truncate">Scan stopped before covering the whole keyspace.</span>
        <button class="link" on:click={() => discoverQueues(false)}>Continue scan</button>
      {:else if $discovery.scannedAt}
        <span class="truncate" title="Counts refresh every 5 s while this tab is open">Scanned {relTime($discovery.scannedAt, now)} · counts refresh every 5 s</span>
      {/if}
      {#if $countsError}
        <span class="text-error truncate" title={$countsError}>· counts failed: {$countsError}</span>
      {/if}
    </div>

    <div class="table-wrap">
      {#if rows.length}
        <table class={mode}>
          <thead>
            <tr>
              <th class="name"><button class="th" class:on={sortKey === 'name'} on:click={() => (sortKey = 'name')}>Queue</button></th>
              {#if mode === 'narrow'}
                <th class="compact" title="Waiting / Active / Delayed"><button class="th" class:on={sortKey === 'waiting'} on:click={() => sortBy('waiting')}>W / A / D</button></th>
              {:else}
                <th><button class="th" class:on={sortKey === 'waiting'} on:click={() => sortBy('waiting')} title="wait + paused + prioritized">Waiting</button></th>
                <th><button class="th" class:on={sortKey === 'active'} on:click={() => sortBy('active')}>Active</button></th>
              {/if}
              {#if mode === 'wide'}
                <th><button class="th" class:on={sortKey === 'delayed'} on:click={() => sortBy('delayed')}>Delayed</button></th>
                <th><button class="th" class:on={sortKey === 'completed'} on:click={() => sortBy('completed')}>Done</button></th>
              {/if}
              <th><button class="th" class:on={sortKey === 'failed'} on:click={() => sortBy('failed')}>Failed</button></th>
            </tr>
          </thead>
          <tbody>
            {#each rows as q (qkey(q))}
              {@const c = $counts[qkey(q)]}
              <tr on:click={() => open(q)} tabindex="0" on:keydown={(e) => e.key === 'Enter' && open(q)} title={summary(q, c)}>
                <td class="name">
                  <!-- The name gets the whole first line; badges sit with the prefix. -->
                  <div class="n truncate">{q.name}</div>
                  <div class="meta-line">
                    {#if c?.is_paused}<span class="badge badge-warn">paused</span>{/if}
                    {#if q.kind === 'bull'}<span class="badge badge-neutral">bull</span>{/if}
                    <span class="prefix truncate">{q.prefix}{#if q.version}{' · '}{q.version.replace('bullmq:', 'v')}{/if}</span>
                  </div>
                </td>
                {#if mode === 'narrow'}
                  <td class="num compact">{fmtCount(waiting(c))}<span class="sep">/</span><span class:hot={(c?.active ?? 0) > 0}>{fmtCount(c?.active)}</span><span class="sep">/</span>{fmtCount(c?.delayed)}</td>
                {:else}
                  <td class="num">{fmtCount(waiting(c))}</td>
                  <td class="num" class:hot={(c?.active ?? 0) > 0}>{fmtCount(c?.active)}</td>
                {/if}
                {#if mode === 'wide'}
                  <td class="num">{fmtCount(c?.delayed)}</td>
                  <td class="num dim">{fmtCount(c?.completed)}</td>
                {/if}
                <td class="num" class:failed={(c?.failed ?? 0) > 0}>{fmtCount(c?.failed)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {:else if !$discovery.running}
        <div class="empty">
          <Icons name="queue" size={26} strokeWidth={1.5} />
          {#if $queues.length}
            <p>No queue matches “{filter}”.</p>
          {:else if !$activeConnectionId}
            <p>Not connected.</p>
          {:else}
            <p>No BullMQ queues found</p>
            <span class="hint">
              Queues are detected from their <code>&lt;prefix&gt;:&lt;name&gt;:meta</code> hash (BullMQ) or
              <code>:id</code> counter (Bull), e.g. <code>bull:emails:meta</code> or <code>{'{'}wallet_bullmq{'}'}:settlement:meta</code>.
            </span>
            <button class="btn btn-sm" on:click={() => discoverQueues(true)}><Icons name="refresh" size={12} /> Scan again</button>
          {/if}
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .panel {
    height: 100%;
    display: flex;
    flex-direction: column;
    min-height: 0;
    background: var(--bg-app);
  }
  /* Title and controls wrap onto two rows instead of overlapping. */
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 8px;
    padding: 10px 14px 6px;
    flex-shrink: 0;
  }
  .title {
    display: flex;
    align-items: center;
    gap: 8px;
    flex: 1 1 210px;
    min-width: 0;
    font-size: 13px;
    font-weight: 600;
  }
  .sub {
    min-width: 0;
    font-size: 11.5px;
    font-weight: 400;
    color: var(--text-muted);
  }
  .controls {
    display: flex;
    align-items: center;
    gap: 6px;
    flex: 0 1 200px;
    min-width: 160px;
    margin-left: auto;
  }
  .filter { flex: 1; min-width: 0; width: auto; }
  .status {
    display: flex;
    align-items: center;
    gap: 6px;
    min-height: 22px;
    padding: 0 14px 6px;
    font-size: 11px;
    color: var(--text-muted);
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
    white-space: nowrap;
    overflow: hidden;
    min-width: 0;
  }
  .status > :global(svg), .status .link { flex-shrink: 0; }
  .status > .truncate { min-width: 0; }
  .link {
    border: none;
    background: none;
    color: var(--accent-text);
    font-size: 11px;
    cursor: pointer;
    padding: 0;
  }
  .link:hover { text-decoration: underline; }

  .table-wrap {
    flex: 1;
    min-height: 0;
    overflow: auto;
  }
  table {
    width: 100%;
    border-collapse: collapse;
    font-size: 12px;
    table-layout: fixed;
  }
  thead th {
    position: sticky;
    top: 0;
    z-index: 1;
    background: var(--bg-panel);
    border-bottom: 1px solid var(--border);
    text-align: right;
    width: 68px;
    padding: 0;
  }
  table.mid thead th:not(.name) { width: 62px; }
  table.narrow thead th:not(.name) { width: 56px; }
  table.narrow thead th.compact { width: 104px; }
  /* With table-layout: fixed the name column gets what is left; the widths
     above keep it at >= ~150px down to a 310px panel. */
  thead th.name { width: auto; text-align: left; }
  .compact { white-space: nowrap; }
  .sep { margin: 0 3px; color: var(--text-faint); }
  .compact .hot { color: var(--accent-text); }
  .th {
    width: 100%;
    height: 28px;
    padding: 0 10px;
    border: none;
    background: none;
    color: var(--text-muted);
    font-size: 10.5px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.4px;
    text-align: inherit;
    cursor: pointer;
  }
  .th:hover, .th.on { color: var(--text-primary); }
  tbody tr {
    cursor: pointer;
    border-bottom: 1px solid var(--border);
  }
  tbody tr:hover { background: var(--bg-hover); }
  tbody tr:focus-visible { outline: 1px solid var(--border-focus); outline-offset: -1px; }
  td { padding: 6px 10px; vertical-align: middle; }
  td.name { padding-left: 14px; min-width: 0; }
  .meta-line { display: flex; align-items: center; gap: 5px; min-width: 0; margin-top: 1px; }
  .meta-line .badge { height: 14px; font-size: 9px; }
  .prefix { min-width: 0; }
  .n { font-weight: 500; color: var(--text-primary); }
  .prefix {
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--text-muted);
    margin-top: 1px;
  }
  .num {
    text-align: right;
    font-family: var(--font-mono);
    font-size: 11.5px;
    font-variant-numeric: tabular-nums;
    color: var(--text-secondary);
  }
  .num.dim { color: var(--text-muted); }
  .num.hot { color: var(--accent-text); }
  .num.failed {
    color: var(--error);
    background: var(--error-weak);
    font-weight: 600;
  }
  .badge-warn { color: var(--warning); background: var(--warning-weak); }

  .empty {
    height: 100%;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    padding: 24px;
    color: var(--text-muted);
    text-align: center;
  }
  .empty p { font-size: 13px; color: var(--text-secondary); }
  .hint { font-size: 11.5px; max-width: 420px; line-height: 1.6; }
  code {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-secondary);
    background: var(--bg-raised);
    padding: 0 4px;
    border-radius: 3px;
  }
</style>
