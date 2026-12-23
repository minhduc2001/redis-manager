<script lang="ts">
  import { tick } from 'svelte';
  import { tauriInvoke, activeConnectionId, activeReadOnly, savedConnections, connectionTabs } from '$lib/stores/redis';
  import { connColor, colorVar } from '$lib/connColors';
  import Icons from './Icons.svelte';

  interface Entry {
    id: number;
    command: string;
    result: string;
    isError: boolean;
    ms: number;
    conn: string;
  }

  const HISTORY_KEY = 'redis-manager-cli-history';
  const DANGEROUS = /^(FLUSHALL|FLUSHDB|SHUTDOWN|DEBUG|KEYS|CONFIG\s+SET|CONFIG\s+RESETSTAT|SCRIPT\s+FLUSH|CLUSTER\s+(RESET|FAILOVER|FORGET)|REPLICAOF|SLAVEOF|MIGRATE|SWAPDB)\b/i;

  let inputValue = '';
  let entries: Entry[] = [];
  let seq = 0;
  let commandHistory: string[] = [];
  try {
    commandHistory = JSON.parse(localStorage.getItem(HISTORY_KEY) || '[]');
  } catch {}
  let historyIndex = -1;
  let draft = '';
  let executing = false;
  let outputEl: HTMLDivElement;
  let inputEl: HTMLInputElement;
  let pendingDanger: string | null = null;

  $: tab = $connectionTabs.find((t) => t.id === $activeConnectionId);
  $: saved = $savedConnections.find((c) => c.id === $activeConnectionId);
  $: connName = saved?.name ?? tab?.name ?? '';
  $: color = connColor(saved ?? (tab ? { name: tab.name } : null));

  async function scrollBottom() {
    await tick();
    if (outputEl) outputEl.scrollTop = outputEl.scrollHeight;
  }

  async function execute() {
    const cmd = inputValue.trim();
    if (!cmd || executing) return;

    if (DANGEROUS.test(cmd) && pendingDanger !== cmd) {
      pendingDanger = cmd;
      return;
    }
    pendingDanger = null;

    commandHistory = [cmd, ...commandHistory.filter((c) => c !== cmd)].slice(0, 200);
    try {
      localStorage.setItem(HISTORY_KEY, JSON.stringify(commandHistory));
    } catch {}
    historyIndex = -1;
    inputValue = '';
    executing = true;
    const started = performance.now();
    try {
      const result = await tauriInvoke<string>('execute_command', { command: cmd });
      entries = [...entries, { id: ++seq, command: cmd, result, isError: false, ms: performance.now() - started, conn: connName }];
    } catch (e) {
      entries = [...entries, { id: ++seq, command: cmd, result: String(e), isError: true, ms: performance.now() - started, conn: connName }];
    }
    if (entries.length > 500) entries = entries.slice(-500);
    executing = false;
    await scrollBottom();
    inputEl?.focus();
  }

  function handleKeyDown(e: KeyboardEvent) {
    if (e.key === 'Enter') {
      e.preventDefault();
      execute();
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (historyIndex === -1) draft = inputValue;
      if (historyIndex < commandHistory.length - 1) {
        historyIndex++;
        inputValue = commandHistory[historyIndex];
      }
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (historyIndex > 0) {
        historyIndex--;
        inputValue = commandHistory[historyIndex];
      } else if (historyIndex === 0) {
        historyIndex = -1;
        inputValue = draft;
      }
    } else if (e.key === 'Escape') {
      if (pendingDanger) {
        e.preventDefault();
        pendingDanger = null;
      }
    } else if (e.key.toLowerCase() === 'l' && e.ctrlKey) {
      e.preventDefault();
      entries = [];
    }
  }

  $: if (pendingDanger && inputValue.trim() !== pendingDanger) pendingDanger = null;

  const suggestions = [
    'INFO server',
    'DBSIZE',
    'MEMORY USAGE <key>',
    'SCAN 0 MATCH user:* COUNT 100',
    'TTL <key>',
    'OBJECT ENCODING <key>',
    'SLOWLOG GET 10',
    'CLIENT LIST',
  ];

  function useSuggestion(s: string) {
    inputValue = s;
    tick().then(() => {
      inputEl?.focus();
      const i = s.indexOf('<');
      if (i >= 0) inputEl?.setSelectionRange(i, s.indexOf('>') + 1);
    });
  }
</script>

