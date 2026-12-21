<script lang="ts">
  import Modal from './Modal.svelte';

  export let title = 'Are you sure?';
  export let confirmLabel = 'Confirm';
  export let cancelLabel = 'Cancel';
  export let danger = false;
  export let onConfirm: () => void | Promise<void> = () => {};
  export let onCancel: () => void = () => {};

  let busy = false;

  async function confirm() {
    if (busy) return;
    busy = true;
    try {
      await onConfirm();
    } finally {
      busy = false;
    }
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Enter' && !(e.target instanceof HTMLTextAreaElement)) {
      e.preventDefault();
      confirm();
    }
  }
</script>

<svelte:window on:keydown={onKey} />

<Modal {title} width={400} onClose={onCancel}>
  <div class="msg"><slot /></div>
  <svelte:fragment slot="footer">
    <button class="btn" on:click={onCancel}>{cancelLabel}</button>
    <button class="btn {danger ? 'btn-danger-solid' : 'btn-primary'}" on:click={confirm} disabled={busy}>
      {confirmLabel}
    </button>
  </svelte:fragment>
</Modal>

<style>
  .msg {
    font-size: 12.5px;
    color: var(--text-secondary);
    line-height: 1.55;
  }
  .msg :global(strong) {
    color: var(--text-primary);
    font-weight: 600;
  }
</style>
