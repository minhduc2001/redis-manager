<script lang="ts">
  import '../app.css';
  import { onMount } from 'svelte';
  import { isConnected, autoReconnectLast } from '$lib/stores/redis';
  import ConnectionManager from '$lib/components/ConnectionManager.svelte';
  import Sidebar from '$lib/components/Sidebar.svelte';
  import KeyBrowser from '$lib/components/KeyBrowser.svelte';
  import KeyDetail from '$lib/components/KeyDetail.svelte';
  import Console from '$lib/components/Console.svelte';
  import MemoryAnalysis from '$lib/components/MemoryAnalysis.svelte';
  import QueuesPanel from '$lib/components/queues/QueuesPanel.svelte';
  import StatusBar from '$lib/components/StatusBar.svelte';
  import UpdateChecker from '$lib/components/UpdateChecker.svelte';
  import Toaster from '$lib/components/Toaster.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import Icons from '$lib/components/Icons.svelte';
  import { rightPanelTab } from '$lib/stores/ui';

  const WIDTHS_KEY = 'redis-manager-panel-widths';
  const MIN_SIDEBAR = 180;
  const MAX_SIDEBAR = 400;
  const MIN_KEYS = 280;
  const MAX_KEYS = 720;
  /** The right panel (value / CLI / memory / queues) never gets narrower than this. */
  const MIN_RIGHT = 420;
  const HANDLES = 2;

  let booting = true;
  let consoleMounted = false;
  let memoryMounted = false;
  let managerId: string | null = null;
  let manager: ConnectionManager;
  let keyBrowser: KeyBrowser;

  // Widths the user chose (persisted); the rendered widths are derived from
  // them and the window size, so a small window never squeezes the right panel.
  let sidebarWidth = 230;
  let keyBrowserWidth = 360;
  let layoutWidth = 0;
  let containerEl: HTMLDivElement;
  let dragging: 'sidebar' | 'keys' | null = null;

  $: if ($rightPanelTab === 'console') consoleMounted = true;
  let queuesMounted = false;
  $: if ($rightPanelTab === 'queues') queuesMounted = true;
  $: if ($rightPanelTab === 'memory') memoryMounted = true;

  onMount(async () => {
    try {
      const saved = JSON.parse(localStorage.getItem(WIDTHS_KEY) || 'null');
      if (saved?.sidebar) sidebarWidth = clamp(saved.sidebar, MIN_SIDEBAR, MAX_SIDEBAR);
      if (saved?.keybrowser) keyBrowserWidth = clamp(saved.keybrowser, MIN_KEYS, MAX_KEYS);
    } catch {}
    try {
      await autoReconnectLast();
    } finally {
      booting = false;
    }
  });

  const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(hi, v));

  /** Fit sidebar + key browser so the right panel keeps MIN_RIGHT: shrink the key browser first, then the sidebar. */
  function fitWidths(total: number, side: number, keys: number): [number, number] {
    let s = clamp(side, MIN_SIDEBAR, MAX_SIDEBAR);
    let k = clamp(keys, MIN_KEYS, MAX_KEYS);
    if (total <= 0) return [s, k];
    const room = total - HANDLES - MIN_RIGHT;
    let over = s + k - room;
    if (over > 0) {
      const dk = Math.min(over, k - MIN_KEYS);
      k -= dk;
      over -= dk;
    }
    if (over > 0) s -= Math.min(over, s - MIN_SIDEBAR);
    return [s, k];
  }
  $: [sideW, keysW] = fitWidths(layoutWidth, sidebarWidth, keyBrowserWidth);

  function startDrag(panel: 'sidebar' | 'keys') {
    dragging = panel;
    document.body.style.cursor = 'col-resize';
    window.addEventListener('mousemove', onDrag);
    window.addEventListener('mouseup', stopDrag);
  }
  function onDrag(e: MouseEvent) {
    if (!dragging || !containerEl) return;
    const x = e.clientX - containerEl.getBoundingClientRect().left;
    const room = layoutWidth - HANDLES - MIN_RIGHT;
    if (dragging === 'sidebar') sidebarWidth = clamp(Math.min(x, room - keysW), MIN_SIDEBAR, MAX_SIDEBAR);
    else keyBrowserWidth = clamp(Math.min(x - sideW, room - sideW), MIN_KEYS, MAX_KEYS);
  }
  function stopDrag() {
    dragging = null;
    document.body.style.cursor = '';
    window.removeEventListener('mousemove', onDrag);
    window.removeEventListener('mouseup', stopDrag);
    try {
      localStorage.setItem(WIDTHS_KEY, JSON.stringify({ sidebar: sidebarWidth, keybrowser: keyBrowserWidth }));
    } catch {}
  }

  function onGlobalKey(e: KeyboardEvent) {
    const mod = e.ctrlKey || e.metaKey;
    // Never let the webview reload and drop every connection.
    if (e.key === 'F5' || (mod && e.key.toLowerCase() === 'r')) {
      e.preventDefault();
      if ($isConnected && !document.querySelector('[aria-modal="true"]')) keyBrowser?.refresh();
      return;
    }
    if (!$isConnected || document.querySelector('[aria-modal="true"]')) return;
    if (mod && e.key.toLowerCase() === 'k') {
      e.preventDefault();
      keyBrowser?.focusSearch();
    } else if (mod && e.key.toLowerCase() === 'n') {
      e.preventDefault();
      keyBrowser?.openCreate();
    } else if (mod && e.key === '`') {
      e.preventDefault();
      rightPanelTab.set($rightPanelTab === 'console' ? 'detail' : 'console');
    }
  }
