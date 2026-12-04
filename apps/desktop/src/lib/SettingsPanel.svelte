<script lang="ts">
  // The settings: the vocabulary file (the glossary that steers
  // transcription), the learned vocabulary file (the terms learning
  // remembers) and the speech model's folder (where the 1.6 GB model is
  // downloaded and read, so apps can share one copy), each shown as its name,
  // the full path as tooltip and accessible description, with
  // Browse… on all three, Open in Text Editor on the two text files (which
  // creates it empty when missing), and under each text file a Manage…
  // button that opens the in-app vocabulary editor (VocabularyEditor) on that
  // list; then the
  // silence split, "Split into parts at a pause" (Off, 1.5 s, 2.5 s or 4 s; a
  // saved value outside those four is shown first, so it is never lost); then
  // "Move recordings to the Trash after" (Off, 30 days, 90 days or 1 year),
  // the automatic clearing of old recordings; then
  // the "Play a sound when the transcript is copied" switch, which turns the
  // menu bar's copy sound on and off; then the "Paste into the app you were
  // using" switch (a dictation finished from the global shortcut or the menu
  // bar is pasted with ⌘V), with one line under it saying whether macOS lets
  // Scriber paste (Accessibility, read each time the modal opens) and
  // Open System Settings…, which opens the Accessibility pane; both
  // sentences fit one line, so the answer never moves anything; then two more switches, each followed by
  // its model: post-processing of each transcript
  // by the local model (glossary fixes and spoken self-corrections), and
  // summaries by the local model. Under the post-processing switch, outside
  // the web app, "Cleanup backend" chooses Local AI (Ollama, the default) or
  // Claude (Sonnet through the user's claude CLI), with one reserved
  // two-line note under it: transcripts stay on this Mac, or are sent to
  // Anthropic (the only feature that sends text off the Mac, said plainly);
  // with Claude the post-processing model picker is disabled (library titles
  // stay on Ollama). The models are chosen from the ones Ollama
  // has installed, listed each time the modal opens (`models` is null while
  // the listing is in flight). While listing, and when Ollama cannot be
  // reached, each dropdown shows only its saved model and is disabled; once
  // listed, a saved model that is not installed is still shown, marked
  // "(not installed)". When Ollama is down one note says so, with the reason
  // on hover. The switches stay enabled in every state, so local AI can
  // always be turned off. Nothing else shows status about Ollama: a cleanup
  // that fails leaves Whisper's text, and a summary simply replaces the
  // excerpt when it lands. The modal ends with the app's version when it can
  // be read.
  import { untrack } from 'svelte';

  import {
    captureShortcut,
    CLEANUP_BACKENDS,
    CLEANUP_CLAUDE,
    CLEANUP_LOCAL,
    cleanupSwitch,
    fileName,
    PASTE_ALLOWED,
    PASTE_NEEDS_PERMISSION,
    shortcutAria,
    shortcutGlyphs,
    TRASH_AFTER,
  } from './format';
  import type { CleanupBackend, Settings, TermList } from './types';

  interface Props {
    settings: Settings;
    open: boolean;
    error: string | null;
    models: string[] | null;
    ollamaDown: boolean;
    ollamaReason: string;
    version: string;
    web?: boolean;
    settingsReady?: boolean;
    effectiveOrigin?: string;
    initialFocus?: 'default' | 'connect';
    onconnect?: () => void;
    onsummaries: (on: boolean) => void;
    oncleanup: (on: boolean) => void;
    onsummarymodel: (name: string) => void;
    oncleanupmodel: (name: string) => void;
    oncleanupbackend: (backend: CleanupBackend) => void;
    onbrowse: () => void;
    onopenvocabulary: () => void;
    onbrowselearned: () => void;
    onopenlearned: () => void;
    onmanage: (list: TermList) => void;
    onbrowsemodel: () => void;
    onsilencesplit: (ms: number) => void;
    ontrashafter: (days: number) => void;
    onshortcut: (value: string) => void;
    onpauseshortcut: (value: string) => void;
    oncopysound: (on: boolean) => void;
    onpasteintoapp: (on: boolean) => void;
    onopenaccessibility: () => void;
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
    web = false,
    settingsReady = true,
    effectiveOrigin = '',
    initialFocus = 'default',
    onconnect,
    onsummaries,
    oncleanup,
    onsummarymodel,
    oncleanupmodel,
    oncleanupbackend,
    onbrowse,
    onopenvocabulary,
    onbrowselearned,
    onopenlearned,
    onmanage,
    onbrowsemodel,
    onsilencesplit,
    ontrashafter,
    onshortcut,
    onpauseshortcut,
    oncopysound,
    onpasteintoapp,
    onopenaccessibility,
    onclose,
  }: Props = $props();

  let dialog = $state<HTMLDialogElement>();
  let path = $state<HTMLInputElement>();
  let silenceSplit = $state<HTMLSelectElement>();
  let connectButton = $state<HTMLButtonElement>();
  // Which shortcut button is capturing the next key press, and why the last
  // press was refused.
  let armed = $state<'toggle' | 'pause' | null>(null);
  let refusal = $state<string | null>(null);
  // What each button shows: the saved shortcut as glyphs, or the capture's prompt.
  const shown = $derived(armed === 'toggle' ? 'Press a shortcut…' : shortcutGlyphs(settings.toggleShortcut));
  const pauseShown = $derived(armed === 'pause' ? 'Press a shortcut…' : settings.pauseShortcut === '' ? 'None' : shortcutGlyphs(settings.pauseShortcut));
  // Whether the press that led to a click began on the overlay, so that a
  // drag from inside the modal released on the overlay does not close it.
  let pressedBackdrop = false;
  let closingProgrammatically = false;
  let wasOpen = false;

  /** Synchronously closes the native modal without firing the user-dismissal callback. */
  export function closeDialog(): void {
    wasOpen = false;
    if (dialog?.open) {
      closingProgrammatically = true;
      dialog.close();
    }
  }

  $effect(() => {
    if (!open || wasOpen) return;
    wasOpen = true;
    if (dialog !== undefined && !dialog.open) {
      dialog.showModal();
    }
    const target = untrack(() => initialFocus);
    if (target === 'connect' && connectButton !== undefined) {
      connectButton.focus();
    } else {
      // The heading row comes first, but the settings themselves are what opens.
      (path ?? silenceSplit)?.focus();
    }
  });

  function handleDialogClose(): void {
    wasOpen = false;
    if (closingProgrammatically) {
      closingProgrammatically = false;
      return;
    }
    onclose();
  }

  // The line under the paste switch: whether macOS lets Scriber paste.
  const permission = $derived(settings.pastePermission ? PASTE_ALLOWED : PASTE_NEEDS_PERMISSION);

  // Whether post-processing asks Claude, which leaves the cleanup model unused.
  const claude = $derived(settings.cleanupBackend === 'claude');

  /** Saves the backend the dropdown chose. */
  function chooseBackend(event: Event & { currentTarget: HTMLSelectElement }): void {
    oncleanupbackend(event.currentTarget.value === 'claude' ? 'claude' : 'ollama');
  }

  // The installed models, once listed; null while loading or when Ollama is down.
  const listed = $derived(models !== null && !ollamaDown ? models : null);

  // Each option carries its own `selected` (and its value through a spread):
  // Svelte compiles `<select value>` and `<option {value}>` to an inline
  // `?? ''` fallback that a string value never takes.

  /** A dropdown's options for the saved model `value`, as [value, text] pairs. */
  function options(value: string): [string, string][] {
    if (listed === null) return [[value, value]];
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
  <div class="settings-head">
    <h2 id="settings-title">Settings</h2>
    <button
      type="button"
      class="icon quiet"
      aria-label="Close"
      onclick={() => {
        dialog?.close();
      }}
    >
      <svg aria-hidden="true" viewBox="0 0 16 16" width="14" height="14">
        <path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" d="M3 3l10 10M13 3L3 13" />
      </svg>
    </button>
  </div>
  <div class="settings-body">
  {#if !web}
    <div class="vocabulary" role="group" aria-label="Vocabulary file">
      <span class="caption" aria-hidden="true">Vocabulary file</span>
      <div class="row">
        <input readonly bind:this={path} aria-label="Vocabulary file" value={fileName(settings.vocabulary)} title={settings.vocabulary} />
        <button type="button" onclick={onbrowse}>Browse…</button>
        <button type="button" onclick={onopenvocabulary}>Open in Text Editor</button>
      </div>
      <div class="row">
        <button type="button" aria-haspopup="dialog" onclick={() => { onmanage('vocabulary'); }}>Manage vocabulary…</button>
      </div>
    </div>
    <div class="vocabulary" role="group" aria-label="Learned vocabulary file">
      <span class="caption" aria-hidden="true">Learned vocabulary file</span>
      <div class="row">
        <input readonly aria-label="Learned vocabulary file" value={fileName(settings.learnedVocabulary)} title={settings.learnedVocabulary} />
        <button type="button" onclick={onbrowselearned}>Browse…</button>
        <button type="button" onclick={onopenlearned}>Open in Text Editor</button>
      </div>
      <div class="row">
        <button type="button" aria-haspopup="dialog" onclick={() => { onmanage('learned'); }}>Manage learned vocabulary…</button>
      </div>
    </div>
    <div class="vocabulary" role="group" aria-label="Speech model folder">
      <span class="caption" aria-hidden="true">Speech model folder</span>
      <div class="row">
        <input readonly aria-label="Speech model folder" value={fileName(settings.modelFolder)} title={settings.modelFolder} />
        <button type="button" onclick={onbrowsemodel}>Browse…</button>
      </div>
    </div>
  {/if}
  <label for="silence-split">Split into parts at a pause</label>
  <select
    id="silence-split"
    bind:this={silenceSplit}
    disabled={!settingsReady}
    onchange={(e) => {
      onsilencesplit(Number(e.currentTarget.value));
    }}
  >
    {#each splits(settings.silenceSplitMs) as [ms, text] (ms)}
      {@const value = String(ms)}
      <option {...{ value }} selected={ms === settings.silenceSplitMs}>{text}</option>
    {/each}
  </select>
  <label for="trash-after">Move recordings to the Trash after</label>
  <select
    id="trash-after"
    disabled={!settingsReady}
    onchange={(e) => {
      ontrashafter(Number(e.currentTarget.value));
    }}
  >
    {#each TRASH_AFTER as [days, text] (days)}
      {@const value = String(days)}
      <option {...{ value }} selected={days === settings.trashAfterDays}>{text}</option>
    {/each}
  </select>
  {#if !web}
    <div class="vocabulary" role="group" aria-label="Toggle dictation shortcut">
      <span class="caption" aria-hidden="true">Toggle dictation shortcut</span>
      <div class="row">
        <button
          type="button"
          aria-label={`Toggle dictation shortcut: ${shown}`}
          aria-keyshortcuts={shortcutAria(settings.toggleShortcut)}
          title={shortcutAria(settings.toggleShortcut)}
          onclick={() => {
            armed = 'toggle';
            refusal = null;
          }}
          onkeydown={(e) => {
            if (armed !== 'toggle') return;
            // Every key belongs to the capture: the modal must not see the
            // Escape that would close it, nor Space or Return that would click
            // the button again.
            e.preventDefault();
            const capture = captureShortcut(e);
            if (capture.kind === 'cancel') {
              armed = null;
              refusal = null;
            } else if (capture.kind === 'needsModifier') {
              refusal = 'A shortcut needs ⌥ or ⌘.';
            } else if (capture.kind === 'badKey') {
              refusal = 'That key cannot be a shortcut.';
            } else if (capture.value === settings.pauseShortcut) {
              refusal = 'That shortcut is the pause shortcut.';
            } else {
              armed = null;
              refusal = null;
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
          onclick={() => {
            armed = 'pause';
            refusal = null;
          }}
          onkeydown={(e) => {
            if (armed !== 'pause') return;
            e.preventDefault();
            const capture = captureShortcut(e);
            if (capture.kind === 'cancel') {
              armed = null;
              refusal = null;
            } else if (capture.kind === 'needsModifier') {
              refusal = 'A shortcut needs ⌥ or ⌘.';
            } else if (capture.kind === 'badKey') {
              refusal = 'That key cannot be a shortcut.';
            } else if (capture.value === settings.toggleShortcut) {
              refusal = 'That shortcut is the toggle shortcut.';
            } else {
              armed = null;
              refusal = null;
              onpauseshortcut(capture.value);
            }
          }}
        >
          {pauseShown}
        </button>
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
      Play a sound when the transcript is copied
    </label>
    <label class="switch">
      <input
        type="checkbox"
        role="switch"
        checked={settings.pasteIntoApp}
        aria-describedby="paste-permission"
        onchange={(e) => {
          onpasteintoapp(e.currentTarget.checked);
        }}
      />
      Paste into the app you were using
    </label>
    <div class="vocabulary" role="group" aria-label="Accessibility permission">
      <p id="paste-permission" class="permission" title={permission}>{permission}</p>
      <div class="row">
        <button type="button" onclick={onopenaccessibility}>Open System Settings…</button>
      </div>
    </div>
  {/if}
  <label class="switch">
    <input
      type="checkbox"
      role="switch"
      disabled={!settingsReady}
      checked={settings.cleanup}
      onchange={(e) => {
        oncleanup(e.currentTarget.checked);
      }}
    />
    {cleanupSwitch(settings.cleanupBackend)}
  </label>
  {#if !web}
    <label for="cleanup-backend">Cleanup backend</label>
    <select id="cleanup-backend" disabled={!settingsReady} aria-describedby="cleanup-privacy" onchange={chooseBackend}>
      {#each CLEANUP_BACKENDS as [value, text] (value)}
        <option {...{ value }} selected={value === settings.cleanupBackend}>{text}</option>
      {/each}
    </select>
    <p id="cleanup-privacy" class="privacy" class:off-mac={claude}>{claude ? CLEANUP_CLAUDE : CLEANUP_LOCAL}</p>
  {/if}
  <label for="cleanup-model">Post-processing model</label>
  <select
    id="cleanup-model"
    disabled={!settingsReady || listed === null || claude}
    onchange={(e) => {
      oncleanupmodel(e.currentTarget.value);
    }}
  >
    {#each options(settings.cleanupModel) as [value, text] (value)}
      <option {...{ value }} selected={value === settings.cleanupModel}>{text}</option>
    {/each}
  </select>
  <label class="switch">
    <input
      type="checkbox"
      role="switch"
      disabled={!settingsReady}
      checked={settings.summaries}
      onchange={(e) => {
        onsummaries(e.currentTarget.checked);
      }}
    />
    Generate library titles with local AI (Ollama)
  </label>
  <label for="summary-model">Title model</label>
  <select
    id="summary-model"
    disabled={!settingsReady || listed === null}
    onchange={(e) => {
      onsummarymodel(e.currentTarget.value);
    }}
  >
    {#each options(settings.summaryModel) as [value, text] (value)}
      <option {...{ value }} selected={value === settings.summaryModel}>{text}</option>
    {/each}
  </select>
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
    <p class="note" class:visually-hidden={error !== null} title={ollamaDown ? ollamaReason : undefined}>{ollamaDown ? 'Local AI needs Ollama. Start Ollama, then reopen Settings.' : ''}</p>
    {#if error !== null || refusal !== null}
      <p class="error" role="alert" title={error ?? refusal}>{error ?? refusal}</p>
    {/if}
  </div>
  {#if version !== ''}
    <p class="version">Version {version}</p>
  {/if}
  </div>
</dialog>