<div class="console">
  <div class="output selectable" bind:this={outputEl}>
    {#if entries.length === 0}
      <div class="welcome">
        <p>Run any Redis command against <strong style="color: {colorVar(color)}">{connName || 'the active connection'}</strong>.</p>
        <p class="sub"><kbd>↑</kbd> <kbd>↓</kbd> history · <kbd>Ctrl</kbd>+<kbd>L</kbd> clear · destructive commands ask for confirmation</p>
        <div class="suggestions">
          {#each suggestions as s}
            <button class="suggestion" on:click={() => useSuggestion(s)}>{s}</button>
          {/each}
        </div>
      </div>
    {/if}

    {#each entries as entry (entry.id)}
      <div class="entry">
        <div class="cmd">
          <span class="prompt">›</span>
          <span class="cmd-text">{entry.command}</span>
          <span class="time">{entry.ms < 1 ? '<1' : Math.round(entry.ms)} ms</span>
        </div>
        <pre class="result" class:error={entry.isError}>{entry.result}</pre>
      </div>
    {/each}

    {#if executing}
      <div class="running"><span class="animate-spin"><Icons name="refresh" size={12} /></span> running…</div>
    {/if}
  </div>

  {#if pendingDanger}
    <div class="danger">
      <Icons name="alert" size={13} />
      <span><strong>{pendingDanger.split(/\s+/)[0].toUpperCase()}</strong> can be destructive or block the server on <strong>{connName}</strong>. Press <kbd>Enter</kbd> again to run, <kbd>Esc</kbd> to cancel.</span>
    </div>
  {/if}

  <div class="input-row" style="--conn: {colorVar(color)}">
    <span class="conn-label" title={tab?.url}><span class="conn-name">{connName}</span></span>
    {#if $activeReadOnly}
      <span class="badge badge-neutral ro-badge" title="Read-only connection: write commands are refused">read-only</span>
    {/if}
    <span class="prompt">›</span>
    <input
      bind:this={inputEl}
      bind:value={inputValue}
      on:keydown={handleKeyDown}
      placeholder="Type a command…"
      disabled={executing}
      spellcheck="false"
      autocomplete="off"
    />
    {#if entries.length > 0}
      <button class="icon-btn" on:click={() => (entries = [])} title="Clear output (Ctrl+L)"><Icons name="trash" size={12} /></button>
    {/if}
  </div>
</div>

<style>
  .console {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--bg-app);
    font-family: var(--font-mono);
  }
  .output {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 12px 14px;
    font-size: 12px;
    line-height: 1.55;
  }
  .welcome { font-family: var(--font-sans); color: var(--text-secondary); font-size: 12.5px; }
  .welcome .sub { margin-top: 4px; font-size: 11.5px; color: var(--text-muted); }
  .suggestions { display: flex; flex-wrap: wrap; gap: 6px; margin-top: 14px; }
  .suggestion {
    border: 1px solid var(--border-strong);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: 11px;
    padding: 3px 8px;
    border-radius: var(--radius-sm);
    cursor: pointer;
  }
  .suggestion:hover { color: var(--text-primary); border-color: #40434c; }

  .entry { margin-bottom: 10px; }
  .cmd { display: flex; gap: 8px; align-items: baseline; }
  .prompt { color: var(--text-muted); user-select: none; }
  .cmd-text { color: var(--accent-text); flex: 1; word-break: break-all; }
  .time { font-size: 10.5px; color: var(--text-faint); user-select: none; }
  .result {
    margin: 2px 0 0 16px;
    white-space: pre-wrap;
    word-break: break-all;
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: 12px;
  }
  .result.error { color: #f08a83; }
  .running { display: flex; align-items: center; gap: 6px; color: var(--text-muted); }

  .danger {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    padding: 8px 14px;
    background: var(--warning-weak);
    color: var(--warning);
    font-family: var(--font-sans);
    font-size: 12px;
    border-top: 1px solid rgba(224, 164, 58, 0.3);
  }
  .danger :global(svg) { margin-top: 2px; }

  .input-row {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 36px;
    padding: 0 8px 0 0;
    border-top: 1px solid var(--border);
    background: var(--bg-panel);
  }
  .conn-label {
    align-self: stretch;
    display: inline-flex;
    align-items: center;
    max-width: 160px;
    padding: 0 10px;
    border-left: 3px solid var(--conn);
    font-family: var(--font-sans);
    font-size: 11px;
    color: var(--text-secondary);
    background: var(--bg-raised);
    overflow: hidden;
    white-space: nowrap;
  }
  .conn-name { overflow: hidden; text-overflow: ellipsis; }
  .ro-badge { flex-shrink: 0; color: var(--warning); background: var(--warning-weak); font-family: var(--font-sans); }
  input {
    flex: 1;
    min-width: 0;
    border: none;
    outline: none;
    background: none;
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: 12.5px;
  }
  input::placeholder { color: var(--text-faint); }
</style>
