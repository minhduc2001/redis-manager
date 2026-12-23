<script lang="ts">
  import { onDestroy, onMount, tick } from 'svelte';
  import { activeReadOnly } from '$lib/stores/redis';
  import { notifyError, notifySuccess, errorText } from '$lib/stores/toast';
  import {
    JOB_STATES,
    listJobs,
    getJob,
    retryJob,
    promoteJob,
    removeJob,
    setPaused,
    cleanJobs,
    refreshCounts,
    fmtCount,
    relTime,
    absTime,
    dueTime,
    type QueueInfo,
    type QueueCounts,
    type JobState,
    type JobSummary,
    type JobPage,
  } from '$lib/stores/queues';
  import Icons from '../Icons.svelte';
  import ConfirmDialog from '../ConfirmDialog.svelte';
  import Modal from '../Modal.svelte';
  import JobPanel from './JobPanel.svelte';

  export let queue: QueueInfo;
  export let counts: QueueCounts | undefined;
  export let onBack: () => void = () => {};

  const PAGE = 50;

  let tab: JobState = counts && counts.failed > 0 ? 'failed' : 'wait';
  let page = 0;
  let data: JobPage | null = null;
  let loading = false;
  let loadError: string | null = null;
  let seq = 0;
  let openId: string | null = null;
  let searchId = '';
  let busy = false;
  let now = Date.now();
  const clock = setInterval(() => (now = Date.now()), 15_000);
  onDestroy(() => clearInterval(clock));

  // Actions only for BullMQ 5 queues (checked again in the backend) and writable connections.
  $: canAct = queue.actions && !$activeReadOnly;
  $: tabCount = counts ? (counts[JOB_STATES.find((s) => s.id === tab)!.count] as number) : undefined;
  $: pages = data ? Math.max(1, Math.ceil(data.total / PAGE)) : 1;
  $: stale = data !== null && tabCount !== undefined && tabCount !== data.total;
  $: isBull = queue.kind === 'bull';
  // Paused / prioritized / waiting-children tabs only appear when they hold jobs
  // (or are selected), which keeps the usual row to five tabs.
  const OPTIONAL: JobState[] = ['paused', 'prioritized', 'waiting-children'];
  $: states = JOB_STATES.filter((s) => {
    if (isBull && (s.id === 'prioritized' || s.id === 'waiting-children')) return false;
    if (!OPTIONAL.includes(s.id) || s.id === tab) return true;
    return !counts || (counts[s.count] as number) > 0;
  });

  // ─── Responsive layout ────────────────────────────────────────────────────
  let dw = 0;
  $: narrow = dw > 0 && dw < 540;
  $: compactTabs = dw > 0 && dw < 720;

  let tabsEl: HTMLDivElement;
  let canLeft = false;
  let canRight = false;
  function updateCues() {
    if (!tabsEl) return;
    canLeft = tabsEl.scrollLeft > 1;
    canRight = tabsEl.scrollLeft + tabsEl.clientWidth < tabsEl.scrollWidth - 1;
  }
  function scrollTabs(dir: number) {
    tabsEl?.scrollBy({ left: dir * tabsEl.clientWidth * 0.6, behavior: 'smooth' });
  }
  /** Keeps the selected state tab fully visible inside the scrolling row. */
  function revealActive() {
    const el = tabsEl?.querySelector<HTMLElement>('.tab.on');
    if (!el) return updateCues();
    const pad = 28; // room for the arrow cue
    const left = el.offsetLeft;
    const right = left + el.offsetWidth;
    if (left - pad < tabsEl.scrollLeft) tabsEl.scrollLeft = Math.max(0, left - pad);
    else if (right + pad > tabsEl.scrollLeft + tabsEl.clientWidth) tabsEl.scrollLeft = right + pad - tabsEl.clientWidth;
    updateCues();
  }
  $: tab, states, compactTabs, dw, tick().then(revealActive);

  let ro: ResizeObserver | null = null;
  onMount(() => {
    ro = new ResizeObserver(updateCues);
    if (tabsEl) ro.observe(tabsEl);
  });
  onDestroy(() => ro?.disconnect());

  $: load(tab, page);

  async function load(state: JobState, p: number) {
    const my = ++seq;
    loading = true;
    try {
      const res = await listJobs(queue, state, p * PAGE, PAGE);
      if (my !== seq) return;
      data = res;
      loadError = null;
      if (res.jobs.length === 0 && p > 0 && res.total > 0) page = Math.max(0, Math.ceil(res.total / PAGE) - 1);
    } catch (e) {
      if (my !== seq) return;
      data = null;
      loadError = errorText(e);
    } finally {
      if (my === seq) loading = false;
    }
  }

  function reload() {
    load(tab, page);
    refreshCounts([queue]);
  }

  function setTab(t: JobState) {
    if (t === tab) return reload();
    tab = t;
    page = 0;
  }

  async function search() {
    const id = searchId.trim();
    if (!id) return;
    try {
      const job = await getJob(queue, id);
      if (!job) notifyError(`Job "${id}" not found in ${queue.name}`);
      else openId = job.id;
    } catch (e) {
      notifyError(e);
    }
  }

  // ─── Actions ──────────────────────────────────────────────────────────────

  /** Bumped after every successful action so the job panel reloads. */
  let rev = 0;

  async function run(label: string, fn: () => Promise<unknown>): Promise<boolean> {
    if (busy) return false;
    busy = true;
    try {
      await fn();
      notifySuccess(label);
      rev += 1;
      reload();
      return true;
    } catch (e) {
      notifyError(e);
      return false;
    } finally {
      busy = false;
    }
  }

  const retry = (j: { id: string }) => run(`Job ${j.id} moved back to waiting`, () => retryJob(queue, j.id));
  const promote = (j: { id: string }) => run(`Job ${j.id} promoted`, () => promoteJob(queue, j.id));

  let confirmRemove: string | null = null;
  async function doRemove() {
    const id = confirmRemove!;
    confirmRemove = null;
    if ((await run(`Job ${id} removed`, () => removeJob(queue, id))) && openId === id) openId = null;
  }

  let confirmPause = false;
  async function doPause() {
    confirmPause = false;
    await run(`Queue ${queue.name} paused`, () => setPaused(queue, true));
  }
  const resume = () => run(`Queue ${queue.name} resumed`, () => setPaused(queue, false));

  let cleanOpen = false;
  let cleanState: 'completed' | 'failed' = 'completed';
  let cleanAge = 24;
  let cleanUnit = 3_600_000;
  let cleanLimit = 1000;
  function openClean() {
    cleanState = tab === 'failed' ? 'failed' : 'completed';
    cleanOpen = true;
  }
  async function doClean() {
    const grace = Math.max(0, Number(cleanAge) || 0) * cleanUnit;
    const limit = Math.max(1, Math.min(100_000, Math.floor(Number(cleanLimit) || 1)));
    cleanOpen = false;
    if (busy) return;
    busy = true;
    try {
      const n = await cleanJobs(queue, cleanState, grace, limit);
      notifySuccess(`Removed ${n.toLocaleString()} ${cleanState} job${n === 1 ? '' : 's'}`);
      reload();
    } catch (e) {
      notifyError(e);
    } finally {
      busy = false;
    }
  }

  function timeCol(j: JobSummary): number | null {
    if (tab === 'delayed') return dueTime(j);
    if (tab === 'completed' || tab === 'failed') return j.finished_on;
    if (tab === 'active') return j.processed_on;
    return j.timestamp;
  }
  $: timeLabel = tab === 'delayed' ? 'Due' : tab === 'completed' || tab === 'failed' ? 'Finished' : tab === 'active' ? 'Started' : 'Created';
  $: actionNote = !queue.actions ? queue.actions_note : $activeReadOnly ? 'Read-only connection: actions are disabled.' : null;
