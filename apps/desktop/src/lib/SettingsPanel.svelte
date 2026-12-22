<script lang="ts">
  // The settings, grouped into Speech model, Vocabulary, Recording, Local AI
  // Updates and About (in web mode: Speech model, Recording, Local AI and About, plus Server).
  // Speech model holds the multi-engine speech model cards and (on desktop) the
  // speech model folder (where the speech models are downloaded and read, so
  // apps can share one copy); Vocabulary holds the vocabulary file (the glossary
  // that steers transcription) and the learned vocabulary file (the terms
  // learning remembers), each shown as its name, the full path as tooltip and
  // accessible description, with Browse… on all three and Open in Text Editor on
  // the two text files (which creates it empty when missing); Recording holds the
  // silence split, "Split into parts at a pause" (Off, 1.5 s, 2.5 s or 4 s; a
  // saved value outside those four is shown first, so it is never lost), the
  // global shortcuts and the "Play a sound when recording starts and when the
  // transcript is copied" switch; Local AI holds the two switches, each followed by its model
  // (post-processing and library titles). The models are chosen from the ones
  // Ollama has installed, listed each time the modal opens (`models` is null
  // while the listing is in flight). While listing, and when Ollama cannot be
  // reached, each dropdown shows only its saved model and is disabled; once
  // listed, a saved model that is not installed is still shown, marked
  // "(not installed)". When Ollama is down one note says so, with the reason
  // on hover. The switches stay enabled in every state, so local AI can always
  // be turned off. Nothing else shows status about Ollama: a cleanup that fails
  // leaves Whisper's text, and a summary simply replaces the excerpt when it
  // lands. About shows "Scriber <version>" (or "Scriber" when the version cannot
  // be read) and opens Notices in the same dialog.
  import { tick, untrack } from 'svelte';

  import Dropdown from './Dropdown.svelte';
  import EngineChoice from './EngineChoice.svelte';
  import { captureShortcut, fileName, shortcutAria, shortcutGlyphs } from './format';
  import Icon from './Icon.svelte';
  import ResetConfirm from './ResetConfirm.svelte';
  import Notices from './Notices.svelte';
  import UpdatesSection from './UpdatesSection.svelte';
  import type { Download, Settings, SpeechModelId, SpeechModelSpec } from './types';

  interface Props {
    settings: Settings;
    open: boolean;
    error: string | null;
    models: string[] | null;
    ollamaDown: boolean;
    ollamaReason: string;
    version: string;
    speechModels: SpeechModelSpec[];
    speechInstalled: SpeechModelId[];
    speechCatalogReady: boolean;
    speechCatalogLoading: boolean;
    speechCatalogError: string | null;
    effectiveModel: SpeechModelId | null;
    download: Download | null;
    modelError: string | null;
    speechBusy: boolean;
    web?: boolean;
    settingsReady?: boolean;
    effectiveOrigin?: string;
    initialFocus?: 'default' | 'connect';
    onconnect?: () => void;
    onselectspeechmodel: (id: SpeechModelId) => void;
    ondownloadspeechmodel: (id: SpeechModelId) => void;
    onretryspeechmodels: () => void;
    onretrydownload: () => void;
    onsummaries: (on: boolean) => void;
    oncleanup: (on: boolean) => void;
    onsummarymodel: (name: string) => void;
    oncleanupmodel: (name: string) => void;
    onbrowse: () => void;
    onopenvocabulary: () => void;
    onbrowselearned: () => void;
    onopenlearned: () => void;
    onbrowsemodel: () => void;
    onsilencesplit: (ms: number) => void;
    onshortcut: (value: string) => void;
    onpauseshortcut: (value: string) => void;
    onshortcutcapture?: ((active: boolean) => void) | undefined;
    oncopysound: (on: boolean) => void;
    oncopynotification: (on: boolean) => void;
    committedToggleShortcut: string;
    pasteAccessNeeded: boolean;
    onautopaste: (on: boolean) => void;
    onaccessibilityopen: () => void;
    onautocheck: (on: boolean) => void;
    /** Puts every setting back to its default in one save; resolves to the refusal to show, or null once saved. */
    onreset: () => Promise<string | null>;
    onclose: () => void;
  }

  const {
    settings,
    open,
    error,
    models,
    ollamaDown,
    ollamaReason,
    version,
    speechModels,
    speechInstalled,
    speechCatalogReady,
    speechCatalogLoading,
    speechCatalogError,
    effectiveModel,
    download,
    modelError,
    speechBusy,
    web = false,
    settingsReady = true,
    effectiveOrigin = '',
    initialFocus = 'default',
    onconnect,
    onselectspeechmodel,
    ondownloadspeechmodel,
    onretryspeechmodels,
    onretrydownload,
    onsummaries,
    oncleanup,
    onsummarymodel,
    oncleanupmodel,
    onbrowse,
    onopenvocabulary,
    onbrowselearned,
    onopenlearned,
    onbrowsemodel,
    onsilencesplit,
    onshortcut,
    onpauseshortcut,
    onshortcutcapture,
    oncopysound,
    oncopynotification,
    committedToggleShortcut,
    pasteAccessNeeded,
    onautopaste,
    onaccessibilityopen,
    onautocheck,
    onreset,
    onclose,
  }: Props = $props();

  let dialog = $state<HTMLDialogElement>();
  let settingsBody = $state<HTMLDivElement>();
  let closeButton = $state<HTMLButtonElement>();
  let connectButton = $state<HTMLButtonElement>();
  let noticesButton = $state<HTMLButtonElement>();
  let silenceDropdown = $state<{ dismiss: () => void }>();
  let cleanupDropdown = $state<{ dismiss: () => void }>();
  let summaryDropdown = $state<{ dismiss: () => void }>();
  // Which shortcut button is capturing the next key press, and why the last
  // press was refused.
  let armed = $state<'toggle' | 'pause' | null>(null);
  let refusal = $state<string | null>(null);
  let showNotices = $state(false);
  // Reset to defaults: the button, its confirmation (ResetConfirm) and the 2 s check after a reset.
  const RESET_MS = 2000;
  let resetButton = $state<HTMLButtonElement>();
  let resetConfirm = $state<{ ask: () => void; close: () => void }>();
  let resetDone = $state(false);
  let resetTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => () => {
    clearTimeout(resetTimer);
  });

  function askReset(): void {
    disarm();
    closeDropdowns();
    pendingFallbackFocus = false;
    resetDone = false;
    clearTimeout(resetTimer);
    resetConfirm?.ask();
  }

  function showResetDone(): void {
    resetDone = true;
    resetTimer = setTimeout(() => {
      resetDone = false;
    }, RESET_MS);
  }

  // True only after an ordinary open fell back to the header Close button while
  // fresh speech-model data was still loading, until focus leaves or data arrives.
  let pendingFallbackFocus = $state(false);
  // What each button shows: the saved shortcut as glyphs, or the capture's prompt.
  const shown = $derived(armed === 'toggle' ? 'Press a shortcut…' : shortcutGlyphs(settings.toggleShortcut));
  const pauseShown = $derived(armed === 'pause' ? 'Press a shortcut…' : settings.pauseShortcut === '' ? 'None' : shortcutGlyphs(settings.pauseShortcut));
  const alertText = $derived(error ?? refusal ?? speechCatalogError ?? modelError);
  const showCatalogRetry = $derived(error === null && refusal === null && speechCatalogError !== null);
  const showDownloadRetry = $derived(
    error === null && refusal === null && speechCatalogError === null && modelError !== null && download === null,
  );
  // Whether the press that led to a click began on the overlay, so that a
  // drag from inside the modal released on the overlay does not close it.
  let pressedBackdrop = false;
  let closingProgrammatically = false;
  let wasOpen = false;

  function checkedSpeechRadio(): HTMLInputElement | null {
    return dialog?.querySelector<HTMLInputElement>('input[type="radio"][name="speech-model"]:checked:not(:disabled)') ?? null;
  }

  function closeDropdowns(): void {
    silenceDropdown?.dismiss();
    cleanupDropdown?.dismiss();
    summaryDropdown?.dismiss();
  }

  /**
   * The only writer of `armed`. The window is told when a capture starts and
   * ends, not when it moves from one button to the other.
   */
  function setArmed(next: 'toggle' | 'pause' | null): void {
    const was = armed !== null;
    armed = next;
    refusal = null;
    if (was !== (next !== null)) onshortcutcapture?.(next !== null);
  }

  /** Ends a shortcut capture with nothing saved. */
  function disarm(): void {
    setArmed(null);
  }

  /** Synchronously closes the native modal without firing the user-dismissal callback. */
  export function closeDialog(): void {
    wasOpen = false;
    disarm();
    showNotices = false;
    pendingFallbackFocus = false;
    closeDropdowns();
    clearTimeout(resetTimer);
    resetDone = false;
    resetConfirm?.close();
    if (dialog?.open) {
      closingProgrammatically = true;
      dialog.close();
    }
  }

  $effect(() => {
    if (!open || wasOpen) return;
    wasOpen = true;
    pendingFallbackFocus = false;
    if (dialog !== undefined && !dialog.open) {
      dialog.showModal();
    }
    const target = untrack(() => initialFocus);
    if (target === 'connect' && connectButton !== undefined) {
      connectButton.focus();
    } else {
      if (settingsBody !== undefined) {
        settingsBody.scrollTop = 0;
      }
      const ready = untrack(() => speechCatalogReady);
      const checked = ready ? checkedSpeechRadio() : null;
      if (checked !== null) {
        checked.focus({ preventScroll: true });
      } else {
        closeButton?.focus({ preventScroll: true });
        if (!ready && closeButton !== undefined && document.activeElement === closeButton) {
          pendingFallbackFocus = true;
        }
      }
    }
  });

  $effect(() => {
    if (!open || showNotices || !pendingFallbackFocus || !speechCatalogReady) return;
    pendingFallbackFocus = false;
    if (closeButton === undefined || document.activeElement !== closeButton) return;
    checkedSpeechRadio()?.focus({ preventScroll: true });
  });

  function handleDialogClose(): void {
    wasOpen = false;
    disarm();
    showNotices = false;
    pendingFallbackFocus = false;
    closeDropdowns();
    if (closingProgrammatically) {
      closingProgrammatically = false;
      return;
    }
    onclose();
  }

  async function closeNotices(): Promise<void> {
    showNotices = false;
    await tick();
    noticesButton?.focus();
  }

  // The installed models, once listed; null while loading or when Ollama is down.
  const listed = $derived(models !== null && !ollamaDown ? models : null);

  /** A dropdown's options for the saved model `value`, as [value, text] pairs. */
  function options(value: string): [string, string][] {
    if (listed === null) return value === '' ? [] : [[value, value]];
    const installed = listed.map((name): [string, string] => [name, name]);
    return value !== '' && !listed.includes(value) ? [[value, `${value} (not installed)`], ...installed] : installed;
  }

  /** The silence splits the window offers, in ms, as [value, text] pairs. */
  const SPLITS: [number, string][] = [
    [0, 'Off'],
    [1500, '1.5 s'],
    [2500, '2.5 s'],
    [4000, '4 s'],
  ];

  /** The split options for the saved `ms`: the four, after `ms` itself when it is none of them. */
  function splits(ms: number): [number, string][] {
    return SPLITS.some(([value]) => value === ms) ? SPLITS : [[ms, `${ms / 1000} s`], ...SPLITS];
  }
