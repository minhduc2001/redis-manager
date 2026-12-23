<script lang="ts">
  import { loadKeyDetail } from '$lib/stores/redis';
  import { rightPanelTab } from '$lib/stores/ui';
  import { notifySuccess, errorText } from '$lib/stores/toast';
  import { getJob, relTime, absTime, pretty, type QueueInfo, type JobDetail } from '$lib/stores/queues';
  import Icons from '../Icons.svelte';

  export let queue: QueueInfo;
  export let jobId: string;
  /** Bumped by the parent after an action, to reload. */
  export let rev = 0;
  export let canAct = false;
  export let busy = false;
  export let onClose: () => void = () => {};
  export let onRetry: (id: string) => void = () => {};
  export let onPromote: (id: string) => void = () => {};
  export let onRemove: (id: string) => void = () => {};

  let job: JobDetail | null = null;
  let missing = false;
  let error: string | null = null;
  let seq = 0;
  /** Sequence number of the request whose answer is on screen. */
  let shownSeq = 0;
  let el: HTMLElement;

  $: load(jobId, rev);

  async function load(id: string, _rev: number) {
    const my = ++seq;
    // Another job: drop the old one at once so its state and buttons never
    // show under the new id. Same job (reload after an action): keep the
    // content, but actions stay disabled until this request answers.
    if (job && job.id !== id) {
      job = null;
      missing = false;
      error = null;
    }
    try {
      const res = await getJob(queue, id);
      if (my !== seq) return;
      job = res;
      missing = !res;
      error = null;
    } catch (e) {
      if (my !== seq) return;
      job = null;
      error = errorText(e);
    } finally {
      if (my === seq) shownSeq = my;
    }
  }

  /** Actions only for the job that is actually displayed and up to date. */
  $: ready = !!job && job.id === jobId && shownSeq === seq;

  // Fields shown in dedicated sections; everything else goes to "Other fields".
  const KNOWN = new Set([
    'name', 'data', 'opts', 'timestamp', 'processedOn', 'finishedOn', 'delay', 'priority', 'atm', 'attemptsMade',
    'ats', 'progress', 'failedReason', 'stacktrace', 'returnvalue',
  ]);

  $: f = Object.fromEntries((job?.fields ?? []).map((x) => [x.field, x.value])) as Record<string, string>;
  $: num = (k: string) => (f[k] !== undefined && f[k] !== '' ? Number(f[k]) : null);
  $: others = (job?.fields ?? []).filter((x) => !KNOWN.has(x.field));
  $: stack = parseStack(f.stacktrace);
  $: attempts = num('atm') ?? num('attemptsMade') ?? 0;
  $: maxAttempts = (() => {
    try {
      return JSON.parse(f.opts ?? '{}').attempts ?? 1;
    } catch {
      return null;
    }
  })();

  function parseStack(s: string | undefined): string {
    if (!s) return '';
    try {
      const arr = JSON.parse(s);
      if (Array.isArray(arr)) return arr.filter(Boolean).join('\n\n');
    } catch {}
    return s;
  }

  const esc = (s: string) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  function highlight(text: string): string {
    return text.replace(
      /("(?:[^"\\]|\\.)*")(\s*:)?|\b(true|false|null)\b|(-?\d+\.?\d*(?:[eE][+-]?\d+)?)|([^"\d\w]+|\w+)/g,
      (m, str, colon, lit, n) => {
        if (str) return colon ? `<span class="k">${esc(str)}</span>${colon}` : `<span class="s">${esc(str)}</span>`;
        if (lit) return `<span class="l">${lit}</span>`;
        if (n) return `<span class="num">${n}</span>`;
        return esc(m);
      }
    );
  }

  function openRaw() {
    if (!job) return;
    loadKeyDetail(job.key);
    rightPanelTab.set('detail');
  }
  async function copy(text: string, what: string) {
    try {
      await navigator.clipboard.writeText(text);
      notifySuccess(`${what} copied`);
    } catch {}
  }

  function onKey(e: KeyboardEvent) {
    // Ignore while the Queues tab is hidden (display: none) or a dialog is open.
    if (e.key === 'Escape' && !e.defaultPrevented && el?.offsetParent && !document.querySelector('[aria-modal="true"]')) {
      e.preventDefault();
      onClose();
    }
  }

  $: times = [
    { label: 'Created', ts: num('timestamp') },
    { label: 'Processed', ts: num('processedOn') },
    { label: 'Finished', ts: num('finishedOn') },
  ];
