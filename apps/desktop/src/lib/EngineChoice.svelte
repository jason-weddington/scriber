<script lang="ts">
  // The speech model choice: one radio card per catalog model, each with its
  // publisher, short summary and the five comparison facts aligned across cards.
  // Installed state follows fresh verified IDs; checked/highlighted state follows
  // App.svelte's projected effectiveModel (immediate optimistic feedback for
  // installed picks, authoritative gating until verified promotion for missing
  // models); active download progress renders only on Snapshot.download.model.
  import { percent } from './format';
  import Icon from './Icon.svelte';
  import type { Download, SpeechModelId, SpeechModelSpec } from './types';

  interface Props {
    models: SpeechModelSpec[];
    installed: SpeechModelId[];
    catalogReady: boolean;
    effectiveModel: SpeechModelId | null;
    download: Download | null;
    disabled: boolean;
    onselect: (id: SpeechModelId) => void;
    ondownload: (id: SpeechModelId) => void;
  }

  const {
    models,
    installed,
    catalogReady,
    effectiveModel,
    download,
    disabled,
    onselect,
    ondownload,
  }: Props = $props();

  const COPY: Readonly<Record<SpeechModelId, { readonly by: string; readonly line: string }>> = {
    'parakeet-tdt-0.6b-v3': {
      by: 'NVIDIA',
      line: 'Fast and accurate, even on long dictations.',
    },
    'qwen3-asr-1.7b': {
      by: 'Qwen',
      line: 'The most accurate. Slower, and needs more memory.',
    },
    'whisper-large-v3-turbo': {
      by: 'OpenAI',
      line: 'Understands the most languages.',
    },
  };

  // Shown while the catalog is loading or after a recoverable load error so the
  // comparison facts remain readable and cards do not reflow on arrival.
  const FALLBACK_MODELS: readonly SpeechModelSpec[] = [
    {
      id: 'parakeet-tdt-0.6b-v3',
      name: 'Parakeet TDT 0.6B v3',
      filename: 'parakeet-tdt-0.6b-v3-Q8_0.gguf',
      bytes: 739_508_576,
      sha256: '5859f77944efcd8eafa23a6350731960b2b55b2203df51f319665c807d802cc7',
      url: 'https://huggingface.co/handy-computer/parakeet-tdt-0.6b-v3-gguf/resolve/main/parakeet-tdt-0.6b-v3-Q8_0.gguf',
      languages: '25 European languages',
      licence: 'CC-BY-4.0',
      timing: 'timed',
      hints: 'vocabulary',
      tradeoffs: {
        accuracy: '6.3 in 100 words',
        sizeMemory: '0.7 GB, 1.1 GB',
        speed: '2.5× Whisper',
        languages: '25 European',
        licence: 'CC BY 4.0',
      },
    },
    {
      id: 'qwen3-asr-1.7b',
      name: 'Qwen3-ASR 1.7B',
      filename: 'Qwen3-ASR-1.7B-Q8_0.gguf',
      bytes: 2_185_030_624,
      sha256: '9a0d81792dfea2d5f278b8a63deb3ea6e02139ce42c2301f32ea19c4f77526b7',
      url: 'https://huggingface.co/handy-computer/Qwen3-ASR-1.7B-gguf/resolve/main/Qwen3-ASR-1.7B-Q8_0.gguf',
      languages: '30 languages',
      licence: 'Apache-2.0',
      timing: 'untimed',
      hints: 'vocabularyAndContext',
      tradeoffs: {
        accuracy: '5.6 in 100 words',
        sizeMemory: '2.2 GB, 2.9 GB',
        speed: '0.6× Whisper',
        languages: '30',
        licence: 'Apache 2.0',
      },
    },
    {
      id: 'whisper-large-v3-turbo',
      name: 'Whisper large-v3-turbo',
      filename: 'whisper-large-v3-turbo-Q8_0.gguf',
      bytes: 886_381_728,
      sha256: '257aa7ec9121c22c167d5e2c49e3e76b4ba0e6e27ebc13074eba0a80f8190220',
      url: 'https://huggingface.co/handy-computer/whisper-large-v3-turbo-gguf/resolve/main/whisper-large-v3-turbo-Q8_0.gguf',
      languages: '99 languages',
      licence: 'MIT',
      timing: 'timed',
      hints: 'initialPrompt',
      tradeoffs: {
        accuracy: '7.8 in 100 words',
        sizeMemory: '0.9 GB, 1.0 GB',
        speed: 'Baseline',
        languages: '99',
        licence: 'MIT',
      },
    },
  ];

  const displayed = $derived(models.length > 0 ? models : FALLBACK_MODELS);

  /** Download button size in decimal GB (one decimal place, matching the card facts). */
  function downloadSize(bytes: number): string {
    return `${(bytes / 1_000_000_000).toFixed(1)} GB`;
  }
</script>

