<script lang="ts">
  // The shown entry's audio: a play/pause button, a seekable position and
  // elapsed / total. `src` is where the webview reads it (bridge.ts
  // libraryAudio): null until the bridge answers, and for good when the entry
  // keeps no audio file (`kept` false), when every control stays disabled with
  // NO_AUDIO_TITLE as the tooltip. The window remounts it for each entry and
  // each src, so showing another entry, going back to the recorder (New) or
  // moving the entry to the Trash removes it, which stops playback (it pauses
  // on the way out too). While the window records (`recording`) it is paused,
  // rewound and disabled. Space toggles play/pause only with the focus on its
  // own controls: the button's native Space, and the slider's here; the
  // window's shortcuts never see it as theirs (docs/design.md "UI").
  import { NO_AUDIO_TITLE, playbackTime } from './format';

  const {
    src,
    kept,
    recording,
    onfail,
  }: { src: string | null; kept: boolean; recording: boolean; onfail: () => void } = $props();

  let audio: HTMLAudioElement;
  let playing = $state(false);
  let failed = $state(false);
  let elapsedMs = $state(0);
  let totalMs = $state(0);
  const ready = $derived(src !== null && totalMs > 0 && !failed && !recording);

  $effect(() => {
    if (recording) stop();
  });

  $effect(() => () => {
    audio.pause();
  });

  /** Pauses and rewinds to the start. */
  function stop(): void {
    audio.pause();
    audio.currentTime = 0;
    elapsedMs = 0;
  }

  function toggle(): void {
    if (audio.paused) audio.play().then(undefined, fail);
    else audio.pause();
  }

  /** The audio cannot be played: the controls go disabled and the window says so. */
  function fail(): void {
    failed = true;
    playing = false;
    onfail();
  }

  function sliderKeydown(e: KeyboardEvent): void {
    if (e.key !== ' ') return;
    e.preventDefault();
    if (!e.repeat) toggle();
  }

  function seek(e: Event): void {
    elapsedMs = Number((e.currentTarget as HTMLInputElement).value);
    audio.currentTime = elapsedMs / 1000;
  }

  function loaded(): void {
    totalMs = audio.duration * 1000;
  }

  function moved(): void {
    elapsedMs = audio.currentTime * 1000;
  }

  function played(): void {
    playing = true;
  }

  function paused(): void {
    playing = false;
  }
</script>

<div class="player" title={kept ? undefined : NO_AUDIO_TITLE}>
  <button
    type="button"
    class="icon entry-action"
    aria-label={playing ? 'Pause recording' : 'Play recording'}
    title={kept ? undefined : NO_AUDIO_TITLE}
    disabled={!ready}
    onclick={toggle}
  >
    {#if playing}
      <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
        <path fill="currentColor" d="M4.5 3h2.5v10H4.5zM9 3h2.5v10H9z" />
      </svg>
    {:else}
      <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
        <path fill="currentColor" d="M5 2.8v10.4a.5.5 0 0 0 .76.43l8.3-5.2a.5.5 0 0 0 0-.86l-8.3-5.2A.5.5 0 0 0 5 2.8z" />
      </svg>
    {/if}
  </button>
  <input
    type="range"
    class="player-position"
    aria-label="Playback position"
    aria-valuetext={playbackTime(elapsedMs, totalMs)}
    min="0"
    max={totalMs}
    step="any"
    value={elapsedMs}
    disabled={!ready}
    oninput={seek}
    onkeydown={sliderKeydown}
  />
  <span class="player-time">{playbackTime(elapsedMs, totalMs)}</span>
  <audio
    bind:this={audio}
    src={src ?? undefined}
    preload="metadata"
    onloadedmetadata={loaded}
    ontimeupdate={moved}
    onplay={played}
    onpause={paused}
    onerror={fail}
  ></audio>
</div>
