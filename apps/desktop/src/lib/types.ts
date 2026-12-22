// The bridge contract's JSON shapes (docs/design.md). The Rust side is
// crates/scriber-core/src/model.rs; crates/scriber-core/tests/fixtures/bridge-shapes.json
// holds one example of each, checked against both sides.

export type Phase = 'idle' | 'ready' | 'recording' | 'paused' | 'transcribing' | 'finished' | 'failed';

export type Action = 'new' | 'record' | 'pause' | 'resume' | 'done' | 'discard' | 'retry' | 'copy' | 'accept' | 'downloadModel' | 'undoLearn';

/** Stable catalog identifier for a local speech recognition model. */
export type SpeechModelId = 'parakeet-tdt-0.6b-v3' | 'qwen3-asr-1.7b' | 'whisper-large-v3-turbo';

/** How far the speech model's download has got. */
export interface Download {
  /** The speech model family this download is fetching. */
  model: SpeechModelId;
  receivedBytes: number;
  totalBytes: number;
}

export interface Snapshot {
  /** Grows with every change; the window keeps the highest it has seen. */
  revision: number;
  phase: Phase;
  /** Milliseconds of audio in the closed segments; the window adds the running one. */
  recordedMs: number;
  /** Segments recorded in this session. */
  segments: number;
  /** Of those, how many are still being transcribed. */
  pending: number;
  /** The transcript once finished; empty before. */
  text: string;
  /** Why the session failed, when the phase is `failed`. */
  error: string | null;
  /** One sentence about the last action. */
  notice: string | null;
  /** Set when the speech model is missing and not downloading; the window offers `downloadModel`. */
  modelError: string | null;
  /** The speech model's download, while it runs. */
  download: Download | null;
  /** Grows whenever the recording library gains an entry or a summary; the window lists it again. */
  libraryRevision: number;
  /** The input device opened for this session's latest segment, by name; null before the first Record. */
  microphone: string | null;
  /** The terms the last Copy learned from the user's corrections, until Undo, New, Discard or relaunch; [] when none. */
  learned: string[];
  /** The heard segments' raw Whisper text so far, joined in recording order; '' for a new session. */
  partial: string;
  /** Finished only: Whisper's joined transcript before cleanup, glyphs and learned spellings; null before finish and after a relaunch. */
  rawText: string | null;
  /** True exactly while phase is 'transcribing' and the local-AI cleanup pass is outstanding; false in every other state. */
  postProcessing: boolean;
  /** The user's saved speech model preference; null means Automatic. */
  requestedModel: SpeechModelId | null;
  /** The speech model the active transcriber port currently runs. */
  effectiveModel: SpeechModelId;
}

/** One recording in the library, as the drawer lists it. */
export interface LibraryEntry {
  /** The entry's folder name: its start, `20261026-140309`, with `-2` and so on after a collision. */
  id: string;
  /** Its start in local time: `2026-10-26 14:03:09`. */
  title: string;
  /** One sentence: the local model's summary, or an excerpt of the transcript. */
  summary: string;
}

/** The user's settings. */
export interface Settings {
  /** Whether new recordings are summarized by the local model (Ollama). */
  summaries: boolean;
  /** Whether the library drawer is open. */
  libraryOpen: boolean;
  /** The glossary file's absolute path; send '' when it is not known yet (the saved one is kept). */
  vocabulary: string;
  /** Whether each transcript is cleaned up by the local model (Ollama). */
  cleanup: boolean;
  /** The Ollama model for summaries. */
  summaryModel: string;
  /** The Ollama model for post-processing. */
  cleanupModel: string;
  /** The library drawer's width in px, a whole number from 110 to 440 (a fraction is refused by the bridge). */
  libraryWidth: number;
  /** The input device to record from, by name; '' means the Mac default. Saved and answered verbatim. */
  inputDevice: string;
  /** Close the running part after this many ms of silence while recording; 0 is off (the window offers 0, 1500, 2500, 4000). */
  silenceSplitMs: number;
  /** A hidden setting: no UI, set by editing settings.json. Keeps each part's exact WAV in the library entry. */
  keepSegments: boolean;
  /** The learned list's absolute path; send '' when it is not known yet (the saved one is kept). */
  learnedVocabulary: string;
  /** The speech model's folder, absolute; send '' when it is not known yet (the saved one is kept), and the engine answers the default `<data folder>/models`. */
  modelFolder: string;
  /** The global shortcut that starts and finishes a dictation, in Scriber's form (`Opt+Cmd+D`); the engine answers the default when the stored value cannot be used. */
  toggleShortcut: string;
  /** The global shortcut that pauses and resumes a dictation, in Scriber's form (`Opt+Cmd+P`); '' when no second shortcut is registered, and the engine answers the fallback when the stored value cannot be used. */
  pauseShortcut: string;
  /** Whether the menu bar plays the system's soft Pop once the finished transcript lands on the clipboard. */
  copySound: boolean;
  /** Whether the "Copied to the clipboard." notification shows; problems always show. On by default. */
  copyNotification: boolean;
  /** The user's saved speech model preference, as a catalog ID, or '' for Automatic. */
  speechModel: string;
  /** Whether Scriber checks for Mac app updates automatically every 24 hours; opt-in (false by default). */
  autoCheckUpdates: boolean;
  autoPaste: boolean;
}