</script>

<div class="detail" bind:clientWidth={dw}>
  <div class="head">
    <div class="id-row">
      <button class="icon-btn" on:click={onBack} title="All queues"><Icons name="arrow-left" size={14} /></button>
      <div class="ident" title="{queue.prefix}:{queue.name} · {queue.version ?? 'version unknown'}">
        <div class="qname">
          <span class="n truncate">{queue.name}</span>
          {#if counts?.is_paused}<span class="badge badge-warn">paused</span>{/if}
          {#if isBull}<span class="badge badge-neutral">bull</span>{/if}
        </div>
        <div class="prefix truncate">{queue.prefix}:{queue.name} · {queue.version ?? 'version unknown'}</div>
      </div>
    </div>
    <div class="tools">
    <form class="search" on:submit|preventDefault={search}>
      <Icons name="search" size={12} />
      <input placeholder="Job id" bind:value={searchId} spellcheck="false" />
    </form>
    {#if canAct}
      {#if counts?.is_paused}
        <button class="btn btn-sm" on:click={resume} disabled={busy} title="Resume processing"><Icons name="play" size={10} /> Resume</button>
      {:else}
        <button class="btn btn-sm" on:click={() => (confirmPause = true)} disabled={busy} title="Pause the queue for every worker"><Icons name="pause" size={11} /> Pause</button>
      {/if}
      <button class="btn btn-sm" on:click={openClean} disabled={busy} title="Remove old completed / failed jobs"><Icons name="eraser" size={12} /> Clean</button>
    {/if}
    <button class="icon-btn" on:click={reload} title="Refresh"><Icons name="refresh" size={13} /></button>
    </div>
  </div>

  {#if actionNote}
    <div class="note"><Icons name="info" size={12} /> <span>{actionNote}</span></div>
  {/if}

  <div class="tabs-wrap">
    {#if canLeft}
      <button class="scroll-cue left" on:click={() => scrollTabs(-1)} title="More states" tabindex="-1"><Icons name="chevron-right" size={12} /></button>
    {/if}
    <div class="tabs" class:compact={compactTabs} role="tablist" bind:this={tabsEl} on:scroll={updateCues}>
      {#each states as s (s.id)}
        {@const n = counts ? (counts[s.count] as number) : undefined}
        <button class="tab" class:on={tab === s.id} role="tab" aria-selected={tab === s.id} on:click={() => setTab(s.id)} title={s.label}>
          {compactTabs ? s.short : s.label}
          <span class="cnt" class:err={s.id === 'failed' && (n ?? 0) > 0} class:zero={!n}>{fmtCount(n)}</span>
        </button>
      {/each}
    </div>
    {#if canRight}
      <button class="scroll-cue right" on:click={() => scrollTabs(1)} title="More states" tabindex="-1"><Icons name="chevron-right" size={12} /></button>
    {/if}
  </div>

  <div class="list">
    {#if loadError}
      <div class="empty text-error">{loadError}</div>
    {:else if data && data.jobs.length === 0}
      <div class="empty">{loading ? 'Loading…' : 'No jobs in this state.'}</div>
    {:else if data}
      <table class:narrow>
        <thead>
          <tr>
            <th class="id">Id</th>
            <th>Name</th>
            <th class="time">{timeLabel}</th>
            {#if !narrow}
              <th class="att" title="Attempts made">Att.</th>
              <th class="info">{tab === 'failed' ? 'Reason' : tab === 'prioritized' ? 'Priority' : 'Progress'}</th>
            {/if}
            {#if canAct}<th class="acts"></th>{/if}
          </tr>
        </thead>
        <tbody>
          {#each data.jobs as j (j.id)}
            {@const t = timeCol(j)}
            <tr class:sel={openId === j.id} class:missing={!j.exists} on:click={() => (openId = j.id)}>
              <td class="id mono truncate" title={j.id}>{j.id}</td>
              <td class="truncate" title={narrow && tab === 'failed' ? `${j.name ?? ''}\n${j.failed_reason ?? ''}` : (j.name ?? '')}>
                {j.exists ? (j.name ?? '–') : 'job hash missing'}
                {#if narrow && tab === 'failed' && j.failed_reason}<div class="reason truncate text-error">{j.failed_reason}</div>{/if}
              </td>
              <td class="time" title={absTime(t)}>{relTime(t, now)}</td>
              {#if !narrow}
                <td class="att mono">{j.attempts_made ?? 0}</td>
                <td class="info truncate" title={tab === 'failed' ? (j.failed_reason ?? '') : ''}>
                  {#if tab === 'failed'}
                    <span class="text-error">{j.failed_reason ?? ''}</span>
                  {:else if tab === 'prioritized'}
                    {j.priority ?? ''}
                  {:else}
                    <span class="mono">{j.progress && j.progress !== '0' ? j.progress : ''}</span>
                  {/if}
                </td>
              {/if}
              {#if canAct}
                <td class="acts" on:click|stopPropagation>
                  {#if tab === 'failed'}
                    <button class="icon-btn" title="Retry" on:click={() => retry(j)} disabled={busy}><Icons name="retry" size={12} /></button>
                  {:else if tab === 'delayed'}
                    <button class="icon-btn" title="Promote: run now" on:click={() => promote(j)} disabled={busy}><Icons name="promote" size={12} /></button>
                  {/if}
                  {#if tab !== 'active'}
                    <button class="icon-btn danger" title="Remove job" on:click={() => (confirmRemove = j.id)} disabled={busy}><Icons name="trash" size={12} /></button>
                  {/if}
                </td>
              {/if}
            </tr>
          {/each}
        </tbody>
      </table>
    {:else if loading}
      <div class="empty">Loading…</div>
    {/if}
  </div>

  <div class="foot">
    <span class="text-muted foot-text truncate">
      {#if data}
        {data.total ? `${(page * PAGE + 1).toLocaleString()}–${Math.min(data.total, (page + 1) * PAGE).toLocaleString()} of ${data.total.toLocaleString()}` : '0 jobs'}
        · {tab === 'prioritized' ? 'processing order' : tab === 'delayed' ? 'latest due first' : 'newest first'}
      {/if}
      {#if stale}
        · <button class="link" on:click={reload}>counts changed, refresh</button>
      {/if}
    </span>
    <div class="spacer"></div>
    <button class="btn btn-sm" disabled={page === 0 || loading} on:click={() => (page -= 1)}>Prev</button>
    <span class="pg mono">{page + 1} / {pages}</span>
    <button class="btn btn-sm" disabled={page + 1 >= pages || loading} on:click={() => (page += 1)}>Next</button>
  </div>

  {#if openId !== null}
    <JobPanel
      {queue}
      jobId={openId}
      {rev}
      {canAct}
      {busy}
      onClose={() => (openId = null)}
      onRetry={(id) => retry({ id })}
      onPromote={(id) => promote({ id })}
      onRemove={(id) => (confirmRemove = id)}
    />
  {/if}
</div>

{#if confirmRemove !== null}
  <ConfirmDialog title="Remove job" confirmLabel="Remove" danger onConfirm={doRemove} onCancel={() => (confirmRemove = null)}>
    Remove job <strong>{confirmRemove}</strong> from <strong>{queue.name}</strong>? Its data, logs and child jobs are
    deleted, exactly like BullMQ's <code>job.remove()</code>. This cannot be undone.
  </ConfirmDialog>
{/if}

{#if confirmPause}
  <ConfirmDialog title="Pause queue" confirmLabel="Pause" danger onConfirm={doPause} onCancel={() => (confirmPause = false)}>
    Pause <strong>{queue.name}</strong>? Every worker stops picking up new jobs until the queue is resumed. Jobs already
    active finish normally.
  </ConfirmDialog>
{/if}

{#if cleanOpen}
  <Modal title="Clean {queue.name}" width={420} onClose={() => (cleanOpen = false)}>
    <div class="form">
      <label class="field">
        <span class="field-label">Jobs</span>
        <select class="input input-sm" bind:value={cleanState}>
          <option value="completed">Completed ({fmtCount(counts?.completed)})</option>
          <option value="failed">Failed ({fmtCount(counts?.failed)})</option>
        </select>
      </label>
      <div class="row">
        <label class="field grow">
          <span class="field-label">Finished more than</span>
          <input class="input input-sm" type="number" min="0" bind:value={cleanAge} />
        </label>
        <label class="field">
          <span class="field-label">&nbsp;</span>
          <select class="input input-sm" bind:value={cleanUnit}>
            <option value={60_000}>minutes ago</option>
            <option value={3_600_000}>hours ago</option>
            <option value={86_400_000}>days ago</option>
          </select>
        </label>
      </div>
      <label class="field">
        <span class="field-label">At most</span>
        <input class="input input-sm" type="number" min="1" max="100000" bind:value={cleanLimit} />
        <span class="field-hint">Oldest first, removed in atomic batches of 1,000 (BullMQ <code>queue.clean()</code>).</span>
      </label>
    </div>
    <svelte:fragment slot="footer">
      <button class="btn" on:click={() => (cleanOpen = false)}>Cancel</button>
      <button class="btn btn-danger-solid" on:click={doClean}>Remove jobs</button>
    </svelte:fragment>
  </Modal>
{/if}

<style>
  .detail {
    position: relative;
    height: 100%;
    display: flex;
    flex-direction: column;
    min-height: 0;
  }
  /* Queue identity and tools share a row when there is room, else wrap. */
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 8px;
    padding: 8px 12px 8px 8px;
    flex-shrink: 0;
  }
  .id-row {
    display: flex;
    align-items: center;
    gap: 8px;
    flex: 1 1 180px;
    min-width: 0;
  }
  .tools {
    display: flex;
    align-items: center;
    gap: 6px;
    margin-left: auto;
    flex-shrink: 0;
  }
  .ident { min-width: 0; }
  .qname { display: flex; align-items: center; gap: 6px; min-width: 0; }
  .n { font-weight: 600; font-size: 13px; }
  .prefix { font-family: var(--font-mono); font-size: 10.5px; color: var(--text-muted); }
  .spacer { flex: 1; }
  .badge-warn { color: var(--warning); background: var(--warning-weak); }

  .search {
    display: flex;
    align-items: center;
    gap: 6px;
    height: 24px;
    padding: 0 8px;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-input);
    color: var(--text-muted);
  }
  .search:focus-within { border-color: var(--border-focus); }
  .search input {
    width: 90px;
    border: none;
    background: none;
    outline: none;
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: 11.5px;
  }

  .note {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0 12px 6px;
    padding: 6px 10px;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-size: 11.5px;
    flex-shrink: 0;
  }

  .tabs-wrap {
    position: relative;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }
  .tabs {
    position: relative;
    display: flex;
    gap: 2px;
    padding: 0 8px;
    overflow-x: auto;
    scrollbar-width: none;
  }
  .tabs::-webkit-scrollbar { display: none; }
  /* Solid edge buttons (no gradient) signal more tabs off-screen. */
  .scroll-cue {
    position: absolute;
    top: 0;
    bottom: 0;
    z-index: 2;
    width: 24px;
    display: flex;
    align-items: center;
    justify-content: center;
    border: none;
    background: var(--bg-app);
    color: var(--text-secondary);
    cursor: pointer;
  }
  .scroll-cue:hover { color: var(--text-primary); background: var(--bg-hover); }
  .scroll-cue.left { left: 0; border-right: 1px solid var(--border-strong); }
  .scroll-cue.left :global(svg) { transform: rotate(180deg); }
  .scroll-cue.right { right: 0; border-left: 1px solid var(--border-strong); }
  .tab {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 9px;
    border: none;
    border-bottom: 2px solid transparent;
    background: none;
    color: var(--text-muted);
    font-size: 11.5px;
    white-space: nowrap;
    cursor: pointer;
  }
  .tabs.compact { gap: 0; padding: 0 4px; }
  .tabs.compact .tab { padding: 0 6px; gap: 4px; }
  .tab:hover { color: var(--text-primary); }
  .tab.on { color: var(--text-primary); border-bottom-color: var(--accent); }
  .cnt {
    font-family: var(--font-mono);
    font-size: 10.5px;
    padding: 0 5px;
    border-radius: 3px;
    background: var(--bg-active);
    color: var(--text-secondary);
  }
  .cnt.zero { color: var(--text-faint); background: transparent; }
  .cnt.err { color: var(--error); background: var(--error-weak); }

  .list { flex: 1; min-height: 0; overflow: auto; }
  table { width: 100%; border-collapse: collapse; table-layout: fixed; font-size: 12px; }
  thead th {
    position: sticky;
    top: 0;
    z-index: 1;
    height: 26px;
    padding: 0 8px;
    background: var(--bg-panel);
    border-bottom: 1px solid var(--border);
    color: var(--text-muted);
    font-size: 10.5px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.4px;
    text-align: left;
  }
  th.id, td.id { width: 84px; padding-left: 12px; }
  th.time, td.time { width: 86px; }
  th.att, td.att { width: 42px; text-align: right; }
  th.acts, td.acts { width: 58px; text-align: right; padding-right: 8px; }
  td { padding: 5px 8px; border-bottom: 1px solid var(--border); white-space: nowrap; }
  td.time { color: var(--text-secondary); font-size: 11.5px; }
  td.att { color: var(--text-muted); }
  tbody tr { cursor: pointer; }
  tbody tr:hover { background: var(--bg-hover); }
  tbody tr.sel { background: var(--bg-selected); }
  tbody tr.missing td { color: var(--text-faint); }
  td.acts .icon-btn { width: 22px; height: 22px; }
  table.narrow th.id, table.narrow td.id { width: 64px; padding-left: 10px; }
  table.narrow th.time, table.narrow td.time { width: 70px; }
  .reason { font-size: 11px; margin-top: 1px; }

  .empty {
    padding: 40px 16px;
    text-align: center;
    color: var(--text-muted);
    font-size: 12px;
  }

  .foot {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 34px;
    padding: 0 12px;
    border-top: 1px solid var(--border);
    background: var(--bg-panel);
    font-size: 11px;
    flex-shrink: 0;
    white-space: nowrap;
  }
  .foot-text { flex: 1; min-width: 0; }
  .foot .btn, .pg { flex-shrink: 0; }
  .pg { font-size: 11px; color: var(--text-secondary); }
  .link {
    border: none;
    background: none;
    color: var(--accent-text);
    font-size: 11px;
    cursor: pointer;
    padding: 0;
  }
  .link:hover { text-decoration: underline; }

  .form { display: flex; flex-direction: column; gap: 12px; }
  .row { display: flex; gap: 8px; align-items: flex-end; }
  .grow { flex: 1; }
  code {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-secondary);
  }
</style>
