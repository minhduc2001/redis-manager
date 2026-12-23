<script lang="ts">
  import {
    stopSearch,
    searchPattern,
    searchMode,
    selectedTypeFilter,
    searchKeys,
    filterLocalKeys,
    clearSearch,
    isSearching,
  } from '$lib/stores/redis';
  import type { SearchMode } from '$lib/types';
  import Icons from './Icons.svelte';

  let inputValue = '';
  let inputEl: HTMLInputElement;
  let debounceTimer: ReturnType<typeof setTimeout>;

  export function focus() {
    inputEl?.focus();
    inputEl?.select();
  }

  const modes: { id: SearchMode; label: string; title: string }[] = [
    { id: 'contains', label: 'Contains', title: 'Matches *text* anywhere in the key' },
    { id: 'prefix', label: 'Prefix', title: 'Matches text* at the start of the key' },
    { id: 'exact', label: 'Exact', title: 'Exact key name (instant lookup)' },
  ];

  const typeFilters = [
    { value: 'all', label: 'All' },
    { value: 'string', label: 'String' },
    { value: 'hash', label: 'Hash' },
    { value: 'list', label: 'List' },
    { value: 'set', label: 'Set' },
    { value: 'zset', label: 'ZSet' },
    { value: 'stream', label: 'Stream' },
  ];

  // Reflect pattern changes made elsewhere (folder scan, reset) into the input.
  let lastSyncedPattern = '';
  $: if ($searchPattern !== lastSyncedPattern) {
    lastSyncedPattern = $searchPattern;
    const p = $searchPattern;
    if (p === '*') inputValue = '';
    else if ($searchMode === 'prefix' && p.endsWith('*') && !p.slice(0, -1).includes('*')) inputValue = unescapeGlob(p.slice(0, -1));
    else if ($searchMode === 'contains' && p.length > 2 && p.startsWith('*') && p.endsWith('*')) inputValue = unescapeGlob(p.slice(1, -1));
    else inputValue = p;
  }

  function unescapeGlob(s: string) {
    return s.replace(/\\([\\[\]*?])/g, '$1');
  }

  function run(immediate: boolean) {
    const val = inputValue.trim();
    clearTimeout(debounceTimer);
    if (!val && $selectedTypeFilter === 'all') {
      clearSearch();
      return;
    }
    filterLocalKeys(val, $searchMode); // instant result from what is already loaded
    if (immediate) searchKeys(val, $searchMode);
    else debounceTimer = setTimeout(() => searchKeys(val, $searchMode), 300);
  }

  function handleKeydown(e: KeyboardEvent) {
    if (e.key === 'Enter') {
      e.preventDefault();
      run(true);
    } else if (e.key === 'Escape' && $isSearching) {
      // First Esc stops a running scan and keeps what was found; the next one clears.
      e.preventDefault();
      e.stopPropagation();
      stopSearch();
    } else if (e.key === 'Escape' && inputValue) {
      e.preventDefault();
      e.stopPropagation();
      handleClear();
    }
  }

  function handleClear() {
    clearTimeout(debounceTimer);
    inputValue = '';
    clearSearch();
    inputEl?.focus();
  }

  function setMode(mode: SearchMode) {
    if ($searchMode === mode) return;
    searchMode.set(mode);
    if (inputValue.trim()) run(true);
  }

  function setTypeFilter(type: string) {
    if ($selectedTypeFilter === type) return;
    selectedTypeFilter.set(type);
    run(true);
  }
</script>

<div class="search">
  <div class="box">
    <span class="ico">
      {#if $isSearching}
        <span class="animate-spin"><Icons name="refresh" size={13} /></span>
      {:else}
        <Icons name="search" size={13} />
      {/if}
    </span>
    <input
      bind:this={inputEl}
      bind:value={inputValue}
      on:input={() => run(false)}
      on:keydown={handleKeydown}
      placeholder="Search keys…  (Ctrl+K)"
      spellcheck="false"
      autocomplete="off"
    />
    {#if inputValue}
      <button class="icon-btn clear" on:click={handleClear} title="Clear (Esc)"><Icons name="close" size={11} /></button>
    {/if}
    <div class="modes" role="radiogroup" aria-label="Match mode">
      {#each modes as m}
        <button class="mode" class:on={$searchMode === m.id} on:click={() => setMode(m.id)} title={m.title} role="radio" aria-checked={$searchMode === m.id}>
          {m.label}
        </button>
      {/each}
    </div>
  </div>

  <div class="types" role="radiogroup" aria-label="Type filter">
    {#each typeFilters as tf}
      <button
        class="chip t-{tf.value}"
        class:on={$selectedTypeFilter === tf.value}
        on:click={() => setTypeFilter(tf.value)}
        role="radio"
        aria-checked={$selectedTypeFilter === tf.value}
      >
        {tf.label}
      </button>
    {/each}
  </div>
</div>

<style>
  .search { display: flex; flex-direction: column; gap: 6px; }
  .box {
    display: flex;
    align-items: center;
    height: 30px;
    padding: 0 3px 0 9px;
    background: var(--bg-input);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-md);
    transition: border-color var(--transition-fast);
  }
  .box:focus-within { border-color: var(--border-focus); }
  .ico { display: inline-flex; color: var(--text-muted); margin-right: 7px; }
  input {
    flex: 1;
    min-width: 0;
    border: none;
    outline: none;
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: 12px;
  }
  input::placeholder { font-family: var(--font-sans); color: var(--text-faint); }
  .clear { width: 20px; height: 20px; }
  .modes {
    display: flex;
    gap: 1px;
    margin-left: 4px;
    padding: 2px;
    background: var(--bg-raised);
    border-radius: var(--radius-sm);
    flex-shrink: 0;
  }
  .mode {
    border: none;
    background: none;
    font-size: 10.5px;
    color: var(--text-muted);
    padding: 1px 6px;
    border-radius: 3px;
    cursor: pointer;
  }
  .mode:hover { color: var(--text-primary); }
  .mode.on { background: var(--bg-active); color: var(--text-primary); }

  .types { display: flex; gap: 3px; }
  .chip {
    flex: 1;
    height: 22px;
    border: 1px solid transparent;
    background: var(--bg-raised);
    color: var(--text-muted);
    font-size: 11px;
    border-radius: var(--radius-sm);
    cursor: pointer;
  }
  .chip:hover { color: var(--text-primary); }
  .chip.on { color: var(--text-primary); border-color: var(--border-strong); background: var(--bg-active); }
  .chip.t-string.on { color: var(--type-string); }
  .chip.t-hash.on { color: var(--type-hash); }
  .chip.t-list.on { color: var(--type-list); }
  .chip.t-set.on { color: var(--type-set); }
  .chip.t-zset.on { color: var(--type-zset); }
</style>
