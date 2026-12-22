<script lang="ts">
  // The dictation screen: New, Record, Pause, Resume, Done; the transcript
  // appears in an editable box and is already on the clipboard. Every rule
  // lives in the core; this file shows its snapshot and sends the user's
  // actions. Patterns: docs/tauri-design-notes.md. The library drawer on the
  // left lists past dictations; selecting one shows it in place of the
  // recorder until New.
  import { onMount, tick, untrack } from 'svelte';

  import {
    accessibilityOpen,
    accessibilityStatus,
    act,
    appVersion,
    configureWebConnection,
    dictationState,
    errorText,
    INITIAL_WEB_UI_STATE,
    inputDevices,
    isWebBackend,
    libraryCopy,
    libraryGet,
    libraryList,
    learnedVocabularyOpen,
    observeWebConnectDecision,
    onDictationChanged,
    ollamaModels,
    onFullscreenChanged,
    onLevel,
    onWebRebind,
    onWebUiStateChanged,
    pickModelFolder,
    pickVocabularyFile,
    projectWebSnapshot,
    retryWebConnection,
    settingsGet,
    settingsReset,
    settingsSet,
    shortcutsCapture,
    speechModels,
    vocabularyOpen,
    WebCopyError,
    windowFullscreen,
    type WebAttemptFailureCode,
    type WebConnectionConfig,
    type WebUiState,
  } from './lib/bridge';
  import {
    activeMicrophone,
    allowed,
    bars,
    barCount,
    controlsFor,
    DEFAULT_PAUSE_SHORTCUT,
    DEFAULT_TOGGLE_SHORTCUT,
    downloadText,
    formatElapsed,
    percent,
    pushLevel,
    shortcut,
    opensSettings,
    SETTINGS_SHORTCUT,
    LIBRARY_WIDTH_DEFAULT,
    SHORTCUTS,
    statusAlert,
    statusLine,
  } from './lib/format';
  import ConnectPanel from './lib/ConnectPanel.svelte';
  import CopyButton from './lib/CopyButton.svelte';
  import Icon from './lib/Icon.svelte';
  import type { IconName } from './lib/icons';
  import LibraryDrawer from './lib/LibraryDrawer.svelte';
  import MicrophoneMenu from './lib/MicrophoneMenu.svelte';
  import SettingsPanel from './lib/SettingsPanel.svelte';
  import { isIPad, isStandalone } from './lib/standalone';
  import type { Action, InputDevices, LibraryEntry, Settings, Snapshot, SpeechModelId, SpeechModelSpec } from './lib/types';

  let snapshot = $state<Snapshot | null>(null);
  let loadError = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let busy = $state(false);
  let draft = $state('');
  let version = $state('');
  // While recording, the running segment's time is counted here: the core
  // only knows the length of segments that are closed.
  let recordingSince = $state<number | null>(null);
  let now = $state(Date.now());
  // The input levels the waveform draws, oldest first. Kept while paused,
  // cleared once the session leaves recording and paused.
  let levels = $state<number[]>([]);
  // The waveform's width in px, which sets how many bars fit.
  let waveWidth = $state(0);
  // Set when a Space keydown ran a shortcut, so its keyup cannot also click
  // a focused button.
  let swallowSpaceUp = false;
  // Whether the focused element got its focus from a click rather than the
  // keyboard. (Chromium's :focus-visible cannot tell: any key press makes the
  // focused element match it.)
  let pointerDown = false;
  let focusFromPointer = false;
  // Where Space and Return type rather than act (a switch toggles on Space).
  const TEXT_FIELDS =
    'textarea, select, input:not([type=button], [type=checkbox], [type=radio], [type=submit], [type=reset]), input[role=switch]';

  // One capture call at a time: two sent back to back (moving between the
  // shortcut buttons) must reach the shell in order.
  let captureCalls = Promise.resolve();
  function setShortcutCapture(active: boolean): void {
    captureCalls = captureCalls.then(() => shortcutsCapture(active)).catch(() => undefined);
  }

  const DEFAULT_SETTINGS: Settings = {
    summaries: true,
    libraryOpen: true,
    vocabulary: '',
    cleanup: false,
    summaryModel: '',
    cleanupModel: '',
    libraryWidth: LIBRARY_WIDTH_DEFAULT,
    inputDevice: '',
    silenceSplitMs: 0,
    keepSegments: false,
    learnedVocabulary: '',
    modelFolder: '',
    toggleShortcut: DEFAULT_TOGGLE_SHORTCUT,
    pauseShortcut: DEFAULT_PAUSE_SHORTCUT,
    copySound: true,
    copyNotification: true,
    speechModel: '',
    autoCheckUpdates: false,
    autoPaste: false,
  };

  interface SettingsWrite {
    id: number;
    gen: number;
    patch: Partial<Settings>;
    isModelAction: boolean;
    optimisticSpeechModel: SpeechModelId | null;
    errorTarget: 'settings' | 'toggle';
    rollbackOnFailure: boolean;
    onAccepted?: ((saved: Settings, previous: Settings) => void) | undefined;
    /** Set for Reset to defaults, which sends no patch: told the refusal, or null once saved. */
    onReset?: (refused: string | null) => void;
  }

  interface PendingSpeechSwitch {
    opId: number;
    gen: number;
    target: SpeechModelId;
    baseRevision: number;
    replySettled: boolean;
    confirmed: boolean;
    confirmedRevision: number | null;
    superseded: boolean;
    reconcileSeq: number | null;
  }

  // The latest server/engine-accepted settings, and what the UI shows (which
  // layers queued local edits on top so an earlier reply cannot clobber them).
  let acceptedSettings = $state.raw<Settings>({ ...DEFAULT_SETTINGS });
  let settings = $state<Settings>({ ...DEFAULT_SETTINGS });
  let settingsWriteSeq = 0;
  let activeSettingsWrite: SettingsWrite | null = null;
  let settingsWriteQueue: SettingsWrite[] = [];
  let modelActionPending = $state(false);
  let pendingSpeechModel = $state<SpeechModelId | null>(null);
  let pendingSpeechSwitch: PendingSpeechSwitch | null = null;
  let pendingReplySpeechRevision: number | null = null;
  let speechReconcileSeq = 0;
  let activeModelRetryId = 0;
  let settingsOpen = $state(false);
  let pasteAccess = $state<boolean | null>(null);
  let pasteAccessRead = 0;
  let settingsPanel = $state<{ closeDialog: () => void }>();
  let settingsInitialFocus = $state<'default' | 'connect'>('default');
  let settingsButton = $state<HTMLButtonElement>();
  let dockSettingsButton = $state<HTMLButtonElement>();
  let dockConnectButton = $state<HTMLButtonElement>();
  let entryHeading = $state<HTMLHeadingElement>();
  let phone = $state(false);
  let phoneLibraryOpen = $state(false);
  let settingsFromPointer = false;
  let settingsError = $state<string | null>(null);
  let settingsLoaded = $state(!isWebBackend());
  // The speech model catalog and verified installed IDs, refreshed on Settings
  // open, folder change, identity/download transitions and web rebind.
  let speechCatalogModels = $state<SpeechModelSpec[]>([]);
  let speechInstalled = $state<SpeechModelId[]>([]);
  let speechCatalogReady = $state(false);
  let speechCatalogLoading = $state(false);
  let speechCatalogError = $state<string | null>(null);
  let speechCatalogSeq = 0;
  let speechCatalogInFlightKey: string | null = null;
  // The installed Ollama models, listed each time Settings opens; null while
  // the listing is in flight.
  let models = $state<string[] | null>(null);
  // Whether the last listing could not reach Ollama, and why.
  let ollamaDown = $state(false);
  let ollamaReason = $state('');
  // Which listing is the latest, so a slow earlier answer cannot overwrite it.
  let modelListing = 0;
  // The input devices as last listed (null before the first answer), why the
  // latest listing failed, and which listing is the latest.
  let inputs = $state<InputDevices | null>(null);
  let inputsError = $state<string | null>(null);
  let inputListing = 0;
  // A failure to save the drawer's open state or width, shown in the band.
  let toggleError = $state<string | null>(null);
  let fullscreen = $state(false);
  let entries = $state<LibraryEntry[]>([]);
  let libraryError = $state<string | null>(null);
  // The highest libraryRevision the list has been fetched for.
  let listedRevision = -1;
  // Which fetch is the latest, so a slow earlier answer cannot overwrite it.
  let listing = 0;
  // The library entry shown in place of the recorder, if any.
  let entry = $state<{ id: string; title: string; transcript: string | null } | null>(null);
  let entryError = $state<string | null>(null);
  let entryCopied = $state(false);

  function detectIpadStandalone(): boolean {
    const nav = navigator as {
      userAgent: string;
      platform: string;
      maxTouchPoints: number;
      standalone?: unknown;
    };
    return (
      isStandalone(window.matchMedia('(display-mode: standalone)').matches, nav.standalone) &&
      isIPad(nav.userAgent, nav.platform, nav.maxTouchPoints)
    );
  }

  const webBackend = isWebBackend();
  const ipadStandalone = webBackend && detectIpadStandalone();
  let webUi = $state<WebUiState>(INITIAL_WEB_UI_STATE);
  let sessionGeneration = 0;
  let entryRequest = 0;
  let resetSnapshotBaseline = false;
  let activeOrigin: string | null = null;
  let lastHandledAttemptKey = '';

  type ConnectOrigin = 'manual_settings' | 'auto' | 'manual_recovery';
  let connectOpen = $state(false);
  let connectOrigin = $state<ConnectOrigin | null>(null);
  let connectSubmitted = $state(false);
  let connectFeedback = $state<string | null>(null);
  let recoveryConnectButton = $state<HTMLButtonElement>();
  let pendingRecorderFocus = false;

  const webNeedsRecovery = $derived(
    webBackend &&
      webUi.connection.status === 'failed' &&
      (webUi.connection.failureCode === 'auth_4401' ||
        (!webUi.connection.priorAuth && webUi.connection.failureCode !== 'disconnect') ||
        webUi.connection.reason === 'configure' ||
        webUi.connection.reason === 'explicit_retry'),
  );
  const webRecoveryMessage = $derived(
    webUi.connection.status === 'failed' && webUi.connection.failureCode === 'auth_4401'
      ? 'Authentication refused.'
      : 'Could not connect to the Scriber server.',
  );
  const connectConnecting = $derived(
    connectSubmitted && webUi.connection.status === 'connecting',
  );
  const connectCanRetry = $derived(webUi.connection.status !== 'authenticated');

  const elapsed = $derived(
    snapshot === null ? 0 : snapshot.recordedMs + (recordingSince === null ? 0 : Math.max(0, now - recordingSince)),
  );
  const metering = $derived(snapshot?.phase === 'recording' || snapshot?.phase === 'paused');
  const displaySnapshot = $derived(
    snapshot === null ? null : webBackend ? projectWebSnapshot(snapshot, webUi) : snapshot,
  );
  const line = $derived(
    displaySnapshot === null
      ? ''
      : phone
        ? statusLine(displaySnapshot).replace(/^Click /, 'Tap ')
        : statusLine(displaySnapshot),
  );
  const alert = $derived(
    snapshot === null ? null : phone && webNeedsRecovery ? webRecoveryMessage : statusAlert(snapshot, actionError),
  );
  const entryAlert = $derived(phone && webNeedsRecovery ? webRecoveryMessage : entryError);
  const libraryOpen = $derived(phone ? phoneLibraryOpen : settings.libraryOpen);
  const latest = $derived(levels.at(-1) ?? 0);
  const speechBusy = $derived(
    modelActionPending ||
      pendingSpeechModel !== null ||
      (webBackend && !settingsLoaded) ||
      snapshot === null ||
      snapshot.phase === 'recording' ||
      snapshot.phase === 'paused' ||
      snapshot.phase === 'transcribing' ||
      snapshot.download !== null,
  );

  function speechCatalogStateKey(): string {
    const folder = acceptedSettings.modelFolder;
    const req = snapshot?.requestedModel ?? '';
    const eff = snapshot?.effectiveModel ?? '';
    const dl = snapshot?.download?.model ?? '';
    const err = snapshot?.modelError ?? '';
    return `${String(sessionGeneration)}|${folder}|${req}|${eff}|${dl}|${err}`;
  }

  function invalidateSpeechCatalog(clearModels: boolean): void {
    speechCatalogSeq += 1;
    speechCatalogInFlightKey = null;
    speechCatalogReady = false;
    speechCatalogLoading = false;
    speechCatalogError = null;
    speechInstalled = [];
    if (clearModels) speechCatalogModels = [];
  }

  function refreshSpeechModels(invalidate = false): void {
    const key = speechCatalogStateKey();
    if (speechCatalogInFlightKey === key) return;
    if (invalidate) {
      speechCatalogReady = false;
      speechInstalled = [];
    }
    speechCatalogSeq += 1;
    const seq = speechCatalogSeq;
    const gen = sessionGeneration;
    speechCatalogInFlightKey = key;
    speechCatalogLoading = true;
    speechCatalogError = null;
    speechModels().then(
      (info) => {
        if (seq !== speechCatalogSeq || gen !== sessionGeneration) return;
        speechCatalogInFlightKey = null;
        speechCatalogLoading = false;
        speechCatalogModels = info.models;
        speechInstalled = info.installed;
        speechCatalogReady = true;
        speechCatalogError = null;
      },
      (e: unknown) => {
        if (seq !== speechCatalogSeq || gen !== sessionGeneration) return;
        speechCatalogInFlightKey = null;
        speechCatalogLoading = false;
        speechCatalogReady = false;
        speechInstalled = [];
        speechCatalogError = errorText(e);
      },
    );
  }

  function clearPendingSettingsWrites(): void {
    settingsWriteSeq += 1;
    speechReconcileSeq += 1;
    activeSettingsWrite = null;
    settingsWriteQueue = [];
    modelActionPending = false;
    pendingSpeechModel = null;
    pendingSpeechSwitch = null;
    pendingReplySpeechRevision = null;
    activeModelRetryId += 1;
  }

  function applyQueuedPatches(base: Settings): Settings {
    const pending = activeSettingsWrite === null ? settingsWriteQueue : [activeSettingsWrite, ...settingsWriteQueue];
    let displayed = { ...base };
    for (const op of pending) {
      if (!op.isModelAction) displayed = { ...displayed, ...op.patch };
    }
    return displayed;
  }

  /** Takes a snapshot unless a newer one has already arrived (commands and events race). */
  function accept(next: Snapshot): void {
    if (!resetSnapshotBaseline && snapshot !== null && next.revision < snapshot.revision) return;
    resetSnapshotBaseline = false;
    const prev = snapshot;
    // A part closed at a silence moves time into recordedMs while recording
    // goes on: shift the running start by as much, so the shown time stays continuous.
    const t = Date.now();
    if (next.phase === 'recording' && prev?.phase === 'recording' && recordingSince !== null && next.recordedMs > prev.recordedMs)
      recordingSince = t - Math.max(0, prev.recordedMs + t - recordingSince - next.recordedMs);
    if (next.phase === 'recording') recordingSince ??= Date.now();
    else recordingSince = null;
    if (next.phase !== 'recording' && next.phase !== 'paused') levels = [];
    if (next.phase === 'finished' && (prev?.phase !== 'finished' || prev.text !== next.text)) draft = next.text;
    const becameReady = next.phase === 'ready' && prev?.phase !== 'ready';
    snapshot = next;
    const reconciledSpeech = next.requestedModel ?? '';
    if (pendingReplySpeechRevision === null || next.revision > pendingReplySpeechRevision) {
      pendingReplySpeechRevision = null;
      acceptedSettings = { ...acceptedSettings, speechModel: reconciledSpeech };
      if (!modelActionPending) {
        settings = { ...settings, speechModel: reconciledSpeech };
      }
    }
    if (pendingSpeechSwitch !== null) {
      const matchesTarget =
        next.requestedModel === pendingSpeechSwitch.target &&
        next.effectiveModel === pendingSpeechSwitch.target;
      if (!pendingSpeechSwitch.replySettled) {
        if (!pendingSpeechSwitch.confirmed && matchesTarget) {
          pendingSpeechSwitch.confirmed = true;
          pendingSpeechSwitch.confirmedRevision = next.revision;
          pendingSpeechModel = null;
        } else if (
          pendingSpeechSwitch.confirmed &&
          pendingSpeechSwitch.confirmedRevision !== null &&
          next.revision > pendingSpeechSwitch.confirmedRevision &&
          next.requestedModel !== pendingSpeechSwitch.target
        ) {
          pendingSpeechSwitch.superseded = true;
        }
      } else if (matchesTarget || next.revision > pendingSpeechSwitch.baseRevision) {
        pendingSpeechSwitch = null;
        pendingSpeechModel = null;
      }
    }
    if (pendingRecorderFocus) {
      pendingRecorderFocus = false;
      focusRecorderAfterConnect();
    }
    if (becameReady && !webBackend) listInputs();
    if (next.libraryRevision > listedRevision) void list(next.libraryRevision);
    const identityChanged =
      prev !== null &&
      (next.requestedModel !== prev.requestedModel || next.effectiveModel !== prev.effectiveModel);
    const downloadFinished = prev !== null && prev.download !== null && next.download === null;
    if (identityChanged || downloadFinished) {
      if (settingsOpen) refreshSpeechModels();
      else invalidateSpeechCatalog(false);
    }
  }

  /** Fetches the library for `revision`; only the latest fetch is kept. */
  async function list(revision: number): Promise<void> {
    listedRevision = Math.max(listedRevision, revision);
    listing += 1;
    const mine = listing;
    const gen = sessionGeneration;
    try {
      const got = await libraryList();
      if (mine !== listing || gen !== sessionGeneration) return;
      entries = got;
      libraryError = null;
    } catch (e) {
      if (mine === listing && gen === sessionGeneration) libraryError = errorText(e);
    }
  }

  function reconcileSpeechSwitch(opId: number, target: SpeechModelId, replyBaseRev: number): void {
    speechReconcileSeq += 1;
    const seq = speechReconcileSeq;
    const gen = sessionGeneration;
    pendingSpeechSwitch = {
      opId,
      gen,
      target,
      baseRevision: replyBaseRev,
      replySettled: true,
      confirmed: false,
      confirmedRevision: null,
      superseded: false,
      reconcileSeq: seq,
    };
    pendingSpeechModel = target;
    dictationState().then(
      (next) => {
        if (gen !== sessionGeneration || pendingSpeechSwitch?.reconcileSeq !== seq) return;
        const current = snapshot;
        pendingSpeechSwitch = null;
        pendingSpeechModel = null;
        pendingReplySpeechRevision = null;
        if (current !== null && next.revision < current.revision) {
          acceptedSettings = { ...acceptedSettings, speechModel: current.requestedModel ?? '' };
          settings = applyQueuedPatches(acceptedSettings);
          return;
        }
        accept(next);
      },
      () => {
        if (gen !== sessionGeneration || pendingSpeechSwitch?.reconcileSeq !== seq) return;
        pendingSpeechSwitch = null;
        pendingSpeechModel = null;
        pendingReplySpeechRevision = null;
      },
    );
  }

  function drainSettingsQueue(): void {
    if (activeSettingsWrite !== null) return;
    const nextOp = settingsWriteQueue.shift();
    if (nextOp === undefined) return;
    activeSettingsWrite = nextOp;
    if (pendingSpeechSwitch !== null && pendingSpeechSwitch.opId === nextOp.id && snapshot !== null) {
      pendingSpeechSwitch.baseRevision = snapshot.revision;
    }
    if (nextOp.onReset !== undefined) {
      drainReset(nextOp.onReset);
      return;
    }
    const payload: Settings = { ...acceptedSettings, ...nextOp.patch };
    settingsSet(payload).then(
      (saved) => {
        if (nextOp.gen !== sessionGeneration || activeSettingsWrite?.id !== nextOp.id) return;
        const previous = acceptedSettings;
        const ownedSwitch =
          pendingSpeechSwitch !== null && pendingSpeechSwitch.opId === nextOp.id ? pendingSpeechSwitch : null;
        if (!nextOp.isModelAction || ownedSwitch?.superseded === true) {
          acceptedSettings = { ...saved, speechModel: acceptedSettings.speechModel };
        } else {
          acceptedSettings = saved;
          if (snapshot !== null && (snapshot.requestedModel ?? '') !== saved.speechModel) {
            pendingReplySpeechRevision = snapshot.revision;
          }
        }
        activeSettingsWrite = null;
        if (nextOp.isModelAction) modelActionPending = false;
        if (ownedSwitch !== null) {
          const target = ownedSwitch.target;
          if (ownedSwitch.confirmed || saved.speechModel !== target) {
            pendingSpeechSwitch = null;
            pendingSpeechModel = null;
          } else {
            reconcileSpeechSwitch(nextOp.id, target, snapshot?.revision ?? -1);
          }
        }
        if (nextOp.errorTarget === 'settings') settingsError = null;
        else toggleError = null;
        settings = applyQueuedPatches(acceptedSettings);
        nextOp.onAccepted?.(acceptedSettings, previous);
        drainSettingsQueue();
      },
      (e: unknown) => {
        if (nextOp.gen !== sessionGeneration || activeSettingsWrite?.id !== nextOp.id) return;
        activeSettingsWrite = null;
        if (nextOp.isModelAction) modelActionPending = false;
        if (pendingSpeechSwitch?.opId === nextOp.id) {
          pendingSpeechSwitch = null;
          pendingSpeechModel = null;
        }
        const msg = errorText(e);
        if (nextOp.errorTarget === 'settings') settingsError = msg;
        else toggleError = msg;
        if (nextOp.rollbackOnFailure) {
          const restored: Partial<Settings> = {};
          for (const key of Object.keys(nextOp.patch) as (keyof Settings)[]) {
            const overwritten = settingsWriteQueue.some((q) => Object.prototype.hasOwnProperty.call(q.patch, key));
            if (!overwritten) Object.assign(restored, { [key]: acceptedSettings[key] });
          }
          settings = { ...settings, ...restored };
        }
        drainSettingsQueue();
      },
    );
  }

  /**
   * The queued Reset to defaults: a refusal goes to its dialog and leaves the window as it was. Only the Mac app
   * has it, and the Mac app never changes session generation, so its replies are never stale.
   */
  function drainReset(onReset: (refused: string | null) => void): void {
    settingsReset().then(
      (saved) => {
        activeSettingsWrite = null;
        // A switch still waiting for its confirmation is over: the reset chose Automatic.
        speechReconcileSeq += 1;
        pendingSpeechSwitch = null;
        pendingSpeechModel = null;
        pendingReplySpeechRevision = null;
        acceptedSettings = saved;
        settingsError = null;
        settings = applyQueuedPatches(acceptedSettings);
        invalidateSpeechCatalog(false);
        refreshSpeechModels(true);
        dictationState().then(accept, (e: unknown) => {
          settingsError = errorText(e);
        });
        onReset(null);
        drainSettingsQueue();
      },
      (e: unknown) => {
        activeSettingsWrite = null;
        onReset(errorText(e));
        drainSettingsQueue();
      },
    );
  }

  /** Reset to defaults, behind any settings write already waiting; resolves to the refusal, or null. */
  function resetSettings(): Promise<string | null> {
    return new Promise((resolve) => {
      settingsWriteSeq += 1;
      settingsWriteQueue.push({
        id: settingsWriteSeq,
        gen: sessionGeneration,
        patch: {},
        isModelAction: false,
        optimisticSpeechModel: null,
        errorTarget: 'settings',
        rollbackOnFailure: false,
        onReset: resolve,
      });
      drainSettingsQueue();
    });
  }

  function enqueueSettingsWrite(
    patch: Partial<Settings>,
    opts: {
      errorTarget?: 'settings' | 'toggle';
      rollbackOnFailure?: boolean;
      isModelAction?: boolean;
      optimisticSpeechModel?: SpeechModelId | null;
      onAccepted?: ((saved: Settings, previous: Settings) => void) | undefined;
    } = {},
  ): void {
    if (webBackend && !settingsLoaded) return;
    const isModelAction = opts.isModelAction ?? false;
    const optimisticSpeechModel = opts.optimisticSpeechModel ?? null;
    if (isModelAction) modelActionPending = true;
    else settings = { ...settings, ...patch };
    settingsWriteSeq += 1;
    const id = settingsWriteSeq;
    if (optimisticSpeechModel !== null) {
      speechReconcileSeq += 1;
      pendingSpeechModel = optimisticSpeechModel;
      pendingSpeechSwitch = {
        opId: id,
        gen: sessionGeneration,
        target: optimisticSpeechModel,
        baseRevision: snapshot?.revision ?? -1,
        replySettled: false,
        confirmed: false,
        confirmedRevision: null,
        superseded: false,
        reconcileSeq: null,
      };
    }
    settingsWriteQueue.push({
      id,
      gen: sessionGeneration,
      patch,
      isModelAction,
      optimisticSpeechModel,
      errorTarget: opts.errorTarget ?? 'settings',
      rollbackOnFailure: opts.rollbackOnFailure ?? false,
      onAccepted: opts.onAccepted,
    });
    drainSettingsQueue();
  }

  function toggleLibrary(): void {
    enqueueSettingsWrite({ libraryOpen: !settings.libraryOpen }, { errorTarget: 'toggle' });
  }

  function togglePhoneLibrary(): void {
    phoneLibraryOpen = !phoneLibraryOpen;
  }

  /** The drawer's width while it is dragged or keyed: shown at once, saved by saveLibraryWidth. */
  function resizeLibrary(width: number): void {
    settings = { ...settings, libraryWidth: width };
  }

  function saveLibraryWidth(): void {
    enqueueSettingsWrite({ libraryWidth: settings.libraryWidth }, { errorTarget: 'toggle' });
  }

  function setCleanup(on: boolean): void {
    enqueueSettingsWrite({ cleanup: on });
  }

  function setAutoPaste(on: boolean): void {
    enqueueSettingsWrite({ autoPaste: on }, { rollbackOnFailure: true });
  }

  const checkPasteAccess = $derived(!webBackend && settingsOpen && settings.autoPaste);

  function acceptPasteAccess(read: number, trusted: boolean | null): void {
    if (read === pasteAccessRead && checkPasteAccess) pasteAccess = trusted;
  }

  function refreshPasteAccess(): void {
    const read = ++pasteAccessRead;
    if (!checkPasteAccess) {
      pasteAccess = null;
      return;
    }
    void accessibilityStatus().then(
      (trusted) => {
        acceptPasteAccess(read, trusted);
      },
      () => {
        acceptPasteAccess(read, null);
      },
    );
  }

  $effect(() => {
    if (!checkPasteAccess) {
      pasteAccessRead += 1;
      pasteAccess = null;
      return;
    }
    untrack(refreshPasteAccess);
  });

  async function openPasteAccessibility(): Promise<void> {
    try {
      await accessibilityOpen();
    } catch (e: unknown) {
      settingsError = errorText(e);
    }
  }

  function setCopySound(on: boolean): void {
    enqueueSettingsWrite({ copySound: on });
  }

  function setCopyNotification(on: boolean): void {
    enqueueSettingsWrite({ copyNotification: on });
  }

  function setSilenceSplit(ms: number): void {
    enqueueSettingsWrite({ silenceSplitMs: ms });
  }

  function selectSpeechModel(id: SpeechModelId): void {
    enqueueSettingsWrite(
      { speechModel: id },
      { isModelAction: true, rollbackOnFailure: true, optimisticSpeechModel: id },
    );
  }

  function retrySpeechModelDownload(): void {
    modelActionPending = true;
    activeModelRetryId += 1;
    const retryId = activeModelRetryId;
    const gen = sessionGeneration;
    act('downloadModel', '').then(
      (next) => {
        if (gen !== sessionGeneration || retryId !== activeModelRetryId) return;
        modelActionPending = false;
        settingsError = null;
        accept(next);
      },
      (e: unknown) => {
        if (gen !== sessionGeneration || retryId !== activeModelRetryId) return;
        modelActionPending = false;
        settingsError = errorText(e);
      },
    );
  }

  function downloadSpeechModel(id: SpeechModelId): void {
    if (snapshot !== null && id === snapshot.effectiveModel) {
      retrySpeechModelDownload();
    } else {
      enqueueSettingsWrite({ speechModel: id }, { isModelAction: true, rollbackOnFailure: true });
    }
  }

  /** Lists the installed models in the background; only the latest listing is kept. */
  function listModels(): void {
    modelListing += 1;
    const n = modelListing;
    const gen = sessionGeneration;
    models = null;
    ollamaDown = false;
    ollamaReason = '';
    ollamaModels().then(
      (got) => {
        if (n === modelListing && gen === sessionGeneration) models = got;
      },
      (e: unknown) => {
        if (n !== modelListing || gen !== sessionGeneration) return;
        ollamaDown = true;
        models = [];
        ollamaReason = errorText(e);
      },
    );
  }

  /** Lists the input devices in the background; only the latest listing is kept, and a failure keeps the last list. */
  function listInputs(): void {
    inputListing += 1;
    const n = inputListing;
    const gen = sessionGeneration;
    inputDevices().then(
      (got) => {
        if (n !== inputListing || gen !== sessionGeneration) return;
        inputs = got;
        inputsError = null;
      },
      (e: unknown) => {
        if (n === inputListing && gen === sessionGeneration) inputsError = errorText(e);
      },
    );
  }

  /** The microphone menu's choice: an input device's name, or '' for the Mac default. */
  function chooseInput(value: string): void {
    if (value === settings.inputDevice) return;
    enqueueSettingsWrite({ inputDevice: value }, { errorTarget: 'toggle', rollbackOnFailure: true });
  }

  /** A captured global shortcut: saved at once, the engine's answer adopted, and put back when the save fails. */
  function setShortcut(value: string): void {
    enqueueSettingsWrite({ toggleShortcut: value }, { rollbackOnFailure: true });
  }

  /** A captured pause shortcut: saved at once, the engine's answer adopted, and put back when the save fails. */
  function setPauseShortcut(value: string): void {
    enqueueSettingsWrite({ pauseShortcut: value }, { rollbackOnFailure: true });
  }

  function setSummaryModel(name: string): void {
    enqueueSettingsWrite({ summaryModel: name });
  }

  function setCleanupModel(name: string): void {
    enqueueSettingsWrite({ cleanupModel: name });
  }

  function setSummaries(on: boolean): void {
    enqueueSettingsWrite({ summaries: on });
  }

  /** Browse…: the open panel picks another glossary file, which is saved at once. */
  function browseVocabulary(): void {
    const gen = sessionGeneration;
    pickVocabularyFile(settings.vocabulary).then(
      (path) => {
        if (gen !== sessionGeneration || path === null) return;
        enqueueSettingsWrite({ vocabulary: path });
      },
      (e: unknown) => {
        if (gen === sessionGeneration) settingsError = errorText(e);
      },
    );
  }

  /** Open in Text Editor: the engine creates the glossary when missing, then opens it. */
  function openVocabulary(): void {
    vocabularyOpen().catch((e: unknown) => {
      settingsError = errorText(e);
    });
  }

  /** Browse…: the open panel picks another learned list, which is saved at once. */
  function browseLearnedVocabulary(): void {
    const gen = sessionGeneration;
    pickVocabularyFile(settings.learnedVocabulary).then(
      (path) => {
        if (gen !== sessionGeneration || path === null) return;
        enqueueSettingsWrite({ learnedVocabulary: path });
      },
      (e: unknown) => {
        if (gen === sessionGeneration) settingsError = errorText(e);
      },
    );
  }

  /** Open in Text Editor: the engine creates the learned list when missing, then opens it. */
  function openLearnedVocabulary(): void {
    learnedVocabularyOpen().catch((e: unknown) => {
      settingsError = errorText(e);
    });
  }

  /** Browse…: the open panel picks another speech model folder, which is saved and re-read at once. */
  function browseModelFolder(): void {
    const gen = sessionGeneration;
    pickModelFolder(settings.modelFolder).then(
      (path) => {
        if (gen !== sessionGeneration || path === null) return;
        enqueueSettingsWrite(
          { modelFolder: path },
          {
            onAccepted: (saved, previous) => {
              if (saved.modelFolder !== previous.modelFolder) {
                invalidateSpeechCatalog(false);
                refreshSpeechModels(true);
              }
              dictationState().then(
                (next) => {
                  if (gen === sessionGeneration) accept(next);
                },
                (e: unknown) => {
                  if (gen === sessionGeneration) settingsError = errorText(e);
                },
              );
            },
          },
        );
      },
      (e: unknown) => {
        if (gen === sessionGeneration) settingsError = errorText(e);
      },
    );
  }

  /** Whether library entry `id` is the one shown (another may have been chosen meanwhile). */
  function showing(id: string): boolean {
    return entry !== null && entry.id === id;
  }

  /** Shows library entry `chosen` in place of the recorder. */
  async function select(chosen: LibraryEntry): Promise<void> {
    const gen = sessionGeneration;
    const req = ++entryRequest;
    entry = { id: chosen.id, title: chosen.title, transcript: null };
    entryError = null;
    entryCopied = false;
    try {
      const transcript = await libraryGet(chosen.id);
      if (gen === sessionGeneration && req === entryRequest && showing(chosen.id)) {
        entry = { id: chosen.id, title: chosen.title, transcript };
      }
    } catch (e) {
      if (gen === sessionGeneration && req === entryRequest && showing(chosen.id)) {
        entryError = errorText(e);
      }
    }
  }

  function pick(chosen: LibraryEntry): void {
    if (phone) {
      phoneLibraryOpen = false;
      void select(chosen);
      void tick().then(() => {
        entryHeading?.focus();
      });
      return;
    }
    void select(chosen);
  }

  async function copyEntry(id: string): Promise<boolean> {
    const gen = sessionGeneration;
    const req = entryRequest;
    entryCopied = false;
    try {
      await libraryCopy(id);
      if (gen !== sessionGeneration || req !== entryRequest || !showing(id)) return false;
      entryError = null;
      entryCopied = true;
      return true;
    } catch (e) {
      if (gen === sessionGeneration && req === entryRequest && showing(id)) {
        entryError = errorText(e);
      }
      return false;
    }
  }

  /** New: back to the recorder from an entry, and a new session when the phase allows one. */
  function newPressed(): void {
    if (phone) phoneLibraryOpen = false;
    entry = null;
    if (can('new')) void run('new');
  }

  /** A level from the microphone; one that arrives after Pause is dropped, so the waveform freezes. */
  function hear(level: number): void {
    if (snapshot?.phase === 'recording') levels = pushLevel(levels, level);
  }

  async function loadSession(): Promise<void> {
    const gen = sessionGeneration;
    loadError = null;
    try {
      const next = await dictationState();
      if (gen !== sessionGeneration) return;
      accept(next);
    } catch (e) {
      if (gen === sessionGeneration) loadError = errorText(e);
    }
  }

  function retryLoad(): void {
    if (webBackend) retryWebConnection();
    void loadSession();
  }

  function refreshAll(): void {
    const gen = sessionGeneration;
    void list(0);
    if (!webBackend) listInputs();
    // Unreadable settings leave the defaults, silently.
    settingsGet().then(
      (s) => {
        if (gen !== sessionGeneration) return;
        acceptedSettings =
          snapshot !== null && !modelActionPending && pendingReplySpeechRevision === null
            ? { ...s, speechModel: snapshot.requestedModel ?? '' }
            : s;
        settings = applyQueuedPatches(acceptedSettings);
        settingsLoaded = true;
      },
      () => undefined,
    );
    void loadSession();
    // Settings › About falls back to "Scriber" when the version cannot be read.
    appVersion().then(
      (v) => {
        if (gen === sessionGeneration) version = v;
      },
      () => undefined,
    );
    if (settingsOpen) {
      listModels();
      refreshSpeechModels(true);
    }
  }

  function resetForOriginSwitch(nextOrigin: string): void {
    activeOrigin = nextOrigin;
    sessionGeneration += 1;
    clearPendingSettingsWrites();
    invalidateSpeechCatalog(true);
    listing += 1;
    modelListing += 1;
    inputListing += 1;
    entryRequest += 1;
    acceptedSettings = { ...DEFAULT_SETTINGS };
    settings = { ...DEFAULT_SETTINGS };
    snapshot = null;
    draft = '';
    recordingSince = null;
    levels = [];
    loadError = null;
    actionError = null;
    busy = false;
    entries = [];
    libraryError = null;
    listedRevision = -1;
    entry = null;
    entryError = null;
    entryCopied = false;
    settingsError = null;
    toggleError = null;
    version = '';
    models = null;
    ollamaDown = false;
    ollamaReason = '';
    inputs = null;
    inputsError = null;
    settingsLoaded = false;
    resetSnapshotBaseline = true;
  }

  function rebind(): void {
    sessionGeneration += 1;
    clearPendingSettingsWrites();
    invalidateSpeechCatalog(false);
    loadError = null;
    resetSnapshotBaseline = true;
    listedRevision = -1;
    refreshAll();
  }

  function closeSettingsForConnect(): void {
    if (settingsOpen) {
      settingsPanel?.closeDialog();
      settingsOpen = false;
    }
  }

  function openConnectFromSettings(): void {
    closeSettingsForConnect();
    connectOrigin = 'manual_settings';
    connectSubmitted = false;
    connectFeedback = null;
    connectOpen = true;
    observeWebConnectDecision({
      trigger: 'settings',
      outcome: 'ok',
      reason: 'open',
      generation: webUi.connection.generation,
    });
  }

  function openConnectFromRecovery(): void {
    closeSettingsForConnect();
    connectOrigin = 'manual_recovery';
    connectSubmitted = false;
    connectFeedback = webNeedsRecovery ? webRecoveryMessage : null;
    connectOpen = true;
    observeWebConnectDecision({
      trigger: 'recovery',
      outcome: 'ok',
      reason: 'open',
      generation: webUi.connection.generation,
    });
  }

  function openConnectAuto(
    message: string,
    trigger: 'initial_failure' | 'explicit_failure' | 'post_auth_4401',
    generation: number,
    priorAuth: boolean,
    failureCode: WebAttemptFailureCode,
  ): void {
    if (!connectOpen) {
      closeSettingsForConnect();
      connectOrigin = 'auto';
      connectSubmitted = false;
      connectOpen = true;
    }
    connectFeedback = message;
    observeWebConnectDecision({
      trigger,
      outcome: 'ok',
      reason: 'open',
      generation,
      priorAuth,
      failureCode,
    });
  }

  function submitConnect(config: WebConnectionConfig): void {
    connectFeedback = null;
    try {
      configureWebConnection(config);
      connectSubmitted = true;
    } catch {
      connectFeedback = 'Enter a valid server URL.';
    }
  }

  function retryConnect(): void {
    connectFeedback = null;
    connectSubmitted = true;
    retryWebConnection();
  }

  function focusRecorderAfterConnect(): void {
    void tick().then(() => {
      const target = phone
        ? (document.querySelector<HTMLButtonElement>('.dock-main button.primary:not(:disabled)') ??
          document.querySelector<HTMLButtonElement>('.dock-main button:not(:disabled)') ??
          dockSettingsButton)
        : (document.querySelector<HTMLButtonElement>('main .controls button:not(:disabled)') ??
          document.querySelector<HTMLButtonElement>('.band button.primary:not(:disabled)') ??
          settingsButton);
      target?.focus();
      focusFromPointer = true;
      pointerDown = false;
    });
  }

  function focusRecoveryTrigger(): void {
    void tick().then(() => {
      const target = phone ? (dockConnectButton ?? dockSettingsButton) : (recoveryConnectButton ?? settingsButton);
      target?.focus();
      focusFromPointer = false;
      pointerDown = false;
    });
  }

  function dismissConnectForSuccess(): void {
    const origin = connectOrigin;
    connectOpen = false;
    connectOrigin = null;
    connectSubmitted = false;
    connectFeedback = null;
    if (origin === 'manual_settings') {
      settingsInitialFocus = 'connect';
      settingsOpen = true;
    } else {
      pendingRecorderFocus = snapshot === null;
      focusRecorderAfterConnect();
    }
  }

  function cancelConnect(): void {
    const origin = connectOrigin;
    connectOpen = false;
    connectOrigin = null;
    connectSubmitted = false;
    connectFeedback = null;
    observeWebConnectDecision({
      trigger: 'cancel',
      outcome: 'cancelled',
      reason: 'dismiss',
      generation: webUi.connection.generation,
    });
    if (origin === 'manual_settings') {
      settingsInitialFocus = 'connect';
      settingsOpen = true;
      listModels();
      refreshSpeechModels(true);
    } else {
      focusRecoveryTrigger();
    }
  }

  function handleWebUiState(state: WebUiState): void {
    webUi = state;
    const attempt = state.connection;

    if (activeOrigin !== null && attempt.effectiveOrigin !== activeOrigin) {
      resetForOriginSwitch(attempt.effectiveOrigin);
    } else if (activeOrigin === null) {
      activeOrigin = attempt.effectiveOrigin;
    }

    const key = `${attempt.status}:${attempt.generation}`;
    if (key === lastHandledAttemptKey) return;
    lastHandledAttemptKey = key;

    if (attempt.status === 'failed') {
      if (attempt.failureCode === 'auth_4401') {
        const trigger = attempt.priorAuth ? 'post_auth_4401' : 'initial_failure';
        openConnectAuto('Authentication refused.', trigger, attempt.generation, attempt.priorAuth, attempt.failureCode);
      } else if (attempt.failureCode !== 'disconnect') {
        if (!attempt.priorAuth) {
          openConnectAuto(
            'Could not connect to the Scriber server.',
            'initial_failure',
            attempt.generation,
            false,
            attempt.failureCode,
          );
        } else if (attempt.reason === 'configure' || attempt.reason === 'explicit_retry') {
          openConnectAuto(
            'Could not connect to the Scriber server.',
            'explicit_failure',
            attempt.generation,
            attempt.priorAuth,
            attempt.failureCode,
          );
        } else {
          observeWebConnectDecision({
            trigger: 'transient_reconnect',
            outcome: 'skip',
            reason: 'suppress',
            generation: attempt.generation,
            priorAuth: attempt.priorAuth,
            failureCode: attempt.failureCode,
          });
        }
      }
    } else if (attempt.status === 'authenticated' && connectOpen) {
      if (connectOrigin === 'auto' || connectSubmitted) {
        observeWebConnectDecision({
          trigger: 'active_auth',
          outcome: 'ok',
          reason: 'dismiss',
          generation: attempt.generation,
          priorAuth: attempt.priorAuth,
        });
        dismissConnectForSuccess();
      } else {
        observeWebConnectDecision({
          trigger: 'background_auth',
          outcome: 'skip',
          reason: 'keep_open',
          generation: attempt.generation,
          priorAuth: attempt.priorAuth,
        });
      }
    }
  }

  async function run(action: Action): Promise<boolean> {
    busy = true;
    const gen = sessionGeneration;
    try {
      const next = await act(action, action === 'copy' ? draft : '');
      if (gen === sessionGeneration) {
        accept(next);
        actionError = null;
      }
      return true;
    } catch (e) {
      if (gen === sessionGeneration) {
        if (e instanceof WebCopyError && e.stage === 'clipboard') {
          actionError = null;
          return false;
        }
        actionError = errorText(e);
        if (e instanceof WebCopyError && e.stage === 'learning') {
          return true;
        }
      }
      return false;
    } finally {
      busy = false;
    }
  }

  // The root component lives as long as the window, so the subscriptions are
  // never undone.
  onMount(() => {
    const phoneQuery = window.matchMedia('(max-width: 600px)');
    phone = phoneQuery.matches;
    const onPhoneChange = (e: MediaQueryListEvent): void => {
      phone = e.matches;
      if (!e.matches) phoneLibraryOpen = false;
    };
    phoneQuery.addEventListener('change', onPhoneChange);
    void onDictationChanged(accept);
    void onLevel(hear);
    void onFullscreenChanged((on) => {
      fullscreen = on;
    });
    if (webBackend) {
      onWebUiStateChanged(handleWebUiState);
      onWebRebind(() => {
        rebind();
      });
    }
    // An unreadable state leaves the windowed inset, silently.
    windowFullscreen().then(
      (on) => {
        fullscreen = on;
      },
      () => undefined,
    );
    refreshAll();
    return () => {
      phoneQuery.removeEventListener('change', onPhoneChange);
    };
  });

  $effect(() => {
    if (recordingSince === null) return;
    const timer = setInterval(() => {
      now = Date.now();
    }, 250);
    return () => {
      clearInterval(timer);
    };
  });

  // A focused button left disabled once an action settles (New, once
  // ready) would keep the focus and swallow every key after it,
  // shortcuts included; hand the focus back to the window instead.
  $effect(() => {
    if (!busy && snapshot !== null) {
      const focused = document.activeElement;
      if (focused instanceof HTMLButtonElement && focused.disabled) focused.blur();
    }
  });

  function can(action: Action): boolean {
    if (snapshot === null || busy) return false;
    if (action === 'downloadModel') return snapshot.modelError !== null && snapshot.download === null;
    const modelReady = snapshot.modelError === null && snapshot.download === null;
    if ((action === 'record' || action === 'resume') && !modelReady) return false;
    return allowed(snapshot.phase, action);
  }

  /** Where Space and Return keep their own meaning: text fields, and a button reached with the keyboard (Tab). */
  function ownsKeys(target: EventTarget | null): boolean {
    if (!(target instanceof HTMLElement)) return false;
    if (target.isContentEditable || target.matches(TEXT_FIELDS)) return true;
    return target instanceof HTMLButtonElement && !focusFromPointer;
  }

  function openSettings(fromPointer: boolean): void {
    settingsInitialFocus = 'default';
    settingsError = null;
    settingsOpen = true;
    listModels();
    refreshSpeechModels(true);
    settingsFromPointer = fromPointer;
  }

  function settingsClosed(): void {
    settingsOpen = false;
    (phone ? dockSettingsButton : settingsButton)?.focus();
    focusFromPointer = settingsFromPointer;
    pointerDown = false;
  }

  // In-window shortcuts: ⌘, opens Settings (in every phase, unless Settings is open or the focus is in a menu); ⌘N is New, Space is Record, Pause and Resume, Return
  // is Done. A key whose action the phase does not allow does nothing here.
  // Handling one cancels its default, so a button that merely has focus from
  // a click is not clicked as well; a button reached with Tab keeps Space and
  // Return for itself. A held key's repeats are swallowed.
  function onKeydown(e: KeyboardEvent): void {
    if (e.key === 'Tab') pointerDown = false;
    if (settingsOpen || connectOpen) return;
    if (e.target instanceof Element && e.target.closest('[role="menu"]') !== null) return;
    if (opensSettings(e)) {
      e.preventDefault();
      if (!e.repeat) openSettings(true);
      return;
    }
    if (entry !== null) {
      // An entry is shown: only ⌘N (back to the recorder) acts.
      if (shortcut(e, 'idle', true) === 'new') {
        e.preventDefault();
        if (!e.repeat) newPressed();
      }
      return;
    }
    if (snapshot === null) return;
    const action = shortcut(e, snapshot.phase, ownsKeys(e.target));
    if (action === null) return;
    e.preventDefault();
    swallowSpaceUp = e.key === ' ';
    if (!e.repeat && can(action)) void run(action);
  }

  function onKeyup(e: KeyboardEvent): void {
    if (e.key !== ' ' || !swallowSpaceUp) return;
    swallowSpaceUp = false;
    e.preventDefault();
  }

  type DockItem = {
    key: string;
    label: string;
    icon?: IconName;
    rank: 'primary' | 'secondary';
    disabled: boolean;
    isConnect?: boolean;
    act: (e: MouseEvent) => void;
  };

  const DOCK_ICONS: Partial<Record<Action, IconName>> = {
    record: 'microphone',
    pause: 'pause',
    resume: 'play',
    done: 'check',
  };

  /** The phone dock's main row: recovery, library entry action, or the phase's primary/secondary actions. */
  const dockMain = $derived.by((): DockItem[] => {
    if (webBackend && (webNeedsRecovery || (snapshot === null && loadError !== null))) {
      return [
        {
          key: 'connect',
          label: 'Connect',
          rank: 'primary',
          disabled: false,
          isConnect: true,
          act: () => {
            openConnectFromRecovery();
          },
        },
        {
          key: 'retryLoad',
          label: 'Try again',
          rank: 'secondary',
          disabled: false,
          act: () => {
            retryLoad();
          },
        },
      ];
    }
    const newAction: DockItem = {
      key: 'new',
      label: 'New',
      icon: 'plus',
      rank: 'primary',
      disabled: entry === null && !can('new'),
      act: () => {
        newPressed();
      },
    };
    if (entry !== null) {
      return [{ ...newAction, disabled: false }];
    }
    if (snapshot === null) {
      if (loadError !== null) {
        return [
          {
            key: 'retryLoad',
            label: 'Try again',
            rank: 'primary',
            disabled: false,
            act: () => {
              retryLoad();
            },
          },
        ];
      }
      return [];
    }
    switch (snapshot.phase) {
      case 'idle':
      case 'transcribing':
      case 'finished':
        return [newAction];
      default:
        return controlsFor(snapshot.phase)
          .filter((c) => c.rank !== 'quiet')
          .map((c): DockItem => ({
            key: c.action,
            label: c.label,
            ...(DOCK_ICONS[c.action] !== undefined ? { icon: DOCK_ICONS[c.action] } : {}),
            rank: c.rank === 'primary' ? 'primary' : 'secondary',
            disabled: !can(c.action),
            act: (e) => {
              if (e.detail <= 1) void run(c.action);
            },
          }));
    }
  });

  const dockDiscard = $derived(
    !(webBackend && webNeedsRecovery) &&
      entry === null &&
      snapshot !== null &&
      controlsFor(snapshot.phase).some((c) => c.action === 'discard'),
  );