</script>

<dialog
  id="settings"
  class="settings"
  aria-labelledby="settings-title"
  bind:this={dialog}
  onclose={handleDialogClose}
  onpointerdown={(e) => {
    pressedBackdrop = e.target === e.currentTarget;
  }}
  onclick={(e) => {
    if (pressedBackdrop && e.target === e.currentTarget) e.currentTarget.close();
  }}
>
  {#if open && !web}
    <div class="modal-drag-region" aria-hidden="true" data-tauri-drag-region></div>
  {/if}
  <div class="settings-head">
    <h2 id="settings-title">Settings</h2>
    <button
      type="button"
      class="icon quiet"
      aria-label="Close"
      bind:this={closeButton}
      onblur={() => {
        pendingFallbackFocus = false;
      }}
      onclick={() => {
        dialog?.close();
      }}
    >
      <Icon name="xmark" />
    </button>
  </div>
  <div class="settings-body" bind:this={settingsBody}>
  {#if showNotices}
    <Notices onclose={() => { void closeNotices(); }} />
  {:else}
  <div class="settings-cols">
    <div class="settings-col">
      <h3 class="section">Speech model</h3>
      <EngineChoice
        models={speechModels}
        installed={speechInstalled}
        catalogReady={speechCatalogReady}
        {effectiveModel}
        {download}
        disabled={speechBusy}
        onselect={onselectspeechmodel}
        ondownload={ondownloadspeechmodel}
      />
      {#if !web}
        <div class="vocabulary" role="group" aria-label="Speech model folder">
          <span class="caption" aria-hidden="true">Speech model folder</span>
          <div class="row">
            <input readonly aria-label="Speech model folder" value={fileName(settings.modelFolder)} title={settings.modelFolder} />
            <button type="button" onclick={onbrowsemodel}>Browse…</button>
          </div>
        </div>
        <h3 class="section">Vocabulary</h3>
        <div class="vocabulary" role="group" aria-label="Vocabulary file">
          <span class="caption" aria-hidden="true">Vocabulary file</span>
          <div class="row">
            <input readonly aria-label="Vocabulary file" value={fileName(settings.vocabulary)} title={settings.vocabulary} />
            <button type="button" onclick={onbrowse}>Browse…</button>
            <button type="button" onclick={onopenvocabulary}>Open in Text Editor</button>
          </div>
        </div>
        <div class="vocabulary" role="group" aria-label="Learned vocabulary file">
          <span class="caption" aria-hidden="true">Learned vocabulary file</span>
          <div class="row">
            <input readonly aria-label="Learned vocabulary file" value={fileName(settings.learnedVocabulary)} title={settings.learnedVocabulary} />
            <button type="button" onclick={onbrowselearned}>Browse…</button>
            <button type="button" onclick={onopenlearned}>Open in Text Editor</button>
          </div>
        </div>
      {/if}
    </div>
    <div class="settings-col">
      <h3 class="section">Recording</h3>
      <label for="silence-split">Split into parts at a pause</label>
      <Dropdown
        bind:this={silenceDropdown}
        id="silence-split"
        label="Split into parts at a pause"
        disabled={!settingsReady}
        value={String(settings.silenceSplitMs)}
        options={splits(settings.silenceSplitMs).map(([ms, text]): [string, string] => [String(ms), text])}
        onchange={(v: string) => {
          onsilencesplit(Number(v));
        }}
      />
      {#if !web}
        <div class="vocabulary" role="group" aria-label="Toggle dictation shortcut">
          <span class="caption" aria-hidden="true">Toggle dictation shortcut</span>
          <div class="row">
            <button
              type="button"
              aria-label={`Toggle dictation shortcut: ${shown}`}
              aria-keyshortcuts={shortcutAria(settings.toggleShortcut)}
              title={shortcutAria(settings.toggleShortcut)}
              onclick={(e) => {
                // WebKit on macOS does not focus a clicked button, and the
                // keys are read from the focused one.
                e.currentTarget.focus();
                setArmed('toggle');
              }}
              onblur={() => {
                if (armed === 'toggle') disarm();
              }}
              onkeydown={(e) => {
                if (armed !== 'toggle') return;
                // Every key belongs to the capture: the modal must not see the
                // Escape that would close it, nor Space or Return that would click
                // the button again.
                e.preventDefault();
                const capture = captureShortcut(e);
                if (capture.kind === 'ignore') return;
                if (capture.kind === 'cancel') {
                  disarm();
                } else if (capture.kind === 'needsModifier') {
                  refusal = 'A shortcut needs ⌥ or ⌘.';
                } else if (capture.kind === 'badKey') {
                  refusal = 'That key cannot be a shortcut.';
                } else if (capture.value === settings.pauseShortcut) {
                  refusal = 'That shortcut is the pause shortcut.';
                } else {
                  disarm();
                  onshortcut(capture.value);
                }
              }}
            >
              {shown}
            </button>
          </div>
        </div>
        <div class="vocabulary" role="group" aria-label="Pause shortcut">
          <span class="caption" aria-hidden="true">Pause shortcut</span>
          <div class="row">
            <button
              type="button"
              aria-label={`Pause shortcut: ${pauseShown}`}
              aria-keyshortcuts={shortcutAria(settings.pauseShortcut) || undefined}
              title={shortcutAria(settings.pauseShortcut) || undefined}
              onclick={(e) => {
                // WebKit on macOS does not focus a clicked button, and the
                // keys are read from the focused one.
                e.currentTarget.focus();
                setArmed('pause');
              }}
              onblur={() => {
                if (armed === 'pause') disarm();
              }}
              onkeydown={(e) => {
                if (armed !== 'pause') return;
                e.preventDefault();
                const capture = captureShortcut(e);
                if (capture.kind === 'ignore') return;
                if (capture.kind === 'cancel') {
                  disarm();
                } else if (capture.kind === 'needsModifier') {
                  refusal = 'A shortcut needs ⌥ or ⌘.';
                } else if (capture.kind === 'badKey') {
                  refusal = 'That key cannot be a shortcut.';
                } else if (capture.value === settings.toggleShortcut) {
                  refusal = 'That shortcut is the toggle shortcut.';
                } else {
                  disarm();
                  onpauseshortcut(capture.value);
                }
              }}
            >
              {pauseShown}
            </button>
          </div>
        </div>
        <div class="auto-paste">
          <label class="switch">
            <input
              type="checkbox"
              aria-describedby="auto-paste-description"
              checked={settings.autoPaste}
              onchange={(e) => {
                onautopaste(e.currentTarget.checked);
              }}
            />
            Paste automatically
          </label>
          <p id="auto-paste-description">
            Finish with {shortcutGlyphs(committedToggleShortcut)} to paste at the cursor in another app.
          </p>
          <div class="paste-permission">
            {#if settings.autoPaste && pasteAccessNeeded}
              <span>Allow Scriber to paste.</span>
              <button type="button" onclick={onaccessibilityopen}>Open Accessibility…</button>
            {/if}
          </div>
        </div>
        <label class="switch">
          <input
            type="checkbox"
            role="switch"
            checked={settings.copySound}
            onchange={(e) => {
              oncopysound(e.currentTarget.checked);
            }}
          />
          Play a sound when recording starts and when the transcript is copied
        </label>
        <label class="switch">
          <input
            type="checkbox"
            role="switch"
            checked={settings.copyNotification}
            onchange={(e) => {
              oncopynotification(e.currentTarget.checked);
            }}
          />
          Show a notification when the transcript is copied
        </label>
      {/if}
      <h3 class="section">Local AI</h3>
      <label class="switch">
        <input
          type="checkbox"
          role="switch"
          disabled={!settingsReady || ollamaDown}
          checked={settings.cleanup}
          onchange={(e) => {
            oncleanup(e.currentTarget.checked);
          }}
        />
        Enable post-processing with local AI (Ollama)
      </label>
      <label for="cleanup-model">Post-processing model</label>
      <Dropdown
        bind:this={cleanupDropdown}
        id="cleanup-model"
        label="Post-processing model"
        disabled={!settingsReady || listed === null || listed.length === 0}
        placeholder={listed !== null && listed.length === 0 ? 'No models installed' : 'Choose a model…'}
        value={settings.cleanupModel}
        options={options(settings.cleanupModel)}
        onchange={oncleanupmodel}
      />
      <label class="switch">
        <input
          type="checkbox"
          role="switch"
          disabled={!settingsReady || ollamaDown}
          checked={settings.summaries}
          onchange={(e) => {
            onsummaries(e.currentTarget.checked);
          }}
        />
        Generate library titles with local AI (Ollama)
      </label>
      <label for="summary-model">Title model</label>
      <Dropdown
        bind:this={summaryDropdown}
        id="summary-model"
        label="Title model"
        disabled={!settingsReady || listed === null || listed.length === 0}
        placeholder={listed !== null && listed.length === 0 ? 'No models installed' : 'Choose a model…'}
        value={settings.summaryModel}
        options={options(settings.summaryModel)}
        onchange={onsummarymodel}
      />
      {#if web}
        <div class="vocabulary" role="group" aria-label="Server">
          <span class="caption" aria-hidden="true">Server</span>
          <div class="row">
            <input readonly aria-label="Server" value={effectiveOrigin} title={effectiveOrigin} />
            <button type="button" bind:this={connectButton} onclick={onconnect}>Connect</button>
          </div>
        </div>
      {/if}
      <div class="status-row">
        <p class="note" class:visually-hidden={alertText !== null} title={ollamaDown ? ollamaReason : undefined}>{ollamaDown ? 'Local AI needs Ollama. Install or start Ollama, then reopen Settings.' : ''}</p>
        {#if alertText !== null}
          <p class="error" role="alert" title={alertText}>{alertText}</p>
        {/if}
        {#if showCatalogRetry}
          <button type="button" class="row-action" disabled={speechCatalogLoading} onclick={onretryspeechmodels}>Retry</button>
        {:else if showDownloadRetry}
          <button type="button" class="row-action" disabled={speechBusy} onclick={onretrydownload}>Retry download</button>
        {/if}
      </div>
      {#if open && !web}
        <UpdatesSection {settings} {settingsReady} {version} {onautocheck} />
      {/if}
      <h3 class="section">About</h3>
      <div class="about">
        <span class="version" title={version !== '' ? `Scriber ${version}` : undefined}>{version !== '' ? `Scriber ${version}` : 'Scriber'}</span>
        {#if !web}
          <button type="button" class="quiet reset" class:done={resetDone} bind:this={resetButton} aria-haspopup="dialog" onclick={askReset}>
            <span class="reset-label" aria-hidden={resetDone}>Reset to defaults</span>
            <span class="reset-done" role="status">{#if resetDone}<Icon name="check" />Reset{/if}</span>
          </button>
        {/if}
        <button
          type="button"
          bind:this={noticesButton}
          onclick={() => {
            pendingFallbackFocus = false;
            showNotices = true;
          }}
        >
          Notices
        </button>
      </div>
    </div>
  </div>
  {/if}
  </div>
</dialog>

<ResetConfirm bind:this={resetConfirm} {web} {onreset} ondone={showResetDone} onclosed={() => { if (dialog?.open) resetButton?.focus(); }} />

<style>
  .about {
    gap: 8px;
  }

  .about .version {
    margin-right: auto;
    min-width: 0;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }

  .about button {
    flex-shrink: 0;
    white-space: nowrap;
  }

  /* The label keeps its box while the check shows over it, so nothing in the row moves. */
  .reset {
    position: relative;
    padding-inline: 8px;
  }

  .reset.done .reset-label {
    visibility: hidden;
  }

  .reset-done {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    color: var(--success);
    pointer-events: none;
  }
</style>
