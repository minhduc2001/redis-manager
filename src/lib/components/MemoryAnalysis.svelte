<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import {
    activeScope,
    isTauriEnvironment,
    loadKeyDetail,
    searchKeys,
    tauriInvoke,
  } from '$lib/stores/redis';
  import { rightPanelTab } from '$lib/stores/ui';
  import { notifyError, notifySuccess, errorText } from '$lib/stores/toast';
  import type {
    MemoryAnalysisOptions,
    MemoryAnalysisProgress,
    MemoryAnalysisReport,
    MemoryTreeNode,
  } from '$lib/types';
  import Icons from './Icons.svelte';

  const PREFS = 'redis-manager-memory-analysis';
  const EVENT = 'memory-analysis';

  // ─── options (persisted) ──────────────────────────────
  let opts: MemoryAnalysisOptions = { pattern: '*', delimiter: ':', max_depth: 3, top_n: 100, gentle: false, group_ids: true };
  try {
    const saved = JSON.parse(localStorage.getItem(PREFS) || 'null');
    if (saved && typeof saved === 'object') opts = { ...opts, ...saved };
  } catch {}
  $: try {
    localStorage.setItem(PREFS, JSON.stringify(opts));
  } catch {}

  // ─── job state ────────────────────────────────────────
  let job: number | null = null;
  let running = false;
  let starting = false;
  let progress: MemoryAnalysisProgress | null = null;
  let report: MemoryAnalysisReport | null = null;
  let error: string | null = null;
  /** Events can arrive before start_memory_analysis returns the job id. */
  const early = new Map<number, MemoryAnalysisProgress>();

  let path: string[] = [];
  let sortBy: 'bytes' | 'keys' = 'bytes';
  let showAllTop = false;

  // Kept as a promise: the component can be destroyed before listen() resolves.
  let listening: Promise<UnlistenFn> | null = null;
  onMount(() => {
    if (!isTauriEnvironment()) return;
    listening = listen<MemoryAnalysisProgress>(EVENT, (e) => onProgress(e.payload));
  });
  onDestroy(() => {
    listening?.then((un) => un()).catch(() => {});
    if (running && job !== null) tauriInvoke('cancel_memory_analysis', { job }).catch(() => {});
  });

  // Results belong to one connection: reset when it changes.
  let connId: string | null = null;
  // (connection id + DB + url: a DB switch invalidates the report too)
  $: if ($activeScope !== connId) {
    if (connId !== null) resetForConnection();
    connId = $activeScope;
  }
  function resetForConnection() {
    if (running && job !== null) tauriInvoke('cancel_memory_analysis', { job }).catch(() => {});
    job = null;
    running = false;
    progress = null;
    report = null;
    error = null;
    path = [];
  }

  async function onProgress(p: MemoryAnalysisProgress) {
    if (job === null || p.job !== job) {
      if (job === null || p.job > job) early.set(p.job, p);
      return;
    }
    progress = p;
    if (!p.done) return;
    running = false;
    if (p.error) {
      error = p.error;
      return;
    }
    try {
      const r = await tauriInvoke<MemoryAnalysisReport>('get_memory_analysis_result', { job: p.job });
      if (r.job !== job) return;
      report = r;
      path = [];
      showAllTop = false;
    } catch (e) {
      error = errorText(e);
    }
  }

  async function start() {
    if (running || starting) return;
    starting = true;
    error = null;
    report = null;
    progress = null;
    early.clear();
    try {
      const options: MemoryAnalysisOptions = {
        ...opts,
        pattern: opts.pattern.trim() || '*',
        max_depth: Number(opts.max_depth),
        top_n: Number(opts.top_n),
      };
      // Never miss the events of a fast job; never adopt a job of another connection / DB.
      await listening;
      const scope = connId;
      const started = await tauriInvoke<number>('start_memory_analysis', { options });
      if (scope !== connId) {
        tauriInvoke('cancel_memory_analysis', { job: started }).catch(() => {});
        return;
      }
      job = started;
      running = true;
      const p = early.get(job);
      early.clear();
      if (p) onProgress(p);
    } catch (e) {
      error = errorText(e);
    } finally {
      starting = false;
    }
  }

  async function cancel() {
    if (job === null) return;
    try {
      await tauriInvoke('cancel_memory_analysis', { job });
    } catch (e) {
      notifyError(e);
    }
  }

  // ─── formatting ───────────────────────────────────────
  function fmtBytes(n: number): string {
    if (!Number.isFinite(n)) return '—';
    if (n < 1024) return `${n} B`;
    const units = ['KB', 'MB', 'GB', 'TB'];
    let v = n / 1024;
    let i = 0;
    while (v >= 1024 && i < units.length - 1) {
      v /= 1024;
      i++;
    }
    return `${v < 10 ? v.toFixed(2) : v < 100 ? v.toFixed(1) : v.toFixed(0)} ${units[i]}`;
  }
  const fmtNum = (n: number) => n.toLocaleString();
  function fmtCompact(n: number): string {
    if (n < 1000) return String(Math.round(n));
    if (n < 1e6) return `${(n / 1e3).toFixed(n < 1e4 ? 1 : 0)}k`;
    return `${(n / 1e6).toFixed(n < 1e7 ? 2 : 1)}M`;
  }
  function fmtDuration(ms: number): string {
    const s = ms / 1000;
    if (s < 60) return `${s.toFixed(s < 10 ? 1 : 0)}s`;
    const m = Math.floor(s / 60);
    return `${m}m ${Math.round(s % 60)}s`;
  }
  const pct = (part: number, whole: number) => (whole > 0 ? (part / whole) * 100 : 0);
  function fmtPct(p: number): string {
    if (p === 0) return '0%';
    if (p < 0.1) return '<0.1%';
    return `${p < 10 ? p.toFixed(1) : p.toFixed(0)}%`;
  }
  function typeClass(t: string) {
    return ['string', 'hash', 'list', 'set', 'zset', 'stream'].includes(t) ? `badge-${t}` : 'badge-unknown';
  }

  // ─── progress ─────────────────────────────────────────
  $: patternAll = (opts.pattern.trim() || '*') === '*';
  $: rate = progress && progress.elapsed_ms > 0 ? progress.scanned / (progress.elapsed_ms / 1000) : 0;
  $: determinate = !!progress && patternAll && progress.total > 0;
  $: progressPct = determinate && progress ? Math.min(99.5, pct(progress.scanned, progress.total)) : 0;
  $: eta = determinate && progress && rate > 0 ? Math.max(0, (progress.total - progress.scanned) / rate) * 1000 : null;

  // ─── drill-down ───────────────────────────────────────
  $: root = report?.root ?? null;
  $: trail = buildTrail(root, path);
  $: current = trail.length ? trail[trail.length - 1] : null;
  $: rows = current ? [...current.children].sort((a, b) => (sortBy === 'bytes' ? b.bytes - a.bytes || b.keys - a.keys : b.keys - a.keys || b.bytes - a.bytes)) : [];
  $: totalBytes = root?.bytes ?? 0;

  function buildTrail(r: MemoryTreeNode | null, p: string[]): MemoryTreeNode[] {
    if (!r) return [];
    const out = [r];
    let n = r;
    for (const name of p) {
      const next = n.children.find((c) => c.kind === 'prefix' && c.name === name);
      if (!next) break;
      out.push(next);
      n = next;
    }
    return out;
  }
  const drillable = (n: MemoryTreeNode) => n.kind === 'prefix' && n.children.length > 0;
  function open(n: MemoryTreeNode) {
    if (drillable(n)) path = [...path, n.name];
  }
  function crumbLabel(n: MemoryTreeNode, i: number) {
    return i === 0 ? 'All keys' : `${n.name || '(empty)'}${report?.options.delimiter ?? ''}`;
  }
  function rowLabel(n: MemoryTreeNode) {
    if (n.kind !== 'prefix') return n.name;
    return `${n.name === '' ? '(empty)' : n.name}${report?.options.delimiter ?? ''}`;
  }
  function showKeys(n: MemoryTreeNode) {
    if (!n.pattern) return;
    searchKeys(n.pattern, 'prefix');
  }

  // ─── top keys ─────────────────────────────────────────
  $: topKeys = report?.top_keys ?? [];
  $: topShown = showAllTop ? topKeys : topKeys.slice(0, 25);
  $: multiNode = (report?.nodes.length ?? 0) > 1;
  function openKey(key: string) {
    loadKeyDetail(key);
    rightPanelTab.set('detail');
  }

  // ─── CSV ──────────────────────────────────────────────
  function csvCell(v: string | number): string {
    const s = String(v);
    return /[",\n\r]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
  }
  function csv(rowsOut: (string | number)[][]): string {
    return rowsOut.map((r) => r.map(csvCell).join(',')).join('\n');
  }
  async function copyTreeCsv() {
    if (!root) return;
    const out: (string | number)[][] = [['prefix', 'kind', 'depth', 'keys', 'bytes', 'avg_bytes', 'keys_without_ttl', 'dominant_type', 'percent_of_memory']];
    const walk = (n: MemoryTreeNode, depth: number) => {
      for (const c of n.children) {
        const label = c.kind === 'prefix' ? c.prefix : `${c.prefix}${c.name}`;
        out.push([label, c.kind, depth, c.keys, c.bytes, c.keys ? Math.round(c.bytes / c.keys) : 0, c.no_ttl, c.types[0]?.key_type ?? '', pct(c.bytes, totalBytes).toFixed(3)]);
        walk(c, depth + 1);
      }
    };
    walk(root, 1);
    await navigator.clipboard.writeText(csv(out));
    notifySuccess(`Copied ${out.length - 1} prefix rows as CSV`);
  }
  async function copyTopCsv() {
    const out: (string | number)[][] = [['rank', 'key', 'type', 'bytes', 'has_ttl', 'node']];
    topKeys.forEach((k, i) => out.push([i + 1, k.key, k.key_type, k.bytes, k.no_ttl ? 'no' : 'yes', k.node]));
    await navigator.clipboard.writeText(csv(out));
    notifySuccess(`Copied ${topKeys.length} keys as CSV`);
  }

  function onOptKey(e: KeyboardEvent) {
    if (e.key === 'Enter') {
      e.preventDefault();
      start();
    }
  }
</script>

<div class="ma">
  <!-- ─── Controls ─────────────────────────────── -->
  <div class="controls">
    <label class="ctl grow" title="SCAN MATCH pattern">
      <span>Pattern</span>
      <input class="input input-mono input-sm" bind:value={opts.pattern} placeholder="*" spellcheck="false" disabled={running} on:keydown={onOptKey} />
    </label>
    <label class="ctl" title="Separator between key segments">
      <span>Delimiter</span>
      <input class="input input-mono input-sm delim" bind:value={opts.delimiter} maxlength="8" spellcheck="false" disabled={running} on:keydown={onOptKey} />
    </label>
    <label class="ctl" title="Prefix levels to aggregate">
      <span>Depth</span>
      <select class="input input-sm sel" bind:value={opts.max_depth} disabled={running}>
        {#each [1, 2, 3, 4, 5, 6] as d}<option value={d}>{d}</option>{/each}
      </select>
    </label>
    <label class="ctl" title="Biggest keys to keep">
      <span>Top</span>
      <select class="input input-sm sel" bind:value={opts.top_n} disabled={running}>
        {#each [50, 100, 250, 500, 1000] as n}<option value={n}>{n}</option>{/each}
      </select>
    </label>
    <button class="toggle" on:click={() => (opts.group_ids = !opts.group_ids)} disabled={running} title="Group numeric, UUID and long hex segments as * (user:123:cart becomes user:*:cart)">
      <span class="cb" class:on={opts.group_ids}>{#if opts.group_ids}<Icons name="check" size={10} strokeWidth={3.5} />{/if}</span>
      Group IDs
    </button>
    <button class="toggle" on:click={() => (opts.gentle = !opts.gentle)} disabled={running} title="Smaller batches with pauses that grow when the server is slow. Use on busy production servers.">
      <span class="cb" class:on={opts.gentle}>{#if opts.gentle}<Icons name="check" size={10} strokeWidth={3.5} />{/if}</span>
      Gentle
    </button>
    <span class="spacer"></span>
    {#if running}
      <button class="btn btn-sm" on:click={cancel}><Icons name="stop" size={12} /> Cancel</button>
    {:else}
      <button class="btn btn-sm btn-primary" on:click={start} disabled={starting}>
        <Icons name="play" size={12} /> {report ? 'Analyze again' : 'Analyze'}
      </button>
    {/if}
  </div>

  <div class="scroll">
    <!-- ─── Progress ───────────────────────────── -->
    {#if running || (starting && !report)}
      <div class="progress-box">
        <div class="bar" class:indeterminate={!determinate}>
          <div class="fill" style="width: {determinate ? progressPct : 30}%"></div>
        </div>
        <div class="pstats">
          {#if progress}
            <span><strong>{fmtNum(progress.scanned)}</strong>{#if determinate} / {fmtNum(progress.total)}{/if} keys{#if !patternAll} matching{/if}</span>
            <span>{fmtBytes(progress.bytes)}</span>
            <span>{fmtDuration(progress.elapsed_ms)}</span>
            <span>{fmtCompact(rate)} keys/s</span>
            {#if eta !== null && progress.scanned > 0}<span>~{fmtDuration(eta)} left</span>{/if}
            {#if progress.nodes_total > 1}<span>{progress.nodes_done}/{progress.nodes_total} nodes done</span>{/if}
          {:else}
            <span>Starting…</span>
          {/if}
        </div>
      </div>
    {/if}

    {#if error}
      <div class="notice error"><Icons name="alert" size={13} /> <span>{error}</span></div>
    {/if}

    {#if !report && !running && !starting && !error}
      <div class="empty">
        <Icons name="bars" size={28} strokeWidth={1.5} />
        <p>Find what is using memory</p>
        <span class="sub">
          Walks every key with SCAN and MEMORY USAGE in small batches (cluster: every master), then groups the result by key prefix.
          Turn on <em>Gentle</em> for busy production servers.
        </span>
      </div>
    {/if}

    <!-- ─── Results ────────────────────────────── -->
    {#if report && root}
      {#if report.cancelled}
        <div class="notice warn"><Icons name="info" size={13} /> Cancelled: partial results for the {fmtNum(report.scanned)} keys scanned so far.</div>
      {/if}
      {#each report.errors as e}
        <div class="notice error"><Icons name="alert" size={13} /> <span>{e}</span></div>
      {/each}

      <div class="summary">
        <div class="stat"><span class="k">Memory</span><span class="v">{fmtBytes(report.bytes)}</span></div>
        <div class="stat"><span class="k">Keys</span><span class="v">{fmtNum(report.analysed)}</span></div>
        <div class="stat"><span class="k">Avg size</span><span class="v">{fmtBytes(report.analysed ? Math.round(report.bytes / report.analysed) : 0)}</span></div>
        <div class="stat"><span class="k">Without TTL</span><span class="v">{fmtPct(pct(root.no_ttl, root.keys))}</span></div>
        <div class="stat"><span class="k">Took</span><span class="v">{fmtDuration(report.elapsed_ms)}</span></div>
        <div class="stat" title={report.nodes.join('\n')}><span class="k">{report.nodes.length > 1 ? 'Masters' : 'Server'}</span><span class="v">{report.nodes.length > 1 ? report.nodes.length : report.nodes[0]}</span></div>
      </div>
      {#if report.vanished > 0 || report.folded_keys > 0 || report.options.pattern !== '*'}
        <div class="footnote">
          {#if report.options.pattern !== '*'}Pattern <code>{report.options.pattern}</code> ({fmtNum(report.analysed)} of {fmtNum(report.total)} keys). {/if}
          {#if report.vanished > 0}{fmtNum(report.vanished)} keys expired or were deleted during the scan. {/if}
          {#if report.folded_keys > 0}{fmtNum(report.folded_keys)} keys are grouped under “(other)” because a level had too many distinct prefixes.{/if}
        </div>
      {/if}

      <section class="section">
        <div class="section-head">
          <nav class="crumbs" aria-label="Prefix path">
            {#each trail as n, i}
              {#if i > 0}<Icons name="chevron-right" size={11} />{/if}
              {#if i < trail.length - 1}
                <button class="crumb" on:click={() => (path = path.slice(0, i))}>{crumbLabel(n, i)}</button>
              {:else}
                <span class="crumb here">{crumbLabel(n, i)}</span>
              {/if}
            {/each}
          </nav>
          <span class="spacer"></span>
          <div class="seg" role="group" aria-label="Sort by">
            <button class:on={sortBy === 'bytes'} on:click={() => (sortBy = 'bytes')}>Memory</button>
            <button class:on={sortBy === 'keys'} on:click={() => (sortBy = 'keys')}>Keys</button>
          </div>
          <button class="btn btn-sm btn-ghost" on:click={copyTreeCsv} title="Copy every prefix (all levels) as CSV"><Icons name="copy" size={12} /> CSV</button>
        </div>

        {#if current && current !== root}
          <div class="current-line">
            <span class="mono">{current.prefix}</span>
            <span>{fmtBytes(current.bytes)} · {fmtNum(current.keys)} keys · {fmtPct(pct(current.bytes, totalBytes))} of memory</span>
          </div>
        {/if}

        <div class="ptable">
          <div class="pthead">
            <span class="c-name">Prefix</span>
            <button class="c-pct sortable opt-pct" class:on={sortBy === 'bytes'} on:click={() => (sortBy = 'bytes')}>% memory</button>
            <button class="c-num sortable" class:on={sortBy === 'keys'} on:click={() => (sortBy = 'keys')}>Keys</button>
            <button class="c-num sortable" class:on={sortBy === 'bytes'} on:click={() => (sortBy = 'bytes')}>Memory</button>
            <span class="c-num opt-avg">Avg</span>
            <span class="c-num opt-ttl" title="Keys without an expiry">No TTL</span>
            <span class="c-type">Type</span>
            <span class="c-act"></span>
          </div>
          {#each rows as n (n.kind + ':' + n.name)}
            {@const p = pct(n.bytes, totalBytes)}
            <!-- svelte-ignore a11y_click_events_have_key_events -->
            <!-- svelte-ignore a11y_no_static_element_interactions -->
            <div class="ptr" class:drill={drillable(n)} on:click={() => open(n)} title={drillable(n) ? 'Open' : ''}>
              <span class="c-name">
                <span class="nm" class:pseudo={n.kind !== 'prefix'}>
                  {#if drillable(n)}<Icons name="folder" size={12} />{:else if n.kind === 'prefix'}<Icons name="folder" size={12} className="dim" />{:else}<Icons name="layers" size={12} className="dim" />{/if}
                  <span class="label mono" title={n.kind === 'prefix' ? n.prefix : n.name}>{rowLabel(n)}</span>
                </span>
                <span class="track" title="{fmtPct(p)} of memory"><span class="fill" style="width: {Math.max(p, 0.3)}%"></span></span>
              </span>
              <span class="c-pct num opt-pct">{fmtPct(p)}</span>
              <span class="c-num num">{fmtNum(n.keys)}</span>
              <span class="c-num num strong">{fmtBytes(n.bytes)}</span>
              <span class="c-num num muted opt-avg">{fmtBytes(n.keys ? Math.round(n.bytes / n.keys) : 0)}</span>
              <span class="c-num num opt-ttl" class:muted={n.no_ttl === 0}>{fmtPct(pct(n.no_ttl, n.keys))}</span>
              <span class="c-type">
                {#if n.types[0]}<span class="type-tag {typeClass(n.types[0].key_type)}" title={n.types.map((t) => `${t.key_type}: ${fmtNum(t.keys)} keys, ${fmtBytes(t.bytes)}`).join('\n')}>{n.types[0].key_type}</span>{/if}
              </span>
              <span class="c-act">
                {#if n.pattern && n.kind === 'prefix'}
                  <button class="icon-btn" on:click|stopPropagation={() => showKeys(n)} title="Show these keys in the key list ({n.pattern})"><Icons name="search" size={12} /></button>
                {/if}
              </span>
            </div>
          {/each}
          {#if rows.length === 0}
            <div class="none">No keys</div>
          {/if}
        </div>
      </section>

      <section class="section">
        <div class="section-head">
          <span class="title">Biggest keys</span>
          <span class="muted small">top {fmtNum(topKeys.length)}</span>
          <span class="spacer"></span>
          <button class="btn btn-sm btn-ghost" on:click={copyTopCsv} disabled={!topKeys.length}><Icons name="copy" size={12} /> CSV</button>
        </div>
        <div class="ptable">
          <div class="pthead">
            <span class="c-rank">#</span>
            <span class="c-name">Key</span>
            <span class="c-type">Type</span>
            <span class="c-num">Memory</span>
            <span class="c-pct opt-pct">% memory</span>
            <span class="c-ttl opt-ttl">TTL</span>
            {#if multiNode}<span class="c-node opt-node">Node</span>{/if}
          </div>
          {#each topShown as k, i (k.key)}
            <!-- svelte-ignore a11y_click_events_have_key_events -->
            <!-- svelte-ignore a11y_no_static_element_interactions -->
            <div class="ptr drill" on:click={() => openKey(k.key)} title="Open {k.key}">
              <span class="c-rank num muted">{i + 1}</span>
              <span class="c-name mono key" title={k.key}>{k.key}</span>
              <span class="c-type"><span class="type-tag {typeClass(k.key_type)}">{k.key_type}</span></span>
              <span class="c-num num strong">{fmtBytes(k.bytes)}</span>
              <span class="c-pct num muted opt-pct">{fmtPct(pct(k.bytes, totalBytes))}</span>
              <span class="c-ttl muted opt-ttl">{k.no_ttl ? 'none' : 'yes'}</span>
              {#if multiNode}<span class="c-node mono muted opt-node">{k.node}</span>{/if}
            </div>
          {/each}
          {#if topKeys.length === 0}<div class="none">No keys</div>{/if}
        </div>
        {#if topKeys.length > topShown.length}
          <div class="more"><button class="btn btn-sm" on:click={() => (showAllTop = true)}>Show all {fmtNum(topKeys.length)}</button></div>
        {/if}
      </section>
    {/if}
  </div>
</div>

<style>
  .ma { display: flex; flex-direction: column; height: 100%; min-height: 0; background: var(--bg-app); container-type: inline-size; }

  .controls {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: 8px 10px;
    padding: 10px 14px;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }
  .ctl { display: flex; flex-direction: column; gap: 3px; font-size: 10.5px; color: var(--text-muted); }
  .ctl.grow { flex: 1 1 160px; min-width: 120px; }
  .ctl .delim { width: 56px; }
  .ctl .sel { width: 64px; padding-right: 2px; }
  .toggle {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 26px;
    padding: 0 4px;
    border: none;
    background: none;
    color: var(--text-secondary);
    font-size: 12px;
    cursor: pointer;
  }
  .toggle:hover:not(:disabled) { color: var(--text-primary); }
  .toggle:disabled { opacity: 0.5; cursor: default; }
  .spacer { flex: 1; }

  .scroll { flex: 1; min-height: 0; overflow: auto; padding: 12px 14px 18px; display: flex; flex-direction: column; gap: 12px; }

  .progress-box { display: flex; flex-direction: column; gap: 6px; }
  .bar { position: relative; height: 4px; border-radius: 2px; background: var(--bg-active); overflow: hidden; }
  .bar .fill { height: 100%; background: var(--accent); border-radius: 2px; transition: width 0.25s linear; }
  .bar.indeterminate .fill { position: absolute; animation: slide 1.2s ease-in-out infinite; }
  @keyframes slide {
    from { left: -30%; }
    to { left: 100%; }
  }
  .pstats { display: flex; flex-wrap: wrap; gap: 4px 14px; font-size: 11.5px; color: var(--text-secondary); font-variant-numeric: tabular-nums; }
  .pstats strong { color: var(--text-primary); font-weight: 500; }

  .notice { display: flex; align-items: flex-start; gap: 8px; padding: 8px 10px; border-radius: var(--radius-md); font-size: 12px; line-height: 1.45; }
  .notice.error { color: var(--error); background: var(--error-weak); }
  .notice.warn { color: var(--warning); background: var(--warning-weak); }

  .empty { flex: 1; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 8px; color: var(--text-muted); text-align: center; padding: 30px 20px; }
  .empty p { font-size: 13px; color: var(--text-secondary); }
  .empty .sub { max-width: 420px; font-size: 11.5px; line-height: 1.55; }

  .summary {
    display: flex;
    flex-wrap: wrap;
    gap: 1px;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--border);
    overflow: hidden;
  }
  .stat { flex: 1 1 100px; display: flex; flex-direction: column; gap: 2px; padding: 8px 10px; background: var(--bg-panel); min-width: 0; }
  .stat .k { font-size: 10.5px; color: var(--text-muted); }
  .stat .v { font-size: 13px; color: var(--text-primary); font-variant-numeric: tabular-nums; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .footnote { font-size: 11.5px; color: var(--text-muted); line-height: 1.5; margin-top: -4px; }
  .footnote code { font-family: var(--font-mono); color: var(--text-secondary); }

  .section { display: flex; flex-direction: column; gap: 6px; }
  .section-head { display: flex; align-items: center; gap: 8px; min-height: 26px; }
  .title { font-size: 12px; font-weight: 500; color: var(--text-primary); }
  .small { font-size: 11px; }
  .crumbs { display: flex; align-items: center; gap: 2px; flex-wrap: wrap; min-width: 0; color: var(--text-muted); }
  .crumb { border: none; background: none; padding: 2px 4px; border-radius: var(--radius-sm); font-family: var(--font-mono); font-size: 12px; color: var(--text-secondary); cursor: pointer; }
  .crumb:hover { background: var(--bg-hover); color: var(--text-primary); }
  .crumb.here { color: var(--text-primary); cursor: default; font-weight: 500; }
  .crumbs .crumb:first-child { font-family: var(--font-sans); }
  .current-line { display: flex; justify-content: space-between; gap: 10px; font-size: 11.5px; color: var(--text-muted); }
  .current-line .mono { color: var(--text-secondary); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

  .seg { display: flex; padding: 2px; gap: 1px; background: var(--bg-raised); border-radius: var(--radius-sm); }
  .seg button { border: none; background: none; color: var(--text-muted); font-size: 11px; padding: 1px 8px; border-radius: 3px; cursor: pointer; }
  .seg button.on { background: var(--bg-active); color: var(--text-primary); }

  .ptable { border: 1px solid var(--border); border-radius: var(--radius-md); background: var(--bg-panel); overflow: hidden; }
  .pthead, .ptr { display: flex; align-items: center; gap: 10px; padding: 0 8px 0 12px; }
  .pthead { height: 28px; background: var(--bg-raised); border-bottom: 1px solid var(--border); font-size: 11px; font-weight: 500; color: var(--text-muted); }
  .sortable { border: none; background: none; padding: 0; font: inherit; color: inherit; cursor: pointer; text-align: right; }
  .sortable:hover, .sortable.on { color: var(--text-primary); }
  .ptr { min-height: 34px; border-bottom: 1px solid var(--border); font-size: 12px; }
  .ptr:last-of-type { border-bottom: none; }
  .ptr:hover { background: var(--bg-hover); }
  .ptr.drill { cursor: pointer; }

  .c-name { flex: 1; min-width: 120px; display: flex; flex-direction: column; gap: 3px; justify-content: center; }
  .c-pct { width: 64px; flex-shrink: 0; text-align: right; }
  .c-num { width: 76px; flex-shrink: 0; text-align: right; }
  .c-type { width: 54px; flex-shrink: 0; display: flex; justify-content: flex-start; }
  .c-act { width: 24px; flex-shrink: 0; display: flex; justify-content: flex-end; visibility: hidden; }
  .ptr:hover .c-act { visibility: visible; }
  .c-rank { width: 28px; flex-shrink: 0; }
  .c-ttl { width: 38px; flex-shrink: 0; font-size: 11px; }
  .c-node { width: 130px; flex-shrink: 0; font-size: 11px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .pthead .c-name { display: block; }
  /* Narrow panel: drop secondary columns so the name keeps its room. */
  @container (max-width: 640px) {
    .opt-avg, .opt-node { display: none; }
  }
  @container (max-width: 540px) {
    .opt-ttl, .opt-pct { display: none; }
    .c-num { width: 66px; }
    .pthead, .ptr { gap: 8px; }
  }

  .nm { display: flex; align-items: center; gap: 6px; min-width: 0; color: var(--text-secondary); }
  .nm .label { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--text-primary); }
  .nm.pseudo .label { color: var(--text-muted); font-style: italic; font-family: var(--font-sans); }
  .nm :global(.dim) { opacity: 0.45; }
  .track { display: block; height: 3px; border-radius: 2px; background: var(--bg-active); overflow: hidden; }
  .track .fill { display: block; height: 100%; background: var(--accent); border-radius: 2px; }
  .key { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; display: block; }

  .num { font-variant-numeric: tabular-nums; }
  .strong { color: var(--text-primary); }
  .muted { color: var(--text-muted); }
  .mono { font-family: var(--font-mono); }
  .none { padding: 16px; text-align: center; color: var(--text-muted); font-size: 12px; }
  .more { display: flex; justify-content: center; padding-top: 4px; }
</style>
