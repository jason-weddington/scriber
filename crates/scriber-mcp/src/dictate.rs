//! `dictate`: record from the microphone until the user stops talking, then
//! answer the transcript.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use scriber_engine::{AppTerm, CleanupBackend, Engine, EngineConfig, Event, Phase, Settings};

use crate::paths::Paths;
use crate::tools::ToolResult;

/// Silence after speech that ends a dictation by default, in milliseconds.
pub(crate) const DEFAULT_SILENCE_MS: u64 = 2500;
/// The shortest `silence_ms`.
pub(crate) const MIN_SILENCE_MS: u64 = 1000;
/// The longest `silence_ms`.
pub(crate) const MAX_SILENCE_MS: u64 = 10_000;
/// The longest a dictation records by default, in seconds.
pub(crate) const DEFAULT_MAX_SECONDS: u64 = 120;
/// The smallest `max_seconds`.
pub(crate) const MIN_MAX_SECONDS: u64 = 1;
/// The largest `max_seconds`.
pub(crate) const MAX_MAX_SECONDS: u64 = 600;

/// The input level (0 to 1, see `scriber_core::level`) from which a reading
/// counts as speech: about -45 dBFS, above a quiet room (about -52) and below
/// laptop-microphone speech (0.24 to 0.41).
pub(crate) const SPEECH_LEVEL: f64 = 0.15;

/// How long the transcription (and cleanup, when asked) may take after the
/// recording stops.
pub(crate) const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(300);

/// What `dictate` says while the speech model is not on disk.
pub(crate) const MODEL_MISSING: &str = "The speech model is not downloaded yet. Open the Scriber app once, or run scripts/fetch-model.sh.";

/// Added to [`MODEL_MISSING`] when this server can download it itself.
pub(crate) const DOWNLOADING: &str = " Scriber is also downloading it (about 1.6 GB) into its own folder; try again in a few minutes.";

/// What `dictate` says when the recording cannot start.
pub(crate) const MICROPHONE_HINT: &str = "If macOS asked for microphone access, allow it for your terminal app (System Settings > Privacy & Security > Microphone), then try again.";

/// What `dictate` says when nothing was transcribed.
pub(crate) const NO_SPEECH: &str =
    "No speech was heard. Check that the right microphone is chosen and not muted, then try again.";

/// Added to the transcript when the recording hit `max_seconds`.
pub(crate) const HIT_LIMIT: &str =
    "\n\n[Scriber stopped at the max_seconds limit; the user may not have finished.]";

/// The engine's events callback.
pub(crate) type Events = Arc<dyn Fn(Event) + Send + Sync>;

/// Opens the engine: [`Engine::open`] for the real microphone and Whisper,
/// `Engine::with_adapters` over fakes in tests.
pub(crate) type Opener = Box<dyn FnMut(EngineConfig, Events) -> Engine>;

/// One `dictate` call's arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Request {
    /// Silence after speech that ends the recording.
    pub(crate) silence: Duration,
    /// The longest the recording runs.
    pub(crate) max: Duration,
    /// Recent conversation text for the cleanup glossary.
    pub(crate) context: Option<String>,
    /// Words to spell exactly so.
    pub(crate) terms: Vec<String>,
    /// Whether the local cleanup model tidies the transcript.
    pub(crate) cleanup: bool,
}

/// Why a recording stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    /// Enough silence followed speech.
    Silence,
    /// The time limit, or the level stream ended.
    Limit,
}