/** Compatible wire input accepted by `settings_set`, where serde-default fields may be omitted. */
export type SettingsInput = Omit<Settings, 'speechModel' | 'autoCheckUpdates' | 'autoPaste'> & {
  speechModel?: string;
  autoCheckUpdates?: boolean;
  autoPaste?: boolean;
};

/** The input devices the microphone menu offers. */
export interface InputDevices {
  /** The Mac's default input device, by name; null when there is none. */
  defaultDevice: string | null;
  /** Every other input device's name, sorted case-insensitively. */
  others: string[];
}

/** Whether a speech model emits timed phrases or untimed text. */
export type Timing = 'timed' | 'untimed';

/** What hint inputs a speech model accepts. */
export type HintSupport = 'initialPrompt' | 'vocabulary' | 'vocabularyAndContext';

/** Short Settings comparison facts for a speech model. */
export interface TradeoffNotes {
  accuracy: string;
  sizeMemory: string;
  speed: string;
  languages: string;
  licence: string;
}

/** Static catalog entry for one speech recognition model. */
export interface SpeechModelSpec {
  id: SpeechModelId;
  name: string;
  filename: string;
  bytes: number;
  sha256: string;
  url: string;
  languages: string;
  licence: string;
  timing: Timing;
  hints: HintSupport;
  tradeoffs: TradeoffNotes;
}

/** The speech model catalog and the caller-verified installed subset. */
export interface SpeechModelsInfo {
  models: SpeechModelSpec[];
  installed: SpeechModelId[];
}

/** Release channel embedded into a configured Mac app build. */
export type UpdateChannel = 'stable' | 'preview';

/** Embedded release metadata for a configured Mac build. */
export interface UpdateConfig {
  channel: UpdateChannel;
  installedVersion: string;
  installedBuild: string;
}

/** Update phase where an error occurred. */
export type UpdateErrorKind = 'check' | 'download' | 'verify' | 'swap' | 'relaunch';

/** Reasons installing a verified update is currently blocked. */
export type UpdateBlocker =
  | 'activeRecording'
  | 'pausedSession'
  | 'transcription'
  | 'speechModelDownload'
  | 'libraryAudioEncode'
  | 'libraryTitleSummary'
  | 'speechModelLifecycle'
  | 'flushFailed';

/** Common fields carried by every configured `UpdateStatus` variant. */
export interface ConfiguredUpdateStatusBase {
  config: UpdateConfig;
  lastSuccessfulCheck: number | null;
}

/** Tagged updater status crossing the bridge (`status` discriminator). */
export type UpdateStatus =
  | { status: 'unconfigured' }
  | (ConfiguredUpdateStatusBase & { status: 'idle' })
  | (ConfiguredUpdateStatusBase & { status: 'checking' })
  | (ConfiguredUpdateStatusBase & { status: 'upToDate' })
  | (ConfiguredUpdateStatusBase & {
      status: 'available';
      version: string;
      build: string;
      releaseNotes: string | null;
    })
  | (ConfiguredUpdateStatusBase & {
      status: 'downloading';
      bytesDownloaded: number;
      bytesTotal: number | null;
    })
  | (ConfiguredUpdateStatusBase & { status: 'verifying' })
  | (ConfiguredUpdateStatusBase & { status: 'readyToRestart' })
  | (ConfiguredUpdateStatusBase & {
      status: 'blocked';
      blockers: UpdateBlocker[];
    })
  | (ConfiguredUpdateStatusBase & { status: 'installing' })
  | (ConfiguredUpdateStatusBase & {
      status: 'error';
      kind: UpdateErrorKind;
      localNetworkHintEligible: boolean;
    });

/** Metadata for a newer compatible release offered by an update check. */
export interface OfferedUpdate {
  version: string;
  build: string;
  releaseNotes: string | null;
}

/** Bridge envelope pairing tagged `UpdateStatus` with retained offer metadata. */
export interface UpdaterSnapshot {
  status: UpdateStatus;
  offer: OfferedUpdate | null;
}

/** Explicit user actions sent over `updater_act`. */
export type UpdaterAction = 'check' | 'download' | 'install';
