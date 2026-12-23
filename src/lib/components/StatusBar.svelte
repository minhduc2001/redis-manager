<script lang="ts">
  import { onDestroy } from 'svelte';
  import {
    serverInfo,
    activeConnectionId,
    savedConnections,
    connectionTabs,
    refreshServerInfo,
    keys,
    hasMore,
    activeReadOnly,
    keyspaceInfo,
    refreshKeyspace,
    selectDb,
  } from '$lib/stores/redis';
  import { connColor, colorVar } from '$lib/connColors';
  import Icons from './Icons.svelte';
  import ContextMenu, { type MenuItem } from './ContextMenu.svelte';

  let refreshing = false;
  const REFRESH_MS = 30_000;

  const timer = setInterval(() => {
    if (document.visibilityState === 'visible') refreshServerInfo();
  }, REFRESH_MS);
  onDestroy(() => clearInterval(timer));

  async function refresh() {
    refreshing = true;
    await refreshServerInfo();
    refreshing = false;
  }

  $: saved = $savedConnections.find((c) => c.id === $activeConnectionId);
  $: tab = $connectionTabs.find((t) => t.id === $activeConnectionId);
  $: color = connColor(saved ?? (tab ? { name: tab.name } : null));
  $: info = $serverInfo;

  // ─── DB switcher (standalone / sentinel) ────────────
  let dbMenu: { x: number; y: number; items: MenuItem[] } | null = null;

  async function openDbMenu(e: MouseEvent) {
    const x = e.clientX;
    const y = e.clientY - 4;
    await refreshKeyspace();
    const ks = $keyspaceInfo;
    const current = tab?.db ?? ks?.current ?? 0;
    const counts = new Map((ks?.counts ?? []).map((c) => [c.db, c.keys]));
    // The default 16 databases (or fewer), plus any higher one that holds keys.
    const shown = new Set<number>();
    for (let i = 0; i < Math.min(ks?.databases ?? 16, 16); i++) shown.add(i);
    counts.forEach((_, db) => shown.add(db));
    shown.add(current);
    const items: MenuItem[] = [...shown]
      .sort((a, b) => a - b)
      .map((db) => ({
        label: `db${db}`,
        icon: db === current ? 'check' : undefined,
        hint: counts.has(db) ? `${(counts.get(db) ?? 0).toLocaleString()} keys` : 'empty',
        action: db === current ? undefined : () => selectDb(db),
      }));
    dbMenu = { x, y, items };
  }

  function fmtNum(s?: string) {
    const n = Number(s);
    return Number.isFinite(n) ? n.toLocaleString() : (s ?? '—');
  }
  function fmtUptime(s?: string) {
    const n = Number(s);
    if (!Number.isFinite(n)) return '—';
    const d = Math.floor(n / 86400);
    const h = Math.floor((n % 86400) / 3600);
    const m = Math.floor((n % 3600) / 60);
    return d > 0 ? `${d}d ${h}h` : h > 0 ? `${h}h ${m}m` : `${m}m`;
  }
</script>

<footer class="statusbar" style="--conn: {colorVar(color)}">
  {#if tab}
    <div class="seg conn" title={tab.url}>
      <span class="dot"></span>
      <span class="name">{saved?.name ?? tab.name}</span>
      <span class="dim">{tab.mode}{#if info && info.nodes > 1} · {info.nodes} masters{/if}</span>
    </div>
    {#if tab.mode !== 'cluster'}
      <button class="seg btn-seg db" on:click={openDbMenu} title="Database — click to switch">
        db{tab.db ?? 0}<Icons name="chevron-up" size={10} />
      </button>
    {/if}
    {#if $activeReadOnly}
      <div class="seg ro" title="Read-only (safe mode): every write is refused"><Icons name="lock" size={11} />Read-only</div>
    {/if}
    {#if tab.tls}<div class="seg dim" title="TLS encrypted"><Icons name="shield" size={11} />TLS</div>{/if}
    {#if tab.ssh}<div class="seg dim" title="Through an SSH tunnel"><Icons name="tunnel" size={11} />SSH</div>{/if}
    {#if info}
      <div class="seg dim" title="Redis version">v{info.version}</div>
      {#if info.role && info.role !== 'master' && info.role !== 'N/A'}
        <div class="seg warn" title="Server role">{info.role}</div>
      {/if}
    {/if}
  {/if}

  <span class="spacer"></span>

  {#if tab}
    <div class="seg" title="Keys loaded in the browser">
      {$keys.length.toLocaleString()}{$hasMore ? '+' : ''} loaded
    </div>
  {/if}
  {#if info}
    <div class="seg" title="Total keys (DBSIZE)"><Icons name="key" size={11} />{fmtNum(info.total_keys)}</div>
    <div class="seg" title="Used memory"><Icons name="database" size={11} />{info.used_memory_human}</div>
    <div class="seg" title="Operations / sec"><Icons name="activity" size={11} />{fmtNum(info.ops_per_sec)}/s</div>
    <div class="seg" title="Connected clients"><Icons name="users" size={11} />{fmtNum(info.connected_clients)}</div>
    <div class="seg" title="Uptime"><Icons name="clock" size={11} />{fmtUptime(info.uptime_in_seconds)}</div>
  {/if}
  {#if tab}
    <button class="seg btn-seg" on:click={refresh} title="Refresh server stats (auto every 30s)">
      <span class:animate-spin={refreshing}><Icons name="refresh" size={11} /></span>
    </button>
  {/if}
</footer>

{#if dbMenu}
  <ContextMenu x={dbMenu.x} y={dbMenu.y} items={dbMenu.items} onClose={() => (dbMenu = null)} />
{/if}

<style>
  .statusbar {
    display: flex;
    align-items: center;
    height: 24px;
    padding: 0 4px 0 0;
    background: var(--bg-app);
    border-top: 1px solid var(--border);
    font-size: 11px;
    color: var(--text-secondary);
    overflow: hidden;
    white-space: nowrap;
  }
  .seg {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 100%;
    padding: 0 8px;
  }
  .seg :global(svg) { color: var(--text-muted); }
  .conn {
    border-left: 3px solid var(--conn);
    padding-left: 8px;
  }
  .dot { width: 6px; height: 6px; border-radius: 50%; background: var(--success); }
  .name { color: var(--text-primary); font-weight: 500; }
  .dim { color: var(--text-muted); }
  .warn { color: var(--warning); text-transform: uppercase; font-size: 10px; letter-spacing: 0.4px; }
  .spacer { flex: 1; }
  .btn-seg {
    border: none;
    background: none;
    cursor: pointer;
    color: var(--text-muted);
    border-radius: 3px;
  }
  .btn-seg:hover { background: var(--bg-hover); }
  .db { font-family: var(--font-mono); color: var(--text-secondary); gap: 3px; }
  .ro { color: var(--warning); }
  .seg.ro :global(svg) { color: var(--warning); }
</style>
