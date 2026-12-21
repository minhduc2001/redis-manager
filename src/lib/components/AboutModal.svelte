<script lang="ts">
  import { onMount } from 'svelte';
  import { getVersion } from '@tauri-apps/api/app';
  import { openUrl } from '@tauri-apps/plugin-opener';
  import Modal from './Modal.svelte';
  import Icons from './Icons.svelte';

  export let onClose: () => void = () => {};

  let appVersion = '';

  onMount(async () => {
    try {
      appVersion = await getVersion();
    } catch {}
  });

  async function openLink(url: string) {
    try {
      await openUrl(url);
    } catch {
      window.open(url, '_blank');
    }
  }
</script>

<Modal width={420} {onClose} closeOnBackdrop padded={false}>
  <div class="about">
    <div class="top">
      <img src="/favicon.png" alt="" class="logo" />
      <div>
        <h2>Redis Manager {#if appVersion}<span class="ver">v{appVersion}</span>{/if}</h2>
        <p>Lightweight desktop GUI for Redis &amp; Redis Cluster</p>
      </div>
      <button class="icon-btn close" on:click={onClose} title="Close (Esc)"><Icons name="close" size={14} /></button>
    </div>

    <dl class="facts">
      <dt>Author</dt>
      <dd>Ngô Minh Đức <span class="muted">@minhduc2001</span></dd>
      <dt>Contact</dt>
      <dd class="selectable">ngoduc2468@gmail.com</dd>
      <dt>Built with</dt>
      <dd>Tauri 2 · Rust · redis-rs · Svelte 5</dd>
      <dt>License</dt>
      <dd>MIT</dd>
    </dl>

    <div class="links">
      <button class="btn" on:click={() => openLink('https://github.com/minhduc2001/redis-manager')}>
        <Icons name="github" size={13} /> Source code
      </button>
      <button class="btn" on:click={() => openLink('https://github.com/minhduc2001/redis-manager/issues')}>
        <Icons name="alert" size={13} /> Report an issue
      </button>
    </div>
  </div>
</Modal>

<style>
  .about { padding: 18px 18px 16px; }
  .top { display: flex; align-items: center; gap: 12px; position: relative; }
  .logo { width: 40px; height: 40px; border-radius: 8px; }
  h2 { font-size: 15px; font-weight: 600; display: flex; align-items: center; gap: 8px; }
  .ver { font-family: var(--font-mono); font-size: 11px; font-weight: 400; color: var(--text-muted); }
  p { font-size: 12px; color: var(--text-muted); }
  .close { position: absolute; right: -6px; top: -6px; }
  .facts {
    display: grid;
    grid-template-columns: 90px 1fr;
    gap: 6px 12px;
    margin: 18px 0;
    padding: 12px 14px;
    background: var(--bg-app);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    font-size: 12px;
  }
  dt { color: var(--text-muted); }
  dd { color: var(--text-primary); }
  .muted { color: var(--text-muted); font-family: var(--font-mono); font-size: 11px; }
  .links { display: flex; gap: 8px; }
  .links .btn { flex: 1; }
</style>
