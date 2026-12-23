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

  let booting = true;
  let consoleMounted = false;
  let memoryMounted = false;
  let managerId: string | null = null;
  let manager: ConnectionManager;
  let keyBrowser: KeyBrowser;

  let sidebarWidth = 230;
  let keyBrowserWidth = 360;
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

  function startDrag(panel: 'sidebar' | 'keys') {
    dragging = panel;
    document.body.style.cursor = 'col-resize';
    window.addEventListener('mousemove', onDrag);
    window.addEventListener('mouseup', stopDrag);
  }
  function onDrag(e: MouseEvent) {
    if (!dragging || !containerEl) return;
    const x = e.clientX - containerEl.getBoundingClientRect().left;
    if (dragging === 'sidebar') sidebarWidth = clamp(x, MIN_SIDEBAR, MAX_SIDEBAR);
    else keyBrowserWidth = clamp(x - sidebarWidth, MIN_KEYS, MAX_KEYS);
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
      style="grid-template-columns: {sidebarWidth}px 1px {keyBrowserWidth}px 1px minmax(0, 1fr)"
    >
      <aside class="pane"><Sidebar onManage={(id) => (managerId = id)} /></aside>

      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div class="handle" class:active={dragging === 'sidebar'} on:mousedown|preventDefault={() => startDrag('sidebar')}></div>

      <section class="pane"><KeyBrowser bind:this={keyBrowser} /></section>

      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div class="handle" class:active={dragging === 'keys'} on:mousedown|preventDefault={() => startDrag('keys')}></div>

      <section class="pane right">
        <div class="tabs" role="tablist">
          <button class="tab" class:on={$rightPanelTab === 'detail'} on:click={() => rightPanelTab.set('detail')} role="tab" aria-selected={$rightPanelTab === 'detail'}>
            <Icons name="key" size={12} /> Value
          </button>
          <button class="tab" class:on={$rightPanelTab === 'console'} on:click={() => rightPanelTab.set('console')} role="tab" aria-selected={$rightPanelTab === 'console'} title="Ctrl+`">
            <Icons name="terminal" size={12} /> CLI
          </button>
          <button class="tab" class:on={$rightPanelTab === 'memory'} on:click={() => rightPanelTab.set('memory')} role="tab" aria-selected={$rightPanelTab === 'memory'}>
            <Icons name="bars" size={12} /> Memory
          </button>
          <button class="tab" class:on={$rightPanelTab === 'queues'} on:click={() => rightPanelTab.set('queues')} role="tab" aria-selected={$rightPanelTab === 'queues'} title="BullMQ queues">
            <Icons name="queue" size={12} /> Queues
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

  .right { display: flex; flex-direction: column; background: var(--bg-app); }
  .tabs {
    display: flex;
    gap: 2px;
    height: 34px;
    padding: 0 8px;
    align-items: flex-end;
    border-bottom: 1px solid var(--border);
    background: var(--bg-panel);
    flex-shrink: 0;
  }
  .tab {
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