</script>

<svelte:window
  onkeydown={onKeydown}
  onkeyup={onKeyup}
  onfocus={refreshPasteAccess}
  onpointerdown={() => {
    pointerDown = true;
  }}
  onfocusin={() => {
    focusFromPointer = pointerDown;
    pointerDown = false;
  }}
/>

<div class="window">
  <!-- The recorder (or an entry) comes first in the document, so Tab reaches
       its controls before the band's; the grid shows the band on top. -->
  <main>
    <div class="main-body" inert={phone && phoneLibraryOpen}>
    {#if entry !== null}
      <h2 class="entry-heading" tabindex="-1" bind:this={entryHeading}>{entry.title}</h2>
      {#if entry.transcript !== null}
        <div class="transcript">
          <label for="entry-transcript">Transcript</label>
          <div class="transcript-box">
            <textarea id="entry-transcript" readonly value={entry.transcript}></textarea>
            {#key entry.id}<CopyButton copy={() => copyEntry(entry?.id ?? '')} />{/key}
          </div>
        </div>
      {/if}
      <div class="status-row">
        <p class="entry-status" class:visually-hidden={entryAlert !== null} aria-live="polite">{entryCopied ? 'Copied to the clipboard.' : ''}</p>
        {#if entryAlert !== null}
          <p class="error" role="alert" title={entryAlert}>{entryAlert}</p>
        {/if}
      </div>
    {:else if webBackend && snapshot === null && (loadError !== null || webNeedsRecovery)}
      <div class="status-row">
        <p class="error" role="alert" title={webRecoveryMessage}>{webRecoveryMessage}</p>
      </div>
      <div class="controls">
        <button
          type="button"
          class="primary"
          bind:this={recoveryConnectButton}
          onclick={openConnectFromRecovery}
        >
          Connect
        </button>
        <button type="button" onclick={retryLoad}>Try again</button>
      </div>
    {:else if loadError !== null}
      <div class="status-row">
        <p class="error" role="alert" title={`Could not read the session: ${loadError}`}>Could not read the session: {loadError}</p>
      </div>
      <div class="controls">
        <button type="button" onclick={retryLoad}>Try again</button>
      </div>
    {:else if snapshot !== null}
      <div class="status-row" class:wrap={snapshot.phase === 'finished' && snapshot.text === '' && alert === null}>
        <p class="status" aria-live="polite" title={line} class:visually-hidden={alert !== null}>{line}</p>
        {#if alert !== null}
          <p class="error" role="alert" title={alert}>{alert}</p>
        {/if}
        {#if snapshot.modelError !== null}
          <button type="button" class="row-action" onclick={() => run('downloadModel')} disabled={!can('downloadModel')}>Retry download</button>
        {/if}
        {#if snapshot.phase === 'finished' && snapshot.learned.length > 0}
          <button type="button" class="row-action" disabled={busy} onclick={() => run('undoLearn')}>Undo</button>
        {/if}
      </div>

      {#if snapshot.phase === 'ready' || snapshot.phase === 'recording' || snapshot.phase === 'paused'}
        {#if webBackend}
          {@const micName = snapshot.microphone ?? 'Browser microphone'}
          <div class="mic-row">
            <span class="mic-indicator" title={micName}>
              <Icon name="microphone" />
              <span class="mic-name">{micName}</span>
            </span>
          </div>
        {:else}
          <MicrophoneMenu
            name={activeMicrophone(snapshot, inputs, settings.inputDevice)}
            {inputs}
            saved={settings.inputDevice}
            error={inputsError}
            onopen={listInputs}
            onchoose={chooseInput}
          />
        {/if}
      {/if}

      <div class="controls">
        {#each controlsFor(snapshot.phase) as control (control.action)}
          {@const keys = SHORTCUTS[control.action]}
          <button
            type="button"
            class={control.rank}
            disabled={!can(control.action)}
            aria-keyshortcuts={keys?.aria}
            onclick={(e) => {
              if (e.detail <= 1) void run(control.action);
            }}
          >
            {control.label}
            {#if keys !== undefined}<kbd aria-hidden="true">{keys.hint}</kbd>{/if}
          </button>
        {/each}
      </div>

      {#if metering}
        <div class="meter" class:frozen={snapshot.phase === 'paused'}>
          <div class="wave" aria-hidden="true" data-count={levels.length} data-slots={barCount(waveWidth)} bind:clientWidth={waveWidth}>
            {#each bars(levels, barCount(waveWidth)) as level, i (i)}
              <span class="bar" style:--level={level}></span>
            {/each}
          </div>
          <div class="level" aria-hidden="true">
            <span class="level-fill" style:--level={latest}></span>
          </div>
          <span class="visually-hidden">
            {snapshot.phase === 'paused'
              ? 'The microphone is off while paused.'
              : latest > 0
                ? 'The microphone is picking up sound.'
                : 'Listening for sound from the microphone.'}
          </span>
        </div>
        {#if snapshot.partial !== ''}
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <div class="partial" role="region" aria-label="Heard so far" tabindex="0">{snapshot.partial}</div>
        {/if}
      {/if}

      {#if snapshot.phase === 'finished'}
        <div class="transcript">
          <label for="transcript">Transcript</label>
          <div class="transcript-box">
            <textarea id="transcript" bind:value={draft} spellcheck="true"></textarea>
            <CopyButton disabled={!can('copy') || draft === ''} copy={() => run('copy')} />
          </div>
        </div>
      {/if}

      <!-- The download block stays the last child of the dictation branch, so its appearing moves nothing; any new in-pane region goes ABOVE it. In-state messages go in .status-row; expectNoShift in tests/e2e/helpers.ts guards both. -->
      {#if snapshot.download !== null}
        <div class="download">
          <p class="download-text" id="download-text">{downloadText(snapshot.download)}</p>
          <progress max="100" value={percent(snapshot.download)} aria-labelledby="download-text"></progress>
        </div>
      {/if}
    {:else}
      <div class="status-row"></div>
    {/if}
    </div>
  </main>

  <LibraryDrawer
    {entries}
    open={libraryOpen}
    selected={entry?.id ?? null}
    error={libraryError}
    width={settings.libraryWidth}
    {phone}
    onselect={pick}
    onresize={resizeLibrary}
    onresizeend={saveLibraryWidth}
  />

  <header class="band" class:fullscreen={fullscreen && !ipadStandalone} data-tauri-drag-region>
    <button
      type="button"
      class="icon"
      aria-label="Library"
      aria-expanded={settings.libraryOpen}
      aria-controls="library"
      onclick={toggleLibrary}
    >
      <Icon name="table-columns" />
    </button>
    <h1 class="visually-hidden">Dictation</h1>
    <div class="band-spacer" data-tauri-drag-region></div>
    {#if toggleError !== null}
      <p class="error" role="alert" title={toggleError}>{toggleError}</p>
    {/if}
    {#if snapshot !== null && snapshot.phase !== 'idle' && entry === null}
      <span class="time" class:live={snapshot.phase === 'recording'} title="Recorded time" data-tauri-drag-region>
        <span class="visually-hidden">Recorded&nbsp;</span>{formatElapsed(elapsed)}
      </span>
    {/if}
    {#if webBackend && snapshot !== null && webNeedsRecovery}
      <button
        type="button"
        class="primary"
        bind:this={recoveryConnectButton}
        onclick={openConnectFromRecovery}
      >
        Connect
      </button>
    {/if}
    <button
      type="button"
      class:primary={snapshot?.phase === 'idle' && entry === null && !webNeedsRecovery}
      onclick={newPressed}
      disabled={entry === null && !can('new')} aria-keyshortcuts={SHORTCUTS.new?.aria}>
      New<kbd aria-hidden="true">{SHORTCUTS.new?.hint}</kbd>
    </button>
    <button
      type="button"
      class="icon"
      aria-label="Settings"
      aria-haspopup="dialog"
      bind:this={settingsButton}
      aria-keyshortcuts={SETTINGS_SHORTCUT.aria}
      title={`Settings (${SETTINGS_SHORTCUT.hint})`}
      onclick={(e) => { openSettings(e.detail > 0); }}
    >
      <Icon name="gear" />
    </button>
  </header>

  {#if phone}
    <div class="dock">
      <div class="dock-main">
        {#each dockMain as item (item.key)}
          {#if item.isConnect}
            <button
              type="button"
              class={item.rank}
              disabled={item.disabled}
              bind:this={dockConnectButton}
              onclick={item.act}
            >
              {#if item.icon}<Icon name={item.icon} size={18} />{/if}{item.label}
            </button>
          {:else}
            <button type="button" class={item.rank} disabled={item.disabled} onclick={item.act}>
              {#if item.icon}<Icon name={item.icon} size={18} />{/if}{item.label}
            </button>
          {/if}
        {/each}
      </div>
      <div class="dock-top">
        <button
          type="button"
          class="icon quiet"
          aria-label="Library"
          aria-expanded={phoneLibraryOpen}
          aria-controls="library"
          onclick={togglePhoneLibrary}
        >
          <Icon name="table-columns" size={20} />
        </button>
        <button
          type="button"
          class="quiet dock-discard"
          class:unused={!dockDiscard}
          disabled={!dockDiscard || !can('discard')}
          onclick={(e) => {
            if (e.detail <= 1) void run('discard');
          }}
        >
          Discard
        </button>
        <button
          type="button"
          class="icon quiet"
          aria-label="Settings"
          aria-haspopup="dialog"
          bind:this={dockSettingsButton}
          onclick={(e) => {
            openSettings(e.detail > 0);
          }}
        >
          <Icon name="gear" size={20} />
        </button>
      </div>
    </div>
  {/if}

  <SettingsPanel
    bind:this={settingsPanel}
    {settings}
    open={settingsOpen}
    error={settingsError}
    {models}
    {ollamaDown}
    {ollamaReason}
    {version}
    speechModels={speechCatalogModels}
    {speechInstalled}
    {speechCatalogReady}
    {speechCatalogLoading}
    {speechCatalogError}
    effectiveModel={pendingSpeechModel ?? snapshot?.effectiveModel ?? null}
    download={snapshot?.download ?? null}
    modelError={snapshot?.modelError ?? null}
    {speechBusy}
    web={webBackend}
    settingsReady={settingsLoaded}
    effectiveOrigin={webUi.connection.effectiveOrigin}
    initialFocus={settingsInitialFocus}
    onconnect={openConnectFromSettings}
    onselectspeechmodel={selectSpeechModel}
    ondownloadspeechmodel={downloadSpeechModel}
    onretryspeechmodels={() => {
      refreshSpeechModels(true);
    }}
    onretrydownload={retrySpeechModelDownload}
    onsummaries={setSummaries}
    onsummarymodel={setSummaryModel}
    oncleanupmodel={setCleanupModel}
    oncleanup={setCleanup}
    onbrowse={browseVocabulary}
    onopenvocabulary={openVocabulary}
    onbrowselearned={browseLearnedVocabulary}
    onopenlearned={openLearnedVocabulary}
    onbrowsemodel={browseModelFolder}
    onsilencesplit={setSilenceSplit}
    onshortcut={setShortcut}
    onpauseshortcut={setPauseShortcut}
    onshortcutcapture={webBackend ? undefined : setShortcutCapture}
    oncopysound={setCopySound}
    oncopynotification={setCopyNotification}
    committedToggleShortcut={acceptedSettings.toggleShortcut}
    pasteAccessNeeded={pasteAccess === false}
    onautopaste={setAutoPaste}
    onaccessibilityopen={openPasteAccessibility}
    onreset={resetSettings}
    onautocheck={(on: boolean) => {
      enqueueSettingsWrite({ autoCheckUpdates: on }, { rollbackOnFailure: true });
    }}
    onclose={settingsClosed}
  />

  {#if webBackend}
    <ConnectPanel
      open={connectOpen}
      effectiveOrigin={webUi.connection.effectiveOrigin}
      feedback={connectFeedback}
      connecting={connectConnecting}
      canRetry={connectCanRetry}
      onsubmit={submitConnect}
      onretry={retryConnect}
      oncancel={cancelConnect}
    />
  {/if}
</div>

<style>
  .mic-indicator {
    display: inline-flex;
    align-items: center;
    max-width: 100%;
    min-width: 0;
    gap: 6px;
    padding: 4px 0;
    color: var(--muted);
  }
</style>
