<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { createKey, activeReadOnly } from '$lib/stores/redis';
  import { errorText } from '$lib/stores/toast';
  import Modal from './Modal.svelte';
  import Icons from './Icons.svelte';

  export let onClose: () => void = () => {};
  export let initialName = '';

  type KType = 'string' | 'hash' | 'list' | 'set' | 'zset';

  let keyName = initialName;
  let keyType: KType = 'string';
  let stringValue = '';
  let hashRows: { field: string; value: string }[] = [{ field: '', value: '' }];
  let listItem = '';
  let setMember = '';
  let zsetScore = '0';
  let zsetMember = '';
  let ttl = '';
  let isSubmitting = false;
  let formError = '';
  let nameEl: HTMLInputElement;

  const types: { id: KType; label: string }[] = [
    { id: 'string', label: 'String' },
    { id: 'hash', label: 'Hash' },
    { id: 'list', label: 'List' },
    { id: 'set', label: 'Set' },
    { id: 'zset', label: 'Sorted set' },
  ];

  const presets = [
    { label: 'None', s: 0 },
    { label: '1m', s: 60 },
    { label: '1h', s: 3600 },
    { label: '1d', s: 86400 },
    { label: '7d', s: 604800 },
  ];

  onMount(async () => {
    await tick();
    nameEl?.focus();
    nameEl?.setSelectionRange(keyName.length, keyName.length);
  });

  function buildPayload(): string | null {
    switch (keyType) {
      case 'string':
        return stringValue;
      case 'hash': {
        const rows = hashRows.filter((r) => r.field.trim());
        if (rows.length === 0) {
          formError = 'Add at least one field';
          return null;
        }
        return JSON.stringify(Object.fromEntries(rows.map((r) => [r.field.trim(), r.value])));
      }
      case 'list':
        if (!listItem) return (formError = 'First element is required'), null;
        return listItem;
      case 'set':
        if (!setMember) return (formError = 'Member is required'), null;
        return setMember;
      case 'zset': {
        if (!zsetMember) return (formError = 'Member is required'), null;
        const score = Number(zsetScore.trim() || '0');
        if (!Number.isFinite(score)) return (formError = 'Score must be a number'), null;
        return `${score} ${zsetMember}`;
      }
    }
  }

  // Never offer key creation on a read-only (safe mode) connection.
  $: if ($activeReadOnly) onClose();

  async function handleSubmit() {
    if ($activeReadOnly) return;
    formError = '';
    const name = keyName.trim();
    if (!name) {
      formError = 'Key name is required';
      nameEl?.focus();
      return;
    }
    const payload = buildPayload();
    if (payload === null) return;

    const ttlNum = ttl.trim() ? Number(ttl.trim()) : undefined;
    if (ttlNum !== undefined && (!Number.isInteger(ttlNum) || ttlNum < 0)) {
      formError = 'TTL must be a whole number of seconds';
      return;
    }

    isSubmitting = true;
    try {
      await createKey(name, keyType, payload, ttlNum || undefined);
      onClose();
    } catch (e) {
      formError = errorText(e);
    } finally {
      isSubmitting = false;
    }
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      handleSubmit();
    }
  }
</script>

<svelte:window on:keydown={onKey} />

