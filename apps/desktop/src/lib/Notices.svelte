<script lang="ts">
  // The app's notices: the shipped speech model, transcription library, fonts
  // and icons, each with its author and licence.
  import Icon from './Icon.svelte';

  const { onclose }: { onclose: () => void } = $props();

  let backButton = $state<HTMLButtonElement>();

  $effect(() => {
    backButton?.focus();
  });

  const ROWS: { what: string; who: string; licence: string; href: string }[] = [
    { what: 'Whisper large-v3-turbo', who: 'OpenAI', licence: 'MIT', href: 'https://opensource.org/license/mit' },
    { what: 'whisper.cpp', who: 'ggml authors', licence: 'MIT', href: 'https://opensource.org/license/mit' },
    { what: 'Instrument Sans, Commit Mono', who: 'Their authors', licence: 'SIL OFL 1.1', href: 'https://openfontlicense.org' },
    { what: 'Font Awesome Free icons', who: 'Fonticons', licence: 'CC BY 4.0', href: 'https://creativecommons.org/licenses/by/4.0/' },
  ];
</script>

<div class="notices">
  <div class="head">
    <button type="button" class="icon quiet" aria-label="Back to settings" bind:this={backButton} onclick={onclose}><Icon name="arrow-left" size={12} /></button>
    <h3>Notices</h3>
  </div>
  <ul>
    {#each ROWS as r (r.what)}
      <li>
        <span class="what">{r.what}</span>
        <span class="who">{r.who}</span>
        <a href={r.href} target="_blank" rel="noreferrer">{r.licence}</a>
      </li>
    {/each}
  </ul>
</div>

<style>
  .notices ul {
    list-style: none;
    margin: 0;
    padding: 0;
    border: 1px solid var(--line);
    border-radius: var(--radius-card);
    background: var(--surface);
  }

  .notices li {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 9rem 6.5rem;
    gap: 2px 12px;
    padding: 8px 12px;
    border-top: 1px solid var(--line);
  }

  .notices li:first-child {
    border-top: 0;
  }

  .what {
    font-weight: 500;
  }

  .who {
    color: var(--muted);
  }

  a {
    color: var(--accent-ink);
    font-family: var(--mono);
    font-size: 12px;
  }

  a:focus-visible {
    outline: 2px solid var(--accent-ink);
    outline-offset: 2px;
  }

  .head {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-bottom: 8px;
  }

  h3 {
    margin: 0;
    font-size: 13px;
    font-weight: 600;
  }
</style>