/// Waits on `levels` until `silence` has passed since the last reading at or
/// above [`SPEECH_LEVEL`] (once there has been one), or `max` has passed in
/// all.
pub(crate) fn listen(levels: &Receiver<f64>, silence: Duration, max: Duration) -> Stop {
    let start = Instant::now();
    let mut heard: Option<Instant> = None;
    loop {
        let now = Instant::now();
        let left = max.saturating_sub(now.saturating_duration_since(start));
        if left.is_zero() {
            return Stop::Limit;
        }
        let quiet = heard.map(|at| silence.saturating_sub(now.saturating_duration_since(at)));
        if quiet.is_some_and(|q| q.is_zero()) {
            return Stop::Silence;
        }
        match levels.recv_timeout(quiet.map_or(left, |q| q.min(left))) {
            Ok(level) => {
                if level >= SPEECH_LEVEL {
                    heard = Some(Instant::now());
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Stop::Limit,
        }
    }
}

/// An opened engine and the input levels it reports.
struct Open {
    /// The engine.
    engine: Engine,
    /// [`Event::Level`] readings, from the audio thread.
    levels: Receiver<f64>,
}

/// The dictation engine, opened on first use and kept for the session.
pub(crate) struct Dictator {
    /// Where the engine's data folder and model are.
    paths: Paths,
    /// How to open it.
    opener: Opener,
    /// It, once opened.
    open: Option<Open>,
}

impl Dictator {
    /// A dictator that opens its engine with `opener` when first asked.
    pub(crate) fn new(paths: Paths, opener: Opener) -> Self {
        Self {
            paths,
            opener,
            open: None,
        }
    }

    /// The engine, opened now if it is not yet.
    fn open(&mut self) -> &Open {
        let Self {
            paths,
            opener,
            open,
        } = self;
        open.get_or_insert_with(|| {
            let (tx, levels) = mpsc::channel();
            let tx = Mutex::new(tx);
            let events: Events = Arc::new(move |event| {
                if let Event::Level(level) = event {
                    let _sent = tx.lock().map(|tx| tx.send(level));
                }
            });
            Open {
                engine: opener(paths.engine_config(), events),
                levels,
            }
        })
    }

    /// Records until the user stops talking and answers the transcript.
    pub(crate) fn dictate(&mut self, request: &Request) -> ToolResult {
        let open = self.open();
        let engine = &open.engine;
        let status = engine.model_status();
        if !status.is_installed() {
            if status.can_download {
                // Starts it again after a failed download; refused while one runs.
                let _retry = engine.download_model();
                return ToolResult::error(format!("{MODEL_MISSING}{DOWNLOADING}"));
            }
            return ToolResult::error(MODEL_MISSING);
        }
        engine.set_terms(
            request
                .terms
                .iter()
                .map(|term| AppTerm {
                    term: term.clone(),
                    spoken: None,
                })
                .collect(),
        );
        engine.set_context(request.context.iter().cloned().collect());
        let settings = Settings {
            cleanup: request.cleanup,
            cleanup_backend: CleanupBackend::Ollama,
            ..engine.settings()
        };
        if let Err(e) = engine.set_settings(settings) {
            return ToolResult::error(format!("Could not set up the dictation: {e}"));
        }
        // A session left failed (by a crash, say) would refuse Record.
        if engine.state().phase == Phase::Failed {
            let _discarded = engine.discard();
        }
        while open.levels.try_recv().is_ok() {}
        if let Err(e) = engine.record() {
            return ToolResult::error(format!("Could not start recording: {e} {MICROPHONE_HINT}"));
        }
        let stop = listen(&open.levels, request.silence, request.max);
        match engine.stop_and_wait(TRANSCRIBE_TIMEOUT) {
            Ok(text) if text.trim().is_empty() => ToolResult::error(NO_SPEECH),
            Ok(text) => ToolResult::ok(match stop {
                Stop::Silence => text,
                Stop::Limit => format!("{text}{HIT_LIMIT}"),
            }),
            Err(e) => ToolResult::error(format!("The transcription failed: {e}")),
        }
    }

    /// Shuts the engine down if it was opened: whisper.cpp's Metal context
    /// aborts the process at exit otherwise.
    pub(crate) fn shutdown(&mut self) {
        if let Some(open) = self.open.take() {
            let _report = open.engine.shutdown();
        }
    }
}