<Modal title="New key" width={520} {onClose}>
  <form class="form" on:submit|preventDefault={handleSubmit}>
    <div class="field">
      <label class="field-label" for="nk-name">Key name</label>
      <input id="nk-name" class="input input-mono" bind:this={nameEl} bind:value={keyName} placeholder="user:1001:profile" spellcheck="false" />
    </div>

    <div class="field">
      <span class="field-label">Type</span>
      <div class="types">
        {#each types as t}
          <button type="button" class="type-btn t-{t.id}" class:on={keyType === t.id} on:click={() => (keyType = t.id)}>
            {t.label}
          </button>
        {/each}
      </div>
    </div>

    {#if keyType === 'string'}
      <div class="field">
        <label class="field-label" for="nk-str">Value</label>
        <textarea id="nk-str" class="input input-mono" rows="7" bind:value={stringValue} placeholder="Text or JSON" spellcheck="false"></textarea>
      </div>
    {:else if keyType === 'hash'}
      <div class="field">
        <span class="field-label">Fields</span>
        <div class="hash-rows">
          {#each hashRows as row, i}
            <div class="hash-row">
              <input class="input input-mono" bind:value={row.field} placeholder="field" spellcheck="false" />
              <input class="input input-mono" bind:value={row.value} placeholder="value" spellcheck="false" />
              <button type="button" class="icon-btn danger" on:click={() => (hashRows = hashRows.filter((_, j) => j !== i))} disabled={hashRows.length === 1} title="Remove">
                <Icons name="close" size={12} />
              </button>
            </div>
          {/each}
          <button type="button" class="btn btn-sm btn-ghost add" on:click={() => (hashRows = [...hashRows, { field: '', value: '' }])}>
            <Icons name="plus" size={12} /> Add field
          </button>
        </div>
      </div>
    {:else if keyType === 'list'}
      <div class="field">
        <label class="field-label" for="nk-list">First element</label>
        <input id="nk-list" class="input input-mono" bind:value={listItem} spellcheck="false" />
      </div>
    {:else if keyType === 'set'}
      <div class="field">
        <label class="field-label" for="nk-set">Member</label>
        <input id="nk-set" class="input input-mono" bind:value={setMember} spellcheck="false" />
      </div>
    {:else if keyType === 'zset'}
      <div class="zrow">
        <div class="field">
          <label class="field-label" for="nk-score">Score</label>
          <input id="nk-score" class="input input-mono" bind:value={zsetScore} inputmode="decimal" />
        </div>
        <div class="field grow">
          <label class="field-label" for="nk-zm">Member</label>
          <input id="nk-zm" class="input input-mono" bind:value={zsetMember} spellcheck="false" />
        </div>
      </div>
    {/if}

    <div class="field">
      <label class="field-label" for="nk-ttl">
        Expire after (seconds)
        <span class="presets">
          {#each presets as p}
            <button type="button" class="preset" class:on={(ttl || '0') === String(p.s)} on:click={() => (ttl = p.s ? String(p.s) : '')}>{p.label}</button>
          {/each}
        </span>
      </label>
      <input id="nk-ttl" class="input input-mono" bind:value={ttl} placeholder="No expiry" inputmode="numeric" />
    </div>

    {#if formError}
      <div class="err"><Icons name="alert" size={13} /> {formError}</div>
    {/if}
    <button type="submit" hidden aria-label="Create"></button>
  </form>

  <svelte:fragment slot="footer">
    <span class="kbd-hint"><kbd>Ctrl</kbd>+<kbd>Enter</kbd></span>
    <button class="btn" on:click={onClose}>Cancel</button>
    <button class="btn btn-primary" on:click={handleSubmit} disabled={isSubmitting || !keyName.trim() || $activeReadOnly}>
      {#if isSubmitting}<span class="animate-spin"><Icons name="refresh" size={13} /></span>{/if}
      Create
    </button>
  </svelte:fragment>
</Modal>

<style>
  .form { display: flex; flex-direction: column; gap: 14px; }
  .types { display: flex; gap: 4px; }
  .type-btn {
    flex: 1;
    height: 28px;
    border: 1px solid var(--border-strong);
    background: var(--bg-input);
    border-radius: var(--radius-md);
    color: var(--text-secondary);
    font-size: 12px;
    cursor: pointer;
  }
  .type-btn:hover { border-color: #40434c; color: var(--text-primary); }
  .type-btn.on { color: var(--text-primary); background: var(--bg-active); border-color: currentColor; }
  .type-btn.t-string.on { color: var(--type-string); }
  .type-btn.t-hash.on { color: var(--type-hash); }
  .type-btn.t-list.on { color: var(--type-list); }
  .type-btn.t-set.on { color: var(--type-set); }
  .type-btn.t-zset.on { color: var(--type-zset); }

  .hash-rows { display: flex; flex-direction: column; gap: 6px; }
  .hash-row { display: grid; grid-template-columns: 1fr 1.5fr 24px; gap: 6px; align-items: center; }
  .add { align-self: flex-start; }
  .zrow { display: grid; grid-template-columns: 120px 1fr; gap: 10px; }

  .presets { margin-left: auto; display: flex; gap: 3px; }
  .preset {
    border: none;
    background: var(--bg-raised);
    color: var(--text-muted);
    font-size: 10.5px;
    padding: 1px 7px;
    border-radius: 3px;
    cursor: pointer;
  }
  .preset:hover { color: var(--text-primary); }
  .preset.on { background: var(--accent-weak); color: var(--accent-text); }

  .err {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 7px 10px;
    border-radius: var(--radius-md);
    background: var(--error-weak);
    color: #f08a83;
    font-size: 12px;
  }
  .kbd-hint { margin-right: auto; font-size: 11px; color: var(--text-muted); }
</style>