</script>

<svelte:window on:keydown={onGlobalKey} />

<UpdateChecker />
<Toaster />

{#if !$isConnected}
  <div class="welcome">
    {#if booting}
      <div class="booting">
        <span class="animate-spin"><Icons name="refresh" size={16} /></span>
        Restoring connections…
      </div>
    {:else}
      <ConnectionManager variant="page" />
    {/if}
  </div>
{:else}
  <div class="app">
    <div
      class="layout"
      class:dragging
      bind:this={containerEl}
      bind:clientWidth={layoutWidth}
      style="grid-template-columns: {sideW}px 1px {keysW}px 1px minmax(0, 1fr)"
    >
      <aside class="pane"><Sidebar onManage={(id) => (managerId = id)} /></aside>

      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div class="handle" class:active={dragging === 'sidebar'} on:mousedown|preventDefault={() => startDrag('sidebar')}></div>

      <section class="pane"><KeyBrowser bind:this={keyBrowser} /></section>

      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div class="handle" class:active={dragging === 'keys'} on:mousedown|preventDefault={() => startDrag('keys')}></div>

      <section class="pane right">
        <div class="tabs" role="tablist">
          <button class="tab" class:on={$rightPanelTab === 'detail'} on:click={() => rightPanelTab.set('detail')} role="tab" aria-selected={$rightPanelTab === 'detail'} title="Value">
            <Icons name="key" size={12} /> <span class="tab-label">Value</span>
          </button>
          <button class="tab" class:on={$rightPanelTab === 'console'} on:click={() => rightPanelTab.set('console')} role="tab" aria-selected={$rightPanelTab === 'console'} title="CLI (Ctrl+`)">
            <Icons name="terminal" size={12} /> <span class="tab-label">CLI</span>
          </button>
          <button class="tab" class:on={$rightPanelTab === 'memory'} on:click={() => rightPanelTab.set('memory')} role="tab" aria-selected={$rightPanelTab === 'memory'} title="Memory analysis">
            <Icons name="bars" size={12} /> <span class="tab-label">Memory</span>
          </button>
          <button class="tab" class:on={$rightPanelTab === 'queues'} on:click={() => rightPanelTab.set('queues')} role="tab" aria-selected={$rightPanelTab === 'queues'} title="BullMQ queues">
            <Icons name="queue" size={12} /> <span class="tab-label">Queues</span>
          </button>
        </div>
        <div class="tab-body" class:hidden={$rightPanelTab !== 'detail'}><KeyDetail /></div>
        {#if consoleMounted}
          <div class="tab-body" class:hidden={$rightPanelTab !== 'console'}><Console /></div>
        {/if}
        {#if memoryMounted}
          <div class="tab-body" class:hidden={$rightPanelTab !== 'memory'}><MemoryAnalysis /></div>
        {/if}
        {#if queuesMounted}
          <div class="tab-body" class:hidden={$rightPanelTab !== 'queues'}><QueuesPanel visible={$rightPanelTab === 'queues'} /></div>
        {/if}
      </section>
    </div>
    <StatusBar />
  </div>
{/if}

{#if managerId !== null}
  <Modal width={900} padded={false} onClose={() => manager?.requestClose()} maxHeight="calc(100vh - 48px)">
    <div class="manager-host">
      <ConnectionManager
        bind:this={manager}
        variant="modal"
        initialId={managerId}
        onClose={() => (managerId = null)}
        onConnected={() => (managerId = null)}
      />
    </div>
  </Modal>
{/if}

<style>
  .welcome {
    height: 100vh;
    display: flex;
    align-items: center;
    justify-content: center;
    background: var(--bg-app);
  }
  .booting {
    display: flex;
    align-items: center;
    gap: 10px;
    color: var(--text-muted);
    font-size: 12.5px;
  }

  .app {
    height: 100vh;
    display: grid;
    grid-template-rows: minmax(0, 1fr) auto;
  }
  .layout {
    display: grid;
    min-height: 0;
    overflow: hidden;
  }
  .layout.dragging { user-select: none; }
  .pane { min-width: 0; min-height: 0; overflow: hidden; }

  .handle {
    position: relative;
    background: var(--border);
    cursor: col-resize;
    z-index: 5;
  }
  .handle::after {
    content: '';
    position: absolute;
    inset: 0 -3px;
  }
  .handle:hover, .handle.active { background: var(--accent); }

  .right { display: flex; flex-direction: column; background: var(--bg-app); container-type: inline-size; }
  .tabs {
    display: flex;
    gap: 2px;
    height: 34px;
    padding: 0 8px;
    align-items: flex-end;
    border-bottom: 1px solid var(--border);
    background: var(--bg-panel);
    flex-shrink: 0;
    overflow-x: auto;
    overflow-y: hidden;
    scrollbar-width: none;
  }
  .tabs::-webkit-scrollbar { display: none; }
  /* Narrow panel: icons only (labels stay in the tooltip). */
  @container (max-width: 380px) {
    .tab .tab-label { display: none; }
    .tab { padding: 0 10px; }
  }
  .tab {
    flex-shrink: 0;
    white-space: nowrap;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 12px;
    border: none;
    border-bottom: 2px solid transparent;
    background: none;
    color: var(--text-muted);
    font-size: 12px;
    cursor: pointer;
  }
  .tab:hover { color: var(--text-primary); }
  .tab.on { color: var(--text-primary); border-bottom-color: var(--accent); }
  .tab-body { flex: 1; min-height: 0; }
  .tab-body.hidden { display: none; }

  .manager-host { height: min(600px, calc(100vh - 48px)); }
</style>
