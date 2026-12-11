<script lang="ts">
  // The app's notices: the speech models, transcription runtime, English word
  // lists, fonts and icons Scriber ships or downloads, each with its holder
  // and licence. CC BY 4.0 and Apache 2.0 carry GGUF conversion disclosures.
  import Icon from './Icon.svelte';

  const { onclose }: { onclose: () => void } = $props();

  let backButton = $state<HTMLButtonElement>();

  $effect(() => {
    backButton?.focus();
  });

  const ROWS: { what: string; who: string; licence: string; href: string; note?: string }[] = [
    {
      what: 'Parakeet TDT 0.6B v3',
      who: 'NVIDIA',
      licence: 'CC BY 4.0',
      href: 'https://creativecommons.org/licenses/by/4.0/',
      note: 'Converted to 8-bit GGUF for transcribe.cpp.',
    },
    {
      what: 'Qwen3-ASR 1.7B',
      who: 'Qwen',
      licence: 'Apache 2.0',
      href: 'https://www.apache.org/licenses/LICENSE-2.0',
      note: 'Converted to 8-bit GGUF for transcribe.cpp.',
    },
    {
      what: 'Whisper large-v3-turbo',
      who: 'OpenAI',
      licence: 'MIT',
      href: 'https://github.com/openai/whisper/blob/main/LICENSE',
    },
    {
      what: 'transcribe.cpp',
      who: 'Handy Computer',
      licence: 'MIT',
      href: 'https://github.com/handy-computer/transcribe.cpp/blob/main/LICENSE',
    },
    {
      what: 'SCOWL 2020.12.07 English Word Lists',
      who: 'Kevin Atkinson and contributors',
      licence: 'Copyright notice',
      href: 'https://github.com/en-wl/wordlist/blob/rel-2020.12.07/scowl/Copyright',
    },
    {
      what: 'Instrument Sans, Commit Mono',
      who: 'Their authors',
      licence: 'SIL OFL 1.1',
      href: 'https://openfontlicense.org',
    },
    {
      what: 'Font Awesome Free icons',
      who: 'Fonticons',
      licence: 'CC BY 4.0',
      href: 'https://creativecommons.org/licenses/by/4.0/',
    },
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
        {#if r.note}<span class="note">{r.note}</span>{/if}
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

  .notices .note {
    grid-column: 1 / -1;
    color: var(--faint);
    font-size: 12px;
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

  /* Phone: each notice stacks, the licence link a full-height target. */
  @media (max-width: 600px) {
    .notices li {
      grid-template-columns: minmax(0, 1fr) auto;
      padding: 12px 14px;
    }

    .who {
      grid-column: 1;
      grid-row: 2;
    }

    a {
      grid-column: 2;
      grid-row: 1 / span 2;
      align-self: center;
      padding: 10px 0 10px 12px;
      font-size: 13px;
    }

    h3 {
      font-size: 18px;
    }

    .head button {
      min-width: 44px;
      min-height: 44px;
    }
  }
</style>
