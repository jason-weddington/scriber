<script lang="ts">
  // The dictation screen: New, Record, Pause, Resume, Done; the transcript
  // appears in an editable box and is already on the clipboard. Every rule
  // lives in the core; this file shows its snapshot and sends the user's
  // actions. Patterns: docs/tauri-design-notes.md. The library drawer on the
  // left lists past dictations; selecting one shows it in place of the
  // recorder until New. A shown entry can be renamed (its pencil, or a
  // double-click on its name), exported as Markdown, revealed in the Finder
  // and moved to the Trash (its trash button, or ⌘⌫), and its audio played
  // (AudioPlayer, desktop only). Its transcript can be edited (Edit, then Save
  // or ⌘S / ⌘↩, Cancel or Escape; leaving an unsaved edit asks first,
  // ConfirmDiscard), cleaned up or transcribed again in the background (the
  // core's entryStatus says how it goes), and, when Whisper's text is kept,
  // shown as the changes from it (ChangesView); so can the finished session's.
  // Record meeting (beside Record, Mac only) records the microphone and the
  // Mac's system audio, asking once first (ConfirmMeeting); while it records,
  // two meters say who is heard (You, Others). A meeting entry shows its
  // notes (NotesView) above its transcript, with Copy notes and Write notes
  // again, and is never cleaned up or transcribed again.
  import { onMount, tick, untrack } from 'svelte';

  import {
    accessibilityOpen,
    act,
    audioCaptureOpen,
    appVersion,
    configureWebConnection,
    dictationState,
    errorText,
    INITIAL_WEB_UI_STATE,
    inputDevices,
    isWebBackend,
    libraryAudio,
    libraryCopy,
    libraryDelete,
    libraryDeleteMany,
    libraryExport,
    libraryFinishDelete,
    libraryGet,
    libraryList,
    libraryRename,
    libraryReveal,
    libraryShow,
    libraryUndoDelete,
    learnedVocabularyOpen,
    libraryCleanAgain,
    libraryEdit,
    libraryTranscribeAgain,
    meetingRecord,
    notesCopy,
    notesWrite,
    observeWebConnectDecision,
    onDictationChanged,
    ollamaModels,
    onFullscreenChanged,
    onLevel,
    onOthersLevel,
    onWebRebind,
    onWebUiStateChanged,
    pickModelFolder,
    pickVocabularyFile,
    projectWebSnapshot,
    retryWebConnection,
    settingsGet,
    settingsSet,
    showChanges,
    termAdd,
    termPromote,
    termRemove,
    vocabularyHide,
    vocabularyOpen,
    vocabularyShow,
    WebCopyError,
    windowFullscreen,
    type WebAttemptFailureCode,
    type WebConnectionConfig,
    type WebUiState,
  } from './lib/bridge';
  import {
    activeMicrophone,
    allowed,
    AUDIO_FAILED,
    bars,
    barCount,
    CANCEL_SHORTCUT,
    editKey,
    SAVE_SHORTCUT,
    SESSION_CHANGES,
    controlsFor,
    COPIED_MS,
    COPIED_NOTICE,
    DELETE_SHORTCUT,
    DELETE_TITLE,
    deletesEntry,
    exportedNotice,
    NEW_TITLE,
    partlyTrashed,
    TRASHED_NOTICE,
    UNDO_MS,
    DEFAULT_PAUSE_SHORTCUT,
    DEFAULT_TOGGLE_SHORTCUT,
    downloadText,
    formatElapsed,
    percent,
    pushLevel,
    rowSummary,
    shortcut,
    opensSettings,
    SETTINGS_SHORTCUT,
    LIBRARY_WIDTH_DEFAULT,
    MEETING_HINT,
    notesReason,
    SHORTCUTS,
    statusAlert,
    statusLine,
  } from './lib/format';
  import AudioPlayer from './lib/AudioPlayer.svelte';
  import ChangesView from './lib/ChangesView.svelte';
  import ConfirmDelete from './lib/ConfirmDelete.svelte';
  import ConfirmDiscard from './lib/ConfirmDiscard.svelte';
  import ConfirmMeeting from './lib/ConfirmMeeting.svelte';
  import ConnectPanel from './lib/ConnectPanel.svelte';
  import CopyButton from './lib/CopyButton.svelte';
  import LibraryDrawer from './lib/LibraryDrawer.svelte';
  import MicrophoneMenu from './lib/MicrophoneMenu.svelte';
  import NotesView from './lib/NotesView.svelte';
  import SettingsPanel from './lib/SettingsPanel.svelte';
  import { isIPad, isStandalone } from './lib/standalone';
  import TrashIcon from './lib/TrashIcon.svelte';
  import VocabularyEditor from './lib/VocabularyEditor.svelte';
  import type { Action, CleanupBackend, DeleteTarget, EntryKind, EntryStatus, InputDevices, LibraryEntry, Settings, Snapshot, TermList } from './lib/types';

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
  // In a meeting, the system audio's levels (the others), kept and cleared the same way.
  let othersLevels = $state<number[]>([]);
  // Whether the meeting consent notice is open (the first Record meeting asks it).
  let consentOpen = $state(false);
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

  // The settings, as last read or chosen; the defaults until they load.
  let settings = $state<Settings>({ summaries: true, libraryOpen: true, vocabulary: '', cleanup: false, summaryModel: '', cleanupModel: '', libraryWidth: LIBRARY_WIDTH_DEFAULT, inputDevice: '', silenceSplitMs: 0, keepSegments: false, learnedVocabulary: '', modelFolder: '', toggleShortcut: DEFAULT_TOGGLE_SHORTCUT, pauseShortcut: DEFAULT_PAUSE_SHORTCUT, copySound: true, trashAfterDays: 0, pasteIntoApp: false, pastePermission: false, cleanupBackend: 'ollama', meetingConsent: false });
  let settingsOpen = $state(false);
  let settingsPanel = $state<{ closeDialog: () => void }>();
  let settingsInitialFocus = $state<'default' | 'connect'>('default');
  let settingsButton = $state<HTMLButtonElement>();
  let settingsFromPointer = false;
  let settingsError = $state<string | null>(null);
  // The vocabulary editor: which list it shows (null while closed), whether an
  // edit is in flight, and the core's last refusal or disk error.
  let termList = $state<TermList | null>(null);
  let termBusy = $state(false);
  let termError = $state<string | null>(null);
  let settingsLoaded = $state(!isWebBackend());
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
  // The drawer's search: what is typed, the entries that match it (null
  // while it is blank, so the drawer shows them all) and which search is the
  // latest, so a slow earlier answer cannot overwrite it.
  let query = $state('');
  let matches = $state<LibraryEntry[] | null>(null);
  let searching = 0;
  // The library entry shown in place of the recorder, if any; `summary` is
  // its name, `audio` its audio file, `raw` whether it keeps Whisper's text,
  // `kind` whether it is a meeting and `notes` a meeting's notes, kept up to
  // date by each listing.
  type Shown = { id: string; title: string; summary: string; audio: string | null; raw: boolean; kind: EntryKind; notes: string | null; transcript: string | null };
  let entry = $state<Shown | null>(null);
  // Editing the shown entry's transcript: whether its box is editable, what
  // it holds, and whether the save is in flight.
  let editing = $state(false);
  let editDraft = $state('');
  let editBusy = $state(false);
  let editBox = $state<HTMLTextAreaElement>();
  // What leaving an unsaved edit would go on to do, while the window asks first.
  let leaving = $state<(() => void) | null>(null);
  // Whether the shown entry's, and the finished session's, changes from
  // Whisper's text are shown in place of the transcript.
  let entryChangesOn = $state(false);
  let sessionChangesOn = $state(false);
  // The last entryStatus the window has shown, so each is shown once.
  let statusSeen = '';
  // Where the webview reads the shown entry's audio: null until the bridge
  // answers, and when the entry keeps none. Asked again whenever the shown
  // entry or its audio file changes (audio.wav becomes audio.m4a once encoded).
  let audioSrc = $state<string | null>(null);
  let audioRequest = 0;
  const shownId = $derived(entry?.id ?? null);
  const shownAudio = $derived(entry?.audio ?? null);
  const dirty = $derived(editing && editDraft !== entry?.transcript);
  // A redo runs (the core refuses another until it ends).
  const redoWorking = $derived(snapshot?.entryStatus?.state === 'working');
  const entryChanges = $derived(entryChangesOn && snapshot?.changes?.id === shownId ? snapshot.changes.parts : null);
  const sessionChanges = $derived(sessionChangesOn && snapshot?.changes?.id === SESSION_CHANGES ? snapshot.changes.parts : null);
  // The finished session's transcript is not what Whisper heard, so there are changes to show.
  const sessionChanged = $derived(snapshot?.phase === 'finished' && snapshot.rawText !== null && snapshot.rawText !== snapshot.text);
  let entryError = $state<string | null>(null);
  // The shown entry's one-line status ("Copied to the clipboard.", "Exported
  // to …"), which lets go after COPIED_MS.
  let entryStatus = $state('');
  let entryStatusTimer: ReturnType<typeof setTimeout> | undefined;
  // Renaming the shown entry: whether its name is a text field, what it
  // holds, and whether the rename is in flight.
  let renaming = $state(false);
  let renameDraft = $state('');
  let renameBusy = $state(false);
  let renameId = '';
  let renameInput = $state<HTMLInputElement>();
  // Whether an export is in flight (its save panel included).
  let exporting = $state(false);
  // The recording the confirmation asks about, and whether its move to the
  // Trash is in flight.
  let deleteTarget = $state<DeleteTarget | null>(null);
  let deleting = $state(false);
  // The drawer's selection mode, and the ids checked in it.
  let selecting = $state(false);
  let checked = $state<string[]>([]);
  // After a delete: the status rows' message ("Moved to the Trash.") beside
  // Undo, for UNDO_MS; then the entries go on to the Trash (finishDelete).
  let trashNotice = $state<string | null>(null);
  let trashTimer: ReturnType<typeof setTimeout> | undefined;
  // Whether the status row still shows "Copied to the clipboard." (it lets go
  // after COPIED_MS; a new copy shows it again).
  let copiedShown = $state(true);
  let copiedTimer: ReturnType<typeof setTimeout> | undefined;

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
  const line = $derived(displaySnapshot === null ? '' : statusLine(displaySnapshot, copiedShown, settings.cleanupBackend));
  // A primitive, so the effect below runs when the notice changes, not on
  // every snapshot that carries the same one.
  const notice = $derived(displaySnapshot?.notice ?? null);

  /** Shows "Copied to the clipboard." in the status row for COPIED_MS. */
  function flashCopied(): void {
    clearTimeout(copiedTimer);
    copiedShown = true;
    copiedTimer = setTimeout(() => {
      copiedShown = false;
    }, COPIED_MS);
  }

  $effect(() => {
    if (notice === COPIED_NOTICE) untrack(flashCopied);
  });
  const alert = $derived(snapshot === null ? null : statusAlert(snapshot, actionError));
  const latest = $derived(levels.at(-1) ?? 0);
  const othersLatest = $derived(othersLevels.at(-1) ?? 0);
  // The finished meeting's library entry, once the drawer lists it (Open meeting).
  const archivedMeeting = $derived(snapshot?.phase === 'finished' && snapshot.meeting ? entries.find((e) => e.id === snapshot?.archived) : undefined);

  /** Takes a snapshot unless a newer one has already arrived (commands and events race). */
  function accept(next: Snapshot): void {
    if (!resetSnapshotBaseline && snapshot !== null && next.revision < snapshot.revision) return;
    resetSnapshotBaseline = false;
    // A part closed at a silence moves time into recordedMs while recording
    // goes on: shift the running start by as much, so the shown time stays continuous.
    const t = Date.now();
    if (next.phase === 'recording' && snapshot?.phase === 'recording' && recordingSince !== null && next.recordedMs > snapshot.recordedMs)
      recordingSince = t - Math.max(0, snapshot.recordedMs + t - recordingSince - next.recordedMs);
    if (next.phase === 'recording') recordingSince ??= Date.now();
    else recordingSince = null;
    if (next.phase !== 'recording' && next.phase !== 'paused') {
      levels = [];
      othersLevels = [];
    }
    if (next.phase === 'finished' && (snapshot?.phase !== 'finished' || snapshot.text !== next.text)) draft = next.text;
    if (next.phase !== 'finished') sessionChangesOn = false;
    const becameReady = next.phase === 'ready' && snapshot?.phase !== 'ready';
    snapshot = next;
    if (pendingRecorderFocus) {
      pendingRecorderFocus = false;
      focusRecorderAfterConnect();
    }
    if (becameReady && !webBackend) listInputs();
    if (next.libraryRevision > listedRevision) void list(next.libraryRevision);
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
      const current = entry;
      if (current !== null) {
        const shown = got.find((e) => e.id === current.id);
        if (shown !== undefined) {
          current.summary = shown.summary;
          current.audio = shown.audio;
          current.raw = shown.raw;
          current.kind = shown.kind;
          current.notes = shown.notes;
        }
      }
      if (query.trim() !== '') search(query);
    } catch (e) {
      if (mine === listing && gen === sessionGeneration) libraryError = errorText(e);
    }
  }

  /** The drawer's search field: lists the matching entries; only the latest search is kept, and a blank one shows them all. */
  function search(text: string): void {
    query = text;
    searching += 1;
    if (text.trim() === '') {
      matches = null;
      return;
    }
    const mine = searching;
    const gen = sessionGeneration;
    libraryList(text).then(
      (got) => {
        if (mine !== searching || gen !== sessionGeneration) return;
        matches = got;
        libraryError = null;
      },
      (e: unknown) => {
        if (mine === searching && gen === sessionGeneration) libraryError = errorText(e);
      },
    );
  }

  function saveSettings(next: Settings, onOk: () => void, onErr: (msg: string) => void): void {
    if (webBackend && !settingsLoaded) return;
    settings = next;
    const gen = sessionGeneration;
    settingsSet(next).then(
      () => {
        if (gen === sessionGeneration) onOk();
      },
      (e: unknown) => {
        if (gen === sessionGeneration) onErr(errorText(e));
      },
    );
  }

  function toggleLibrary(): void {
    saveSettings(
      { ...settings, libraryOpen: !settings.libraryOpen },
      () => {
        toggleError = null;
      },
      (msg) => {
        toggleError = msg;
      },
    );
  }

  /** The drawer's width while it is dragged or keyed: shown at once, saved by saveLibraryWidth. */
  function resizeLibrary(width: number): void {
    settings = { ...settings, libraryWidth: width };
  }

  function saveLibraryWidth(): void {
    saveSettings(
      settings,
      () => {
        toggleError = null;
      },
      (msg) => {
        toggleError = msg;
      },
    );
  }

  function setCleanup(on: boolean): void {
    saveSettings(
      { ...settings, cleanup: on },
      () => {
        settingsError = null;
      },
      (msg) => {
        settingsError = msg;
      },
    );
  }

  function setCopySound(on: boolean): void {
    saveSettings(
      { ...settings, copySound: on },
      () => {
        settingsError = null;
      },
      (msg) => {
        settingsError = msg;
      },
    );
  }

  function setPasteIntoApp(on: boolean): void {
    saveSettings(
      { ...settings, pasteIntoApp: on },
      () => {
        settingsError = null;
      },
      (msg) => {
        settingsError = msg;
      },
    );
  }

  /** Open System Settings…: the Accessibility pane, where the user lets Scriber paste; a failure is the Settings alert. */
  function openAccessibility(): void {
    accessibilityOpen().then(
      () => {
        settingsError = null;
      },
      (e: unknown) => {
        settingsError = errorText(e);
      },
    );
  }

  /** Whether macOS lets Scriber paste now, read again each time the Mac app's Settings opens (the user may have just changed it); unreadable leaves the last answer. */
  function checkPastePermission(): void {
    settingsGet().then(
      (s) => {
        settings = { ...settings, pastePermission: s.pastePermission };
      },
      () => undefined,
    );
  }

  function setTrashAfter(days: number): void {
    saveSettings(
      { ...settings, trashAfterDays: days },
      () => {
        settingsError = null;
      },
      (msg) => {
        settingsError = msg;
      },
    );
  }

  function setSilenceSplit(ms: number): void {
    saveSettings(
      { ...settings, silenceSplitMs: ms },
      () => {
        settingsError = null;
      },
      (msg) => {
        settingsError = msg;
      },
    );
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
    const previous = settings.inputDevice;
    settings = { ...settings, inputDevice: value };
    settingsSet(settings).then(
      () => {
        toggleError = null;
      },
      (e: unknown) => {
        settings = { ...settings, inputDevice: previous };
        toggleError = errorText(e);
      },
    );
  }

  /** A captured global shortcut: saved at once, the engine's answer adopted, and put back when the save fails. */
  function setShortcut(value: string): void {
    const previous = settings.toggleShortcut;
    settings = { ...settings, toggleShortcut: value };
    settingsSet(settings).then(
      (saved) => {
        settings = saved;
        settingsError = null;
      },
      (e: unknown) => {
        settings = { ...settings, toggleShortcut: previous };
        settingsError = errorText(e);
      },
    );
  }

  /** A captured pause shortcut: saved at once, the engine's answer adopted, and put back when the save fails. */
  function setPauseShortcut(value: string): void {
    const previous = settings.pauseShortcut;
    settings = { ...settings, pauseShortcut: value };
    settingsSet(settings).then(
      (saved) => {
        settings = saved;
        settingsError = null;
      },
      (e: unknown) => {
        settings = { ...settings, pauseShortcut: previous };
        settingsError = errorText(e);
      },
    );
  }

  function setSummaryModel(name: string): void {
    saveSettings(
      { ...settings, summaryModel: name },
      () => {
        settingsError = null;
      },
      (msg) => {
        settingsError = msg;
      },
    );
  }

  function setCleanupBackend(backend: CleanupBackend): void {
    saveSettings(
      { ...settings, cleanupBackend: backend },
      () => {
        settingsError = null;
      },
      (msg) => {
        settingsError = msg;
      },
    );
  }

  function setCleanupModel(name: string): void {
    saveSettings(
      { ...settings, cleanupModel: name },
      () => {
        settingsError = null;
      },
      (msg) => {
        settingsError = msg;
      },
    );
  }

  function setSummaries(on: boolean): void {
    saveSettings(
      { ...settings, summaries: on },
      () => {
        settingsError = null;
      },
      (msg) => {
        settingsError = msg;
      },
    );
  }

  /** Browse…: the open panel picks another glossary file, which is saved at once. */
  function browseVocabulary(): void {
    pickVocabularyFile(settings.vocabulary).then(
      (path) => {
        if (path === null) return;
        settings = { ...settings, vocabulary: path };
        settingsSet(settings).then(
          () => {
            settingsError = null;
          },
          (e: unknown) => {
            settingsError = errorText(e);
          },
        );
      },
      (e: unknown) => {
        settingsError = errorText(e);
      },
    );
  }

  /** Open in Text Editor: the engine creates the glossary when missing, then opens it. */
  function openVocabulary(): void {
    vocabularyOpen().catch((e: unknown) => {
      settingsError = errorText(e);
    });
  }

  /** Manage…: the editor opens on `list` and the core puts both lists in the snapshot (vocabularyView). */
  async function manageVocabulary(list: TermList): Promise<void> {
    termError = null;
    termList = list;
    await editTerms(vocabularyShow);
  }

  /** The editor closed: the core drops the lists; a failure is the Settings alert. */
  function vocabularyClosed(): void {
    termList = null;
    vocabularyHide().then(accept, (e: unknown) => {
      settingsError = errorText(e);
    });
  }

  /** Runs one editor call: the snapshot it answers, or its error in the editor's status row. */
  async function editTerms(call: () => Promise<Snapshot>): Promise<boolean> {
    termBusy = true;
    try {
      accept(await call());
      termError = null;
      return true;
    } catch (e) {
      termError = errorText(e);
      return false;
    } finally {
      termBusy = false;
    }
  }

  async function addTerm(list: TermList, term: string, spoken: string): Promise<boolean> {
    return editTerms(() => termAdd(list, term, spoken));
  }

  function removeTerm(list: TermList, term: string): void {
    void editTerms(() => termRemove(list, term));
  }

  function promoteTerm(term: string): void {
    void editTerms(() => termPromote(term));
  }

  /** Browse…: the open panel picks another learned list, which is saved at once. */
  function browseLearnedVocabulary(): void {
    pickVocabularyFile(settings.learnedVocabulary).then(
      (path) => {
        if (path === null) return;
        settings = { ...settings, learnedVocabulary: path };
        settingsSet(settings).then(
          () => {
            settingsError = null;
          },
          (e: unknown) => {
            settingsError = errorText(e);
          },
        );
      },
      (e: unknown) => {
        settingsError = errorText(e);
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
    pickModelFolder(settings.modelFolder).then(
      (path) => {
        if (path === null) return;
        settings = { ...settings, modelFolder: path };
        settingsSet(settings).then(
          () => {
            settingsError = null;
            dictationState().then(accept, (e: unknown) => {
              settingsError = errorText(e);
            });
          },
          (e: unknown) => {
            settingsError = errorText(e);
          },
        );
      },
      (e: unknown) => {
        settingsError = errorText(e);
      },
    );
  }

  /** Whether library entry `id` is the one shown (another may have been chosen meanwhile). */
  function showing(id: string): boolean {
    return entry !== null && entry.id === id;
  }

  $effect(() => {
    if (!webBackend && shownId !== null) void locateAudio(shownId, shownAudio);
  });

  /** Asks the bridge where entry `id`'s audio (`audio`, its file) is; only the latest answer is kept. */
  async function locateAudio(id: string, audio: string | null): Promise<void> {
    const mine = ++audioRequest;
    audioSrc = null;
    try {
      const src = await libraryAudio({ id, title: '', summary: '', audio, raw: false, kind: 'dictation', notes: null });
      if (mine === audioRequest && showing(id)) audioSrc = src;
    } catch (e) {
      if (mine === audioRequest && showing(id)) entryError = errorText(e);
    }
  }

  /** The player could not play the shown entry's audio. */
  function audioFailed(): void {
    entryError = AUDIO_FAILED;
  }

  /** Shows library entry `chosen` in place of the recorder. */
  async function select(chosen: LibraryEntry): Promise<void> {
    const gen = sessionGeneration;
    const req = ++entryRequest;
    entry = { id: chosen.id, title: chosen.title, summary: chosen.summary, audio: chosen.audio, raw: chosen.raw, kind: chosen.kind, notes: chosen.notes, transcript: null };
    entryError = null;
    entryStatus = '';
    renaming = false;
    editing = false;
    hideEntryChanges();
    if (snapshot?.entryStatus?.id === chosen.id && redoWorking) entryStatus = snapshot.entryStatus.text;
    try {
      const transcript = await libraryGet(chosen.id);
      if (gen === sessionGeneration && req === entryRequest && showing(chosen.id)) {
        entry = { ...entry, transcript };
      }
    } catch (e) {
      if (gen === sessionGeneration && req === entryRequest && showing(chosen.id)) {
        entryError = errorText(e);
      }
    }
  }

  function pick(chosen: LibraryEntry): void {
    leaveEdit(() => {
      void select(chosen);
    });
  }

  /** Does `then` now, or, with an unsaved edit, once the user agrees to discard it (ConfirmDiscard). */
  function leaveEdit(then: () => void): void {
    if (dirty) {
      leaving = then;
      return;
    }
    editing = false;
    then();
  }

  /** ConfirmDiscard's Discard: the edit goes, and the window goes on where the user was going. */
  function discardConfirmed(): void {
    const then = leaving as () => void;
    leaving = null;
    editing = false;
    then();
  }

  /** Edit: the transcript box becomes editable, holding the transcript, focused. */
  function startEdit(text: string): void {
    hideEntryChanges();
    editDraft = text;
    editing = true;
    void tick().then(() => editBox?.focus());
  }

  /** Cancel or Escape: the edit goes, the transcript stays as it was. */
  function cancelEdit(): void {
    if (!editBusy) editing = false;
  }

  /** Save, ⌘S or ⌘↩: the core writes the transcript (keeping Whisper's text), learns from the edit and says so in the status row. */
  async function saveEdit(id: string): Promise<void> {
    const gen = sessionGeneration;
    const text = editDraft;
    editBusy = true;
    try {
      const next = await libraryEdit(id, text);
      if (gen === sessionGeneration) saved(id, text, next);
    } catch (e) {
      if (gen === sessionGeneration && showing(id)) entryError = errorText(e);
    } finally {
      editBusy = false;
    }
  }

  /** An edit of entry `id` to `text` was saved: the box shows it, read-only again, and the status row what the core said. */
  function saved(id: string, text: string, next: Snapshot): void {
    accept(next);
    const current = entry;
    if (current?.id === id) {
      current.transcript = text;
      editing = false;
      if (next.entryStatus !== null) showEntryStatus(next.entryStatus);
    }
  }

  /** Clean up again or Transcribe again (`again`): the core starts the redo in the background; its entryStatus follows. */
  async function redo(id: string, again: (id: string) => Promise<Snapshot>): Promise<void> {
    const gen = sessionGeneration;
    try {
      const next = await again(id);
      if (gen === sessionGeneration) accept(next);
    } catch (e) {
      if (gen === sessionGeneration && showing(id)) entryError = errorText(e);
    }
  }

  // The core's word on the last edit or redo, in the shown entry's status row:
  // working and done as its status (done reads the new transcript), failed
  // as its error. Each status is shown once, when it first arrives.
  $effect(() => {
    const status = snapshot?.entryStatus ?? null;
    const key = JSON.stringify(status);
    if (key === statusSeen) return;
    statusSeen = key;
    if (status !== null)
      untrack(() => {
        showEntryStatus(status);
      });
  });

  function showEntryStatus(status: EntryStatus): void {
    if (!showing(status.id)) return;
    clearTimeout(entryStatusTimer);
    if (status.state === 'failed') {
      entryStatus = '';
      entryError = status.text;
      return;
    }
    entryError = null;
    entryStatus = status.text;
    if (status.state === 'done' && !editing) void reloadTranscript(status.id);
  }

  /** Reads entry `id`'s transcript again after a redo wrote it; only the latest read for the shown entry is kept. */
  async function reloadTranscript(id: string): Promise<void> {
    const gen = sessionGeneration;
    const req = entryRequest;
    try {
      const transcript = await libraryGet(id);
      const current = entry;
      if (gen === sessionGeneration && req === entryRequest && current?.id === id) current.transcript = transcript;
    } catch (e) {
      if (gen === sessionGeneration && showing(id)) entryError = errorText(e);
    }
  }

  /** Show changes on the shown entry, or off: the core keeps them in the snapshot while on. */
  function toggleEntryChanges(id: string): void {
    entryChangesOn = !entryChangesOn;
    void tellChanges(entryChangesOn ? id : '');
  }

  /** The shown entry's changes go (another entry is chosen, New, Edit). */
  function hideEntryChanges(): void {
    if (!entryChangesOn) return;
    entryChangesOn = false;
    void tellChanges('');
  }

  /** Show changes on the finished session, or off. */
  function toggleSessionChanges(): void {
    sessionChangesOn = !sessionChangesOn;
    void tellChanges(sessionChangesOn ? SESSION_CHANGES : '');
  }

  async function tellChanges(target: string): Promise<void> {
    try {
      accept(await showChanges(target));
    } catch (e) {
      entryChangesOn = false;
      sessionChangesOn = false;
      showError(errorText(e));
    }
  }

  /** Asks before entry `id` goes to the Trash, naming it by its summary (or `fallback`). */
  function askDelete(id: string, fallback: string): void {
    deleteTarget = { ids: [id], label: rowSummary(entries.find((e) => e.id === id)?.summary ?? fallback) };
  }

  /** The drawer's Select toggle, Cancel or Escape: selection mode starts or ends, with nothing checked. */
  function setSelecting(on: boolean): void {
    selecting = on;
    checked = [];
  }

  /** A row's checkbox in selection mode. */
  function check(id: string, on: boolean): void {
    checked = on ? [...checked, id] : checked.filter((c) => c !== id);
  }

  /** The selection bar's Move to Trash: asks first, about exactly the checked ids. */
  function deleteChecked(): void {
    const one = checked.length === 1 ? entries.find((e) => e.id === checked[0]) : undefined;
    deleteTarget = { ids: [...checked], label: one === undefined ? '' : rowSummary(one.summary) };
  }

  /** Shows `text` in the status rows beside Undo for UNDO_MS; then the held entries go on to the Trash. */
  function offerUndo(text: string): void {
    clearTimeout(trashTimer);
    actionError = null;
    entryError = null;
    trashNotice = text;
    trashTimer = setTimeout(() => {
      trashNotice = null;
      void finishDelete();
    }, UNDO_MS);
  }

  /** A message for whichever status row is showing. */
  function showError(message: string): void {
    if (entry !== null) entryError = message;
    else actionError = message;
  }

  /** The Undo lapsed: the core sends what the last delete holds on to the Trash. */
  async function finishDelete(): Promise<void> {
    try {
      accept(await libraryFinishDelete());
    } catch (e) {
      showError(errorText(e));
    }
  }

  /** Undo: the core puts the deleted entries back, and the drawer lists them again. */
  async function undoDelete(): Promise<void> {
    clearTimeout(trashTimer);
    trashNotice = null;
    try {
      accept(await libraryUndoDelete());
    } catch (e) {
      showError(errorText(e));
    }
  }

  // With the automatic clearing on, the core is told whenever the shown entry
  // changes (it starts with none), so it never clears the one shown.
  let toldShown: string | null = null;
  $effect(() => {
    const id = shownId;
    if (settings.trashAfterDays > 0 && id !== toldShown) {
      toldShown = id;
      void tellShown(id ?? '');
    }
  });

  async function tellShown(id: string): Promise<void> {
    try {
      accept(await libraryShow(id));
    } catch {
      // Only the clearing's courtesy to the shown entry is lost; the next change tells it again.
    }
  }

  function deleteFromDrawer(chosen: LibraryEntry): void {
    askDelete(chosen.id, chosen.title);
  }

  function deleteConfirmed(ids: string[]): void {
    void confirmDelete(ids);
  }

  /** The shown entry goes back to the recorder when it is among `ids` (an unsaved edit goes with it: the delete was asked about). */
  function leaveDeleted(ids: string[]): void {
    if (entry !== null && ids.includes(entry.id)) {
      entry = null;
      entryError = null;
      entryStatus = '';
      renaming = false;
      editing = false;
      entryChangesOn = false;
    }
  }

  /**
   * Moves the entries `ids` to the Trash (one with deleteEntry, several with
   * deleteEntries), leaves selection mode and offers Undo. When only some
   * moved, the core's sentence takes the notice's place, still with Undo.
   */
  async function confirmDelete(ids: string[]): Promise<void> {
    const gen = sessionGeneration;
    deleting = true;
    try {
      const next = await (ids.length === 1 ? libraryDelete(String(ids[0])) : libraryDeleteMany(ids));
      if (gen !== sessionGeneration) return;
      accept(next);
      leaveDeleted(ids);
      setSelecting(false);
      offerUndo(TRASHED_NOTICE);
    } catch (e) {
      if (gen !== sessionGeneration) return;
      const message = errorText(e);
      if (partlyTrashed(message)) {
        await list(listedRevision);
        leaveDeleted(ids.filter((id) => !entries.some((listed) => listed.id === id)));
        setSelecting(false);
        offerUndo(message);
      } else showError(message);
    } finally {
      deleting = false;
      deleteTarget = null;
    }
  }

  /** Shows `text` in the entry's status row for COPIED_MS. */
  function flashEntry(text: string): void {
    entryError = null;
    entryStatus = text;
    clearTimeout(entryStatusTimer);
    entryStatusTimer = setTimeout(() => {
      entryStatus = '';
    }, COPIED_MS);
  }

  /** The pencil (or a double-click on the name): the name becomes a text field holding it, selected. */
  function startRename(id: string, name: string): void {
    renameId = id;
    renameDraft = name;
    renaming = true;
    void tick().then(() => {
      renameInput?.focus();
      renameInput?.select();
    });
  }

  /** Escape, or leaving the field: the name stays as it was. */
  function cancelRename(): void {
    if (!renameBusy) renaming = false;
  }

  /** Return in the name field: the core renames the entry (refusing a blank name), and the drawer lists it again. */
  async function saveRename(id: string): Promise<void> {
    const gen = sessionGeneration;
    renameBusy = true;
    try {
      const next = await libraryRename(id, renameDraft);
      if (gen !== sessionGeneration) return;
      accept(next);
      if (showing(id)) {
        renaming = false;
        entryError = null;
      }
    } catch (e) {
      if (gen === sessionGeneration && showing(id)) {
        entryError = errorText(e);
        renameInput?.focus();
      }
    } finally {
      renameBusy = false;
    }
  }

  function renameKeydown(e: KeyboardEvent): void {
    if (e.key === 'Enter' && !e.isComposing) {
      e.preventDefault();
      if (!renameBusy) void saveRename(renameId);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      cancelRename();
    }
  }

  /** Export…: the save panel, then the core writes the entry's Markdown; a cancelled panel does nothing. */
  async function exportEntry(id: string, name: string): Promise<void> {
    const gen = sessionGeneration;
    exporting = true;
    try {
      const path = await libraryExport(id, name);
      if (path !== null && gen === sessionGeneration && showing(id)) flashEntry(exportedNotice(path));
    } catch (e) {
      if (gen === sessionGeneration && showing(id)) entryError = errorText(e);
    } finally {
      exporting = false;
    }
  }

  /** Reveal in Finder: the Finder shows the entry's folder. */
  async function revealEntry(id: string): Promise<void> {
    const gen = sessionGeneration;
    try {
      await libraryReveal(id);
      if (gen === sessionGeneration && showing(id)) entryError = null;
    } catch (e) {
      if (gen === sessionGeneration && showing(id)) entryError = errorText(e);
    }
  }

  async function copyEntry(id: string): Promise<boolean> {
    const gen = sessionGeneration;
    const req = entryRequest;
    entryStatus = '';
    try {
      await libraryCopy(id);
      if (gen !== sessionGeneration || req !== entryRequest || !showing(id)) return false;
      flashEntry(COPIED_NOTICE);
      return true;
    } catch (e) {
      if (gen === sessionGeneration && req === entryRequest && showing(id)) {
        entryError = errorText(e);
      }
      return false;
    }
  }

  /** New: back to the recorder from an entry (asking first about an unsaved edit), and a new session when the phase allows one. */
  function newPressed(): void {
    leaveEdit(() => {
      hideEntryChanges();
      entry = null;
      if (can('new')) void run('new');
    });
  }

  /** A level from the microphone; one that arrives after Pause is dropped, so the waveform freezes. */
  function hear(level: number): void {
    if (snapshot?.phase === 'recording') levels = pushLevel(levels, level);
  }

  /** A level from the system audio while a meeting records; dropped after Pause like the microphone's. */
  function hearOthers(level: number): void {
    if (snapshot?.phase === 'recording') othersLevels = pushLevel(othersLevels, level);
  }

  /** A recorder row button: Record meeting goes through startMeeting, every other one to the core. */
  function pressControl(action: Action): void {
    if (action === 'recordMeeting') startMeeting();
    else void run(action);
  }

  /** Record meeting: asks first while the consent notice has never been acknowledged, else records the meeting. */
  function startMeeting(): void {
    if (settings.meetingConsent) void run('recordMeeting');
    else consentOpen = true;
  }

  /** I understand: the consent is saved, then the meeting records; a failed save records nothing and says why. */
  function consentGiven(): void {
    consentOpen = false;
    saveSettings(
      { ...settings, meetingConsent: true },
      () => {
        void run('recordMeeting');
      },
      (msg) => {
        settings = { ...settings, meetingConsent: false };
        actionError = msg;
      },
    );
  }

  /** Open System Settings… beside othersError: Privacy & Security, Screen & System Audio Recording. */
  async function openAudioCapture(): Promise<void> {
    try {
      accept(await audioCaptureOpen());
      actionError = null;
    } catch (e) {
      actionError = errorText(e);
    }
  }

  /** Open meeting (offered only once the drawer lists it): the finished meeting's entry, shown from the library. */
  function openMeeting(): void {
    pick(archivedMeeting as LibraryEntry);
  }

  /** Copy notes: the core puts the meeting's notes on the clipboard. */
  async function copyNotes(id: string): Promise<void> {
    const gen = sessionGeneration;
    try {
      accept(await notesCopy(id));
      if (gen === sessionGeneration && showing(id)) flashEntry(COPIED_NOTICE);
    } catch (e) {
      if (gen === sessionGeneration && showing(id)) entryError = errorText(e);
    }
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
        settings = s;
        settingsLoaded = true;
      },
      () => undefined,
    );
    void loadSession();
    // Settings shows no version line when the version cannot be read.
    appVersion().then(
      (v) => {
        if (gen === sessionGeneration) version = v;
      },
      () => undefined,
    );
    if (settingsOpen) listModels();
  }

  function resetForOriginSwitch(nextOrigin: string): void {
    activeOrigin = nextOrigin;
    sessionGeneration += 1;
    listing += 1;
    modelListing += 1;
    inputListing += 1;
    entryRequest += 1;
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
    query = '';
    matches = null;
    searching += 1;
    entry = null;
    entryError = null;
    entryStatus = '';
    renaming = false;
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
      const primary = document.querySelector<HTMLButtonElement>('main .controls button:not(:disabled)');
      const newBtn = document.querySelector<HTMLButtonElement>('.band button.primary:not(:disabled)');
      (primary ?? newBtn ?? settingsButton)?.focus();
      focusFromPointer = true;
      pointerDown = false;
    });
  }

  function focusRecoveryTrigger(): void {
    void tick().then(() => {
      (recoveryConnectButton ?? settingsButton)?.focus();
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
      listModels();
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
      const next = await (action === 'recordMeeting' ? meetingRecord() : act(action, action === 'copy' ? draft : ''));
      if (gen === sessionGeneration) {
        accept(next);
        actionError = null;
        if (action === 'copy' && next.notice === COPIED_NOTICE) flashCopied();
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
    void onDictationChanged(accept);
    void onLevel(hear);
    void onOthersLevel(hearOthers);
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
    if ((action === 'record' || action === 'recordMeeting' || action === 'resume') && !modelReady) return false;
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
    settingsOpen = true;
    listModels();
    if (!webBackend) checkPastePermission();
    settingsFromPointer = fromPointer;
  }

  function settingsClosed(): void { settingsOpen = false; settingsButton?.focus(); focusFromPointer = settingsFromPointer; pointerDown = false; }

  // In-window shortcuts: ⌘, opens Settings (in every phase, unless Settings is open or the focus is in a menu); ⌘N is New, Space is Record, Pause and Resume, Return
  // is Done; with an entry shown, ⌘⌫ asks to move it to the Trash. None acts while Settings, Connect, the meeting consent or the Trash confirmation is open. Record meeting has no key. A key whose action the phase does not allow does nothing here.
  // Handling one cancels its default, so a button that merely has focus from
  // a click is not clicked as well; a button reached with Tab keeps Space and
  // Return for itself. A held key's repeats are swallowed.
  function onKeydown(e: KeyboardEvent): void {
    if (e.key === 'Tab') pointerDown = false;
    if (settingsOpen || connectOpen || consentOpen || deleteTarget !== null || leaving !== null) return;
    if (e.target instanceof Element && e.target.closest('[role="menu"]') !== null) return;
    if (opensSettings(e)) {
      e.preventDefault();
      if (!e.repeat) openSettings(true);
      return;
    }
    if (entry !== null) {
      // An entry is shown: only ⌘N (back to the recorder) and ⌘⌫ (Move to
      // Trash, unless the focus is in a field that edits text) act, and while
      // its transcript is edited ⌘S or ⌘↩ save and Escape cancels.
      const edit = editing ? editKey(e) : null;
      if (edit !== null) {
        e.preventDefault();
        if (!e.repeat && edit === 'cancel') cancelEdit();
        else if (!e.repeat && !editBusy) void saveEdit(entry.id);
      } else if (shortcut(e, 'idle', true) === 'new') {
        e.preventDefault();
        if (!e.repeat) newPressed();
      } else if (deletesEntry(e) && !editsText(e.target)) {
        e.preventDefault();
        if (!e.repeat && !deleting) askDelete(entry.id, entry.title);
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

  /** Where ⌘⌫ deletes text instead: a text field the user can type in. */
  function editsText(target: EventTarget | null): boolean {
    if (!(target instanceof HTMLElement)) return false;
    if (target.isContentEditable) return true;
    return target.matches(TEXT_FIELDS) && !(target as HTMLInputElement).readOnly;
  }

  function onKeyup(e: KeyboardEvent): void {
    if (e.key !== ' ' || !swallowSpaceUp) return;
    swallowSpaceUp = false;
    e.preventDefault();
  }
</script>

<svelte:window
  onkeydown={onKeydown}
  onkeyup={onKeyup}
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
    {#if entry !== null}
      <div class="entry-head">
        {#if renaming}
          <input
            class="entry-rename"
            type="text"
            aria-label="Name"
            spellcheck="false"
            bind:this={renameInput}
            bind:value={renameDraft}
            readonly={renameBusy}
            onkeydown={renameKeydown}
            onblur={cancelRename}
          />
        {:else}
          <!-- A double-click renames too; the pencil is the keyboard's way. -->
          <h2
            class="entry-heading"
            title={rowSummary(entry.summary)}
            ondblclick={() => {
              if (entry !== null) startRename(entry.id, entry.summary);
            }}
          >
            {rowSummary(entry.summary)}
          </h2>
          <button
            type="button"
            class="icon entry-action"
            aria-label="Rename"
            title="Rename"
            onclick={() => {
              if (entry !== null) startRename(entry.id, entry.summary);
            }}
          >
            <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
              <path fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" d="M11.3 2.2l2.5 2.5-7.9 7.9-3.2.7.7-3.2z" />
              <path fill="none" stroke="currentColor" stroke-width="1.3" d="M9.8 3.7l2.5 2.5" />
            </svg>
          </button>
        {/if}
        <div class="entry-actions">
          <button
            type="button"
            class="icon entry-action"
            aria-label="Export…"
            title="Export…"
            disabled={exporting || entry.transcript === null}
            onclick={() => {
              if (entry !== null) void exportEntry(entry.id, entry.summary);
            }}
          >
            <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
              <path fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" d="M8 10V2.5M5 5.5l3-3 3 3M2.5 9.5v3a1 1 0 0 0 1 1h9a1 1 0 0 0 1-1v-3" />
            </svg>
          </button>
          {#if !webBackend}
            <button
              type="button"
              class="icon entry-action"
              aria-label="Reveal in Finder"
              title="Reveal in Finder"
              onclick={() => {
                if (entry !== null) void revealEntry(entry.id);
              }}
            >
              <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
                <path fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" d="M1.5 4a1 1 0 0 1 1-1h3.6l1.4 1.5h6a1 1 0 0 1 1 1V12a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1z" />
              </svg>
            </button>
          {/if}
          <button
            type="button"
            class="icon entry-action entry-delete"
            aria-label="Move to Trash"
            title={DELETE_TITLE}
            aria-keyshortcuts={DELETE_SHORTCUT.aria}
            disabled={deleting}
            onclick={() => {
              if (entry !== null) askDelete(entry.id, entry.title);
            }}
          >
            <TrashIcon size={16} />
          </button>
        </div>
      </div>
      <p class="entry-when">{entry.title}</p>
      {#if !webBackend}
        {#key entry.id}
          {#key audioSrc}
            <AudioPlayer src={audioSrc} kept={entry.audio !== null} recording={snapshot?.phase === 'recording'} onfail={audioFailed} />
          {/key}
        {/key}
      {/if}
      {#if entry.kind === 'meeting'}
        <section class="notes" aria-labelledby="notes-name">
          <div class="transcript-head">
            <h3 class="transcript-name" id="notes-name">Notes</h3>
            <div class="transcript-tools">
              {#if entry.notes !== null}
                {#if !webBackend}
                  <button
                    type="button"
                    class="tool"
                    onclick={() => {
                      if (entry !== null) void copyNotes(entry.id);
                    }}
                  >
                    Copy notes
                  </button>
                {/if}
                <button
                  type="button"
                  class="tool"
                  disabled={redoWorking}
                  onclick={() => {
                    if (entry !== null) void redo(entry.id, notesWrite);
                  }}
                >
                  Write notes again
                </button>
              {/if}
            </div>
          </div>
          {#if entry.notes !== null}
            <NotesView notes={entry.notes} />
          {:else}
            <div class="notes-none">
              <p>{notesReason(snapshot?.entryStatus ?? null, entry.id)}</p>
              <button
                type="button"
                class="tool"
                disabled={redoWorking}
                onclick={() => {
                  if (entry !== null) void redo(entry.id, notesWrite);
                }}
              >
                Write notes
              </button>
            </div>
          {/if}
        </section>
      {/if}
      {#if entry.transcript !== null}
        {@const transcript = entry.transcript}
        <div class="transcript" class:beside-notes={entry.kind === 'meeting'}>
          <div class="transcript-head">
            {#if entryChanges === null}
              <label for="entry-transcript">Transcript</label>
            {:else}
              <span class="transcript-name">Changes</span>
            {/if}
            <div class="transcript-tools">
              {#if editing}
                <button type="button" class="tool" disabled={editBusy} aria-keyshortcuts={CANCEL_SHORTCUT.aria} title={`Cancel (${CANCEL_SHORTCUT.hint})`} onclick={cancelEdit}>Cancel</button>
                <button
                  type="button"
                  class="tool primary"
                  disabled={editBusy}
                  aria-keyshortcuts={`${SAVE_SHORTCUT.aria} Meta+Enter`}
                  title={`Save (${SAVE_SHORTCUT.hint})`}
                  onclick={() => {
                    if (entry !== null) void saveEdit(entry.id);
                  }}
                >
                  Save
                </button>
              {:else}
                {#if entry.raw}
                  <button
                    type="button"
                    class="icon entry-action"
                    aria-label="Show changes"
                    title="Show changes from Whisper's text"
                    aria-pressed={entryChangesOn}
                    onclick={() => {
                      if (entry !== null) toggleEntryChanges(entry.id);
                    }}
                  >
                    <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
                      <path fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" d="M2.5 4.5h5M2.5 8h11M2.5 11.5h7M10.5 3v3M9 4.5h3" />
                    </svg>
                  </button>
                {/if}
                {#if entry.kind !== 'meeting'}
                <button
                  type="button"
                  class="icon entry-action"
                  aria-label="Clean up again with local AI"
                  title="Clean up again with local AI"
                  disabled={redoWorking}
                  onclick={() => {
                    if (entry !== null) void redo(entry.id, libraryCleanAgain);
                  }}
                >
                  <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
                    <path fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" d="M6.5 2l1.2 3.3L11 6.5 7.7 7.7 6.5 11 5.3 7.7 2 6.5l3.3-1.2zM12 9.5l.6 1.4 1.4.6-1.4.6-.6 1.4-.6-1.4-1.4-.6 1.4-.6z" />
                  </svg>
                </button>
                <button
                  type="button"
                  class="icon entry-action"
                  aria-label="Transcribe again"
                  title="Transcribe again"
                  disabled={redoWorking || entry.audio === null}
                  onclick={() => {
                    if (entry !== null) void redo(entry.id, libraryTranscribeAgain);
                  }}
                >
                  <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
                    <path fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" d="M13 8a5 5 0 1 1-1.5-3.6M13 2.5v2.5h-2.5" />
                  </svg>
                </button>
                {/if}
                <button
                  type="button"
                  class="icon entry-action"
                  aria-label="Edit transcript"
                  title="Edit transcript"
                  disabled={redoWorking}
                  onclick={() => {
                    startEdit(transcript);
                  }}
                >
                  <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
                    <path fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" d="M2.5 13.5h11M10.2 2.8l2 2-6.4 6.4-2.6.6.6-2.6z" />
                  </svg>
                </button>
              {/if}
            </div>
          </div>
          <div class="transcript-box">
            {#if entryChanges !== null}
              <ChangesView parts={entryChanges} />
            {:else if editing}
              <textarea id="entry-transcript" bind:this={editBox} bind:value={editDraft} readonly={editBusy} spellcheck="true"></textarea>
            {:else}
              <textarea id="entry-transcript" readonly value={transcript}></textarea>
            {/if}
            {#key entry.id}<CopyButton copy={() => copyEntry(entry?.id ?? '')} />{/key}
          </div>
        </div>
      {/if}
      <div class="status-row">
        <p class="entry-status" class:visually-hidden={entryError !== null} aria-live="polite" title={trashNotice ?? undefined}>{trashNotice ?? entryStatus}</p>
        {#if entryError !== null}
          <p class="error" role="alert" title={entryError}>{entryError}</p>
        {/if}
        {#if trashNotice !== null}
          <button type="button" class="row-action" onclick={undoDelete}>Undo</button>
        {/if}
      </div>
    {:else if webBackend && snapshot === null && (loadError !== null || webNeedsRecovery)}
      <p class="error" role="alert">{webRecoveryMessage}</p>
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
      <p class="error" role="alert">Could not read the session: {loadError}</p>
      <button type="button" onclick={retryLoad}>Try again</button>
    {:else if snapshot !== null}
      <div class="status-row" class:wrap={snapshot.phase === 'finished' && snapshot.text === '' && alert === null}>
        <p class="status" aria-live="polite" title={trashNotice ?? line} class:visually-hidden={alert !== null}>{trashNotice ?? line}</p>
        {#if alert !== null}
          <p class="error" role="alert" title={alert}>{alert}</p>
        {/if}
        {#if snapshot.modelError !== null}
          <button type="button" class="row-action" onclick={() => run('downloadModel')} disabled={!can('downloadModel')}>Retry download</button>
        {/if}
        {#if snapshot.othersError !== null}
          <button type="button" class="row-action" onclick={openAudioCapture}>Open System Settings…</button>
        {/if}
        {#if archivedMeeting !== undefined}
          <button type="button" class="row-action" onclick={openMeeting}>Open meeting</button>
        {/if}
        {#if trashNotice !== null}
          <button type="button" class="row-action" onclick={undoDelete}>Undo</button>
        {:else if snapshot.phase === 'finished' && snapshot.learned.length > 0}
          <button type="button" class="row-action" disabled={busy} onclick={() => run('undoLearn')}>Undo</button>
        {/if}
      </div>

      {#if snapshot.phase === 'ready' || snapshot.phase === 'recording' || snapshot.phase === 'paused'}
        {#if webBackend}
          {@const micName = snapshot.microphone ?? 'Browser microphone'}
          <div class="mic-row">
            <span class="mic-indicator" title={micName}>
              <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
                <rect x="5.5" y="1.5" width="5" height="8.5" rx="2.5" fill="none" stroke="currentColor" />
                <path d="M3 7.5a5 5 0 0 0 10 0" fill="none" stroke="currentColor" />
                <line x1="8" y1="12.5" x2="8" y2="14.5" stroke="currentColor" />
              </svg>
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
        {#each controlsFor(snapshot.phase, !webBackend) as control (control.action)}
          {@const keys = SHORTCUTS[control.action]}
          <button
            type="button"
            class={control.rank}
            disabled={!can(control.action)}
            aria-keyshortcuts={keys?.aria}
            aria-haspopup={control.action === 'recordMeeting' && !settings.meetingConsent ? 'dialog' : undefined}
            onclick={(e) => {
              if (e.detail <= 1) pressControl(control.action);
            }}
          >
            {control.label}
            {#if keys !== undefined}<kbd aria-hidden="true">{keys.hint}</kbd>{/if}
          </button>
        {/each}
      </div>

      {#if !webBackend && snapshot.phase === 'ready'}
        <p class="hint">{MEETING_HINT}</p>
      {/if}

      {#if metering}
        <!-- A meeting keeps both meters, You and Others, for as long as it records: the second is
             never added or taken away within it (expectNoShift in tests/e2e/meeting.spec.ts). -->
        <div class="meter" class:frozen={snapshot.phase === 'paused'} class:labelled={snapshot.meeting}>
          {#if snapshot.meeting}<span class="meter-label" aria-hidden="true">You</span>{/if}
          <div class="wave" aria-hidden="true" data-count={levels.length} data-slots={barCount(waveWidth)} bind:clientWidth={waveWidth}>
            {#each bars(levels, barCount(waveWidth)) as level, i (i)}
              <span class="bar" style:--level={level}></span>
            {/each}
          </div>
          <div class="level" aria-hidden="true">
            <span class="level-fill" style:--level={latest}></span>
          </div>
          <span class="visually-hidden">
            {snapshot.meeting ? 'You: ' : ''}{snapshot.phase === 'paused'
              ? 'The microphone is off while paused.'
              : latest > 0
                ? 'The microphone is picking up sound.'
                : 'Listening for sound from the microphone.'}
          </span>
        </div>
        {#if snapshot.meeting}
          <div class="meter labelled others" class:frozen={snapshot.phase === 'paused'}>
            <span class="meter-label" aria-hidden="true">Others</span>
            <div class="wave" aria-hidden="true" data-count={othersLevels.length}>
              {#each bars(othersLevels, barCount(waveWidth)) as level, i (i)}
                <span class="bar" style:--level={level}></span>
              {/each}
            </div>
            <div class="level" aria-hidden="true">
              <span class="level-fill" style:--level={othersLatest}></span>
            </div>
            <span class="visually-hidden">
              Others: {snapshot.othersError !== null
                ? "The other apps' sound is not being captured."
                : snapshot.phase === 'paused'
                  ? "The other apps' sound is off while paused."
                  : othersLatest > 0
                    ? 'The other apps are playing sound.'
                    : 'Listening for sound from the other apps.'}
            </span>
          </div>
        {/if}
        {#if snapshot.partial !== ''}
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <div class="partial" role="region" aria-label="Heard so far" tabindex="0">{snapshot.partial}</div>
        {/if}
      {/if}

      {#if snapshot.phase === 'finished'}
        <div class="transcript">
          <div class="transcript-head">
            {#if sessionChanges === null}
              <label for="transcript">Transcript</label>
            {:else}
              <span class="transcript-name">Changes</span>
            {/if}
            {#if sessionChanged}
              <div class="transcript-tools">
                <button type="button" class="icon entry-action" aria-label="Show changes" title="Show changes from Whisper's text" aria-pressed={sessionChangesOn} onclick={toggleSessionChanges}>
                  <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
                    <path fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" d="M2.5 4.5h5M2.5 8h11M2.5 11.5h7M10.5 3v3M9 4.5h3" />
                  </svg>
                </button>
              </div>
            {/if}
          </div>
          <div class="transcript-box">
            {#if sessionChanges !== null}
              <ChangesView parts={sessionChanges} />
            {:else}
              <textarea id="transcript" bind:value={draft} spellcheck="true"></textarea>
            {/if}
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
    {/if}
  </main>

  <LibraryDrawer
    {entries}
    {matches}
    {query}
    onsearch={search}
    open={settings.libraryOpen}
    selected={entry?.id ?? null}
    error={libraryError}
    width={settings.libraryWidth}
    onselect={pick}
    ondelete={deleteFromDrawer}
    {deleting}
    {selecting}
    {checked}
    onselecting={setSelecting}
    oncheck={check}
    ondeletechecked={deleteChecked}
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
      <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
        <rect x="1.5" y="2.5" width="13" height="11" rx="2" fill="none" stroke="currentColor" />
        <line x1="6" y1="2.5" x2="6" y2="13.5" stroke="currentColor" />
      </svg>
    </button>
    <h1 class="visually-hidden">Dictation</h1>
    <div class="band-spacer" data-tauri-drag-region></div>
    {#if toggleError !== null}
      <p class="error" role="alert" title={toggleError}>{toggleError}</p>
    {/if}
    {#if snapshot !== null && snapshot.meeting && entry === null}
      <span class="meeting-label" class:live={snapshot.phase === 'recording'} data-tauri-drag-region>Meeting</span>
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
      class="icon"
      class:primary={snapshot?.phase === 'idle' && entry === null && !webNeedsRecovery}
      aria-label="New"
      title={NEW_TITLE}
      onclick={newPressed}
      disabled={entry === null && !can('new')} aria-keyshortcuts={SHORTCUTS.new?.aria}>
      <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
        <path fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" d="M7.5 2.5H4A1.5 1.5 0 0 0 2.5 4v8A1.5 1.5 0 0 0 4 13.5h8a1.5 1.5 0 0 0 1.5-1.5V8.5" />
        <path fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" d="M11.6 2.1l2.3 2.3-5.6 5.6-2.9.6.6-2.9z" />
      </svg>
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
      <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16">
        <path fill="currentColor" fill-rule="evenodd" d="M6.11 3.00 6.81 0.85 9.19 0.85 9.89 3.00 10.20 3.12 12.22 2.10 13.90 3.78 12.88 5.80 13.00 6.11 15.15 6.81 15.15 9.19 13.00 9.89 12.88 10.20 13.90 12.22 12.22 13.90 10.20 12.88 9.89 13.00 9.19 15.15 6.81 15.15 6.11 13.00 5.80 12.88 3.78 13.90 2.10 12.22 3.12 10.20 3.00 9.89 0.85 9.19 0.85 6.81 3.00 6.11 3.12 5.80 2.10 3.78 3.78 2.10 5.80 3.12ZM8 5.65a2.35 2.35 0 1 0 0 4.7a2.35 2.35 0 1 0 0 -4.7Z" />
      </svg>
    </button>
  </header>

  <SettingsPanel
    bind:this={settingsPanel}
    {settings}
    open={settingsOpen}
    error={settingsError}
    {models}
    {ollamaDown}
    {ollamaReason}
    {version}
    web={webBackend}
    settingsReady={settingsLoaded}
    effectiveOrigin={webUi.connection.effectiveOrigin}
    initialFocus={settingsInitialFocus}
    onconnect={openConnectFromSettings}
    onsummaries={setSummaries}
    onsummarymodel={setSummaryModel}
    oncleanupmodel={setCleanupModel}
    oncleanupbackend={setCleanupBackend}
    oncleanup={setCleanup}
    onbrowse={browseVocabulary}
    onopenvocabulary={openVocabulary}
    onbrowselearned={browseLearnedVocabulary}
    onopenlearned={openLearnedVocabulary}
    onmanage={manageVocabulary}
    onbrowsemodel={browseModelFolder}
    onsilencesplit={setSilenceSplit}
    ontrashafter={setTrashAfter}
    onshortcut={setShortcut}
    onpauseshortcut={setPauseShortcut}
    oncopysound={setCopySound}
    onpasteintoapp={setPasteIntoApp}
    onopenaccessibility={openAccessibility}
    onclose={settingsClosed}
  />

  <VocabularyEditor
    list={termList}
    view={snapshot?.vocabularyView ?? null}
    busy={termBusy}
    error={termError}
    onadd={addTerm}
    onremove={removeTerm}
    onpromote={promoteTerm}
    onclose={vocabularyClosed}
  />

  <ConfirmDiscard
    open={leaving !== null}
    ondiscard={discardConfirmed}
    oncancel={() => {
      leaving = null;
    }}
  />

  <ConfirmMeeting
    open={consentOpen}
    onconfirm={consentGiven}
    oncancel={() => {
      consentOpen = false;
    }}
  />

  <ConfirmDelete
    target={deleteTarget}
    busy={deleting}
    onconfirm={deleteConfirmed}
    oncancel={() => {
      deleteTarget = null;
    }}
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