<div class="engines" role="radiogroup" aria-label="Speech model">
  {#each displayed as m (m.id)}
    {@const copy = COPY[m.id]}
    {@const here = catalogReady && installed.includes(m.id)}
    {@const selected = here && effectiveModel === m.id}
    {@const downloading = download !== null && download.model === m.id}
    {@const pct = downloading ? percent(download) : 0}
    {@const size = downloadSize(m.bytes)}
    <div class="engine" class:on={selected} data-model={m.id}>
      <label class="pick" class:unavailable={!here || disabled}>
        <input
          type="radio"
          name="speech-model"
          value={m.id}
          checked={selected}
          disabled={!here || disabled}
          onchange={() => {
            onselect(m.id);
          }}
        />
        <span class="name">{m.name}</span>
        <span class="by">{copy.by}</span>
      </label>
      <span class="act">
        {#if downloading}
          <span
            class="progress"
            role="progressbar"
            aria-label={`Downloading ${m.name}`}
            aria-valuenow={pct}
            aria-valuemin="0"
            aria-valuemax="100"><span style:--pct={`${String(pct)}%`}></span></span
          >
          <span class="pct">{pct}%</span>
        {:else if catalogReady && !here}
          <button
            type="button"
            class="small"
            disabled={disabled}
            onclick={() => {
              ondownload(m.id);
            }}><Icon name="download" size={12} /><span class="visually-hidden">{`Download ${m.name} `}</span>{size}</button
          >
        {/if}
      </span>
      <p class="line">{copy.line}</p>
      <dl class="facts">
        <div><dt>Mistakes</dt><dd>{m.tradeoffs.accuracy}</dd></div>
        <div><dt>Speed</dt><dd>{m.tradeoffs.speed}</dd></div>
        <div><dt>Size, memory</dt><dd>{m.tradeoffs.sizeMemory}</dd></div>
        <div><dt>Languages</dt><dd>{m.tradeoffs.languages}</dd></div>
        <div><dt>Licence</dt><dd>{m.tradeoffs.licence}</dd></div>
      </dl>
    </div>
  {/each}
</div>

<style>
  .engines {
    display: grid;
    gap: 6px;
    container-type: inline-size;
  }

  .engine {
    position: relative;
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: center;
    column-gap: 12px;
    row-gap: 4px;
    padding: 10px 12px;
    border: 1px solid var(--line);
    border-radius: var(--radius-card);
    background: var(--surface);
  }

  .engine.on {
    border-color: var(--accent);
  }

  .pick {
    display: flex;
    align-items: baseline;
    gap: 8px;
    min-width: 0;
    cursor: pointer;
  }

  .pick:not(.unavailable)::after {
    content: '';
    position: absolute;
    inset: 0;
    cursor: pointer;
  }

  .pick.unavailable {
    cursor: default;
  }

  .pick input {
    position: relative;
    z-index: 1;
    margin: 0;
    accent-color: var(--accent);
    align-self: center;
  }

  .pick input:focus-visible {
    outline: 2px solid var(--accent-ink);
    outline-offset: 2px;
  }

  .name {
    font-weight: 600;
  }

  .by {
    color: var(--faint);
    font-size: 12px;
  }

  /* One slot for the download button or its progress, so the card never reflows when a download starts. */
  .act {
    display: inline-flex;
    align-items: center;
    justify-content: flex-end;
    gap: 8px;
    min-width: 132px;
    min-height: 26px;
  }

  .act button {
    position: relative;
    z-index: 1;
  }

  button.small {
    padding: 3px 10px;
    font-size: 12px;
    line-height: 18px;
    font-family: var(--mono);
  }

  .progress {
    width: 88px;
    height: 4px;
    border-radius: 2px;
    background: var(--raised);
    overflow: hidden;
  }

  .progress > span {
    display: block;
    width: var(--pct);
    height: 100%;
    background: var(--accent);
  }

  .pct {
    min-width: 4ch;
    text-align: end;
    font-family: var(--mono);
    font-size: 12px;
    line-height: 18px;
    font-variant-numeric: tabular-nums;
    color: var(--muted);
  }

  .line {
    grid-column: 1 / -1;
    margin: 0;
    padding-left: 21px;
    color: var(--muted);
  }

  .facts {
    grid-column: 1 / -1;
    /* The same columns in every card, so the three models compare down the page. */
    display: grid;
    /* Widths in the values' own mono face, sized for the longest value of each fact. */
    font: 11px var(--mono);
    grid-template-columns: 17ch 13ch 15ch 12ch auto;
    gap: 2px 8px;
    margin: 2px 0 0;
    padding-left: 21px;
  }

  .facts dt {
    color: var(--faint);
    font-family: 'Instrument Sans', -apple-system, BlinkMacSystemFont, sans-serif;
    font-size: 11px;
  }

  .facts dd {
    margin: 0;
    font-family: var(--mono);
    font-size: 11px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  /* Below the width the five columns need, three equal columns (two rows), so every card still lines up. */
  @container (max-width: 529px) {
    .engine {
      column-gap: 8px;
    }

    .facts {
      grid-template-columns: repeat(3, minmax(0, 1fr));
      gap: 4px 12px;
    }
  }

  /* Phone: the whole card is the target; a bigger radio and name, the facts in two columns. */
  @media (max-width: 600px) {
    .engine {
      padding: 14px;
      row-gap: 6px;
    }

    .pick {
      min-height: 32px;
      align-items: center;
      flex-wrap: wrap;
      column-gap: 10px;
    }

    .pick input {
      width: 22px;
      height: 22px;
    }

    .name {
      font-size: 16px;
    }

    .act {
      min-width: 0;
    }

    button.small {
      min-height: 36px;
      padding: 6px 12px;
    }

    .line,
    .facts {
      padding-left: 32px;
    }

    .facts {
      grid-template-columns: repeat(2, minmax(0, 1fr));
      gap: 4px 12px;
    }

    .facts dt,
    .facts dd {
      font-size: 12px;
    }
  }
</style>