</script>

<svelte:window on:keydown={onKey} />

<aside class="job" aria-label="Job {jobId}" bind:this={el}>
  <div class="top">
    <div class="ident">
      <div class="line">
        <span class="id mono">#{jobId}</span>
        {#if job && job.id === jobId}<span class="badge state s-{job.state}">{job.state}</span>{/if}
      </div>
      <div class="name truncate">{f.name ?? ''}</div>
    </div>
    <div class="spacer"></div>
    {#if job && job.id === jobId && canAct}
      {#if job.state === 'failed'}
        <button class="btn btn-sm" on:click={() => job && ready && onRetry(job.id)} disabled={busy || !ready}><Icons name="retry" size={12} /> Retry</button>
      {:else if job.state === 'delayed'}
        <button class="btn btn-sm" on:click={() => job && ready && onPromote(job.id)} disabled={busy || !ready}><Icons name="promote" size={12} /> Promote</button>
      {/if}
      {#if job.state !== 'active'}
        <button class="icon-btn danger" title="Remove job" on:click={() => job && ready && onRemove(job.id)} disabled={busy || !ready}><Icons name="trash" size={13} /></button>
      {/if}
    {/if}
    {#if job}
      <button class="icon-btn" title="Open the raw job hash in the Value tab" on:click={openRaw}><Icons name="external" size={13} /></button>
    {/if}
    <button class="icon-btn" title="Close (Esc)" on:click={onClose}><Icons name="close" size={14} /></button>
  </div>

  <div class="body">
    {#if error}
      <div class="msg text-error">{error}</div>
    {:else if missing}
      <div class="msg">Job <span class="mono">{jobId}</span> no longer exists (removed, or cleaned by <code>removeOnComplete</code>).</div>
    {:else if job}
      <div class="grid">
        {#each times as t}
          <span class="k">{t.label}</span>
          <span class="v" title={absTime(t.ts)}>{#if t.ts}{relTime(t.ts)} <span class="abs">{absTime(t.ts)}</span>{:else}–{/if}</span>
        {/each}
        <span class="k">Attempts</span>
        <span class="v">{attempts}{#if maxAttempts} / {maxAttempts}{/if}{#if f.ats} <span class="abs">({f.ats} started)</span>{/if}</span>
        {#if num('delay')}
          <span class="k">Delay</span><span class="v">{Math.round((num('delay') ?? 0) / 1000).toLocaleString()} s</span>
        {/if}
        {#if num('priority')}
          <span class="k">Priority</span><span class="v">{num('priority')}</span>
        {/if}
        {#if f.progress && f.progress !== '0'}
          <span class="k">Progress</span><span class="v mono">{f.progress}</span>
        {/if}
      </div>

      {#if f.failedReason}
        <section>
          <h4>Failed reason</h4>
          <pre class="err">{f.failedReason}</pre>
        </section>
      {/if}

      <section>
        <h4>Data <button class="icon-btn mini" title="Copy" on:click={() => copy(f.data ?? '', 'Data')}><Icons name="copy" size={11} /></button></h4>
        <pre class="code">{@html highlight(pretty(f.data))}</pre>
      </section>

      {#if f.returnvalue !== undefined}
        <section>
          <h4>Return value</h4>
          <pre class="code">{@html highlight(pretty(f.returnvalue))}</pre>
        </section>
      {/if}

      {#if stack}
        <section>
          <h4>Stacktrace</h4>
          <pre class="err small">{stack}</pre>
        </section>
      {/if}

      <section>
        <h4>Logs <span class="count">{job.logs_total}</span></h4>
        {#if job.logs.length}
          {#if job.logs_total > job.logs.length}<div class="abs">Showing the last {job.logs.length}.</div>{/if}
          <pre class="code small">{job.logs.join('\n')}</pre>
        {:else}
          <div class="abs">No logs.</div>
        {/if}
      </section>

      <section>
        <h4>Options</h4>
        <pre class="code small">{@html highlight(pretty(f.opts))}</pre>
      </section>

      {#if others.length}
        <section>
          <h4>Other fields</h4>
          <div class="grid">
            {#each others as o}
              <span class="k mono">{o.field}</span><span class="v mono wrap">{o.value}</span>
            {/each}
          </div>
        </section>
      {/if}

      {#if job.truncated.length}
        <div class="abs">Large fields shortened: {job.truncated.join(', ')}. Use "Open raw key" for the full value.</div>
      {/if}
      <div class="rawkey mono truncate" title={job.key}>{job.key}</div>
    {:else}
      <div class="msg">Loading…</div>
    {/if}
  </div>
</aside>

<style>
  .job {
    position: absolute;
    top: 0;
    right: 0;
    bottom: 0;
    width: min(560px, 94%);
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    border-left: 1px solid var(--border-strong);
    box-shadow: var(--shadow-lg);
    z-index: 20;
    animation: slideIn 0.14s ease;
  }
  @keyframes slideIn { from { transform: translateX(16px); opacity: 0; } to { transform: none; opacity: 1; } }
  .top {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 10px 10px 10px 14px;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }
  .ident { min-width: 0; }
  .line { display: flex; align-items: center; gap: 8px; }
  .id { font-size: 13px; font-weight: 600; }
  .name { font-size: 11.5px; color: var(--text-muted); }
  .spacer { flex: 1; }
  .state { color: var(--text-secondary); background: var(--bg-active); }
  .s-failed { color: var(--error); background: var(--error-weak); }
  .s-completed { color: var(--success); background: var(--success-weak); }
  .s-active { color: var(--accent-text); background: var(--accent-weak); }
  .s-delayed, .s-paused { color: var(--warning); background: var(--warning-weak); }

  .body {
    flex: 1;
    min-height: 0;
    overflow: auto;
    padding: 12px 14px 16px;
    display: flex;
    flex-direction: column;
    gap: 14px;
    user-select: text;
  }
  .msg { color: var(--text-secondary); font-size: 12px; padding: 20px 0; }
  .grid {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 4px 14px;
    font-size: 12px;
  }
  .grid .k { color: var(--text-muted); }
  .grid .v { min-width: 0; }
  .wrap { white-space: pre-wrap; word-break: break-all; }
  .abs { color: var(--text-muted); font-size: 11px; }
  section { display: flex; flex-direction: column; gap: 6px; }
  h4 {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 10.5px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.5px;
    color: var(--text-muted);
  }
  .count {
    font-family: var(--font-mono);
    font-weight: 400;
    color: var(--text-secondary);
  }
  .icon-btn.mini { width: 18px; height: 18px; }
  pre {
    margin: 0;
    padding: 8px 10px;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg-input);
    font-family: var(--font-mono);
    font-size: 11.5px;
    line-height: 1.5;
    white-space: pre-wrap;
    word-break: break-word;
    max-height: 360px;
    overflow: auto;
  }
  pre.small { font-size: 11px; }
  pre.err { color: #f0a29d; border-color: rgba(229, 83, 75, 0.3); }
  pre :global(.k) { color: var(--type-hash); }
  pre :global(.s) { color: var(--type-list); }
  pre :global(.l) { color: var(--type-set); }
  pre :global(.num) { color: var(--type-string); }
  .rawkey { font-size: 10.5px; color: var(--text-faint); }
  code { font-family: var(--font-mono); font-size: 11px; }
</style>
