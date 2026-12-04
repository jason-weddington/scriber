//! Fakes for the engine's adapters. Each is `Clone` over shared state, so a
//! test keeps a copy to look at while the engine owns another.

use std::collections::VecDeque;
use std::io::{BufRead as _, BufReader, Cursor, Read, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use scriber_core::cleanup;
use scriber_core::sync::LoadOnce;
use scriber_engine::{
    Adapters, Afconvert, Captured, ClaudeChild, ClaudeLauncher, ClaudeSpawn, Cleaner, Clipboard,
    Clock, Downloader, Encoder, Engine, EngineConfig, Event, InputDevices, LevelSink, LocalTime,
    Paster, Phrase, PortError, Recorder, Snapshot, StreamRecorder, Summarizer, Transcriber,
    TrashFolder, Warmer,
};

/// How long a test waits for anything.
pub(crate) const PATIENCE: Duration = Duration::from_secs(5);

/// The recorder's split notifier.
type Notify = Arc<dyn Fn() + Send + Sync>;

/// A microphone that captures one second of loud sound per segment and
/// reports a level of 0.25 when it starts. It logs each device asked for in
/// `opened` and opens it ("Fake Mic" for the default); it lists "Fake Mic"
/// as the default and "Other Mic", or fails with `inputs_error`. It logs
/// each start's silence split in `splits`; [`FakeRecorder::close_at_silence`]
/// plays a split.
#[derive(Clone, Default)]
pub(crate) struct FakeRecorder {
    level: Arc<Mutex<Option<LevelSink>>>,
    pub(crate) starts: Arc<AtomicU32>,
    pub(crate) stops: Arc<AtomicU32>,
    pub(crate) opened: Arc<Mutex<Vec<String>>>,
    pub(crate) inputs_error: Arc<Mutex<Option<String>>>,
    pub(crate) splits: Arc<Mutex<Vec<u64>>>,
    closed: Arc<Mutex<VecDeque<Captured>>>,
    notify: Arc<Mutex<Option<Notify>>>,
}

impl FakeRecorder {
    /// The capture closes `captured` at a silence: it waits to be taken and
    /// the split notifier, if one is set, is called.
    pub(crate) fn close_at_silence(&self, captured: Captured) {
        self.closed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(captured);
        let notify = self
            .notify
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(notify) = notify {
            notify();
        }
    }
}

impl Recorder for FakeRecorder {
    fn start(&self, device: &str, split_ms: u64) -> Result<String, PortError> {
        let _before = self.starts.fetch_add(1, Ordering::SeqCst);
        self.splits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(split_ms);
        self.opened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(device.to_string());
        if let Some(level) = self
            .level
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            level(0.25);
        }
        Ok(if device.is_empty() {
            "Fake Mic".to_string()
        } else {
            device.to_string()
        })
    }

    fn inputs(&self) -> Result<InputDevices, PortError> {
        match self
            .inputs_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            Some(e) => Err(PortError(e)),
            None => Ok(InputDevices::new(
                Some("Fake Mic".to_string()),
                ["Other Mic".to_string()],
            )),
        }
    }

    fn stop(&self) -> Result<Captured, PortError> {
        let _before = self.stops.fetch_add(1, Ordering::SeqCst);
        Ok(Captured {
            samples: vec![0.5; 16_000],
            channels: 1,
            sample_rate: 16_000,
        })
    }

    fn take_closed(&self) -> Vec<Captured> {
        self.closed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    fn on_split(&self, notify: Arc<dyn Fn() + Send + Sync>) {
        *self.notify.lock().unwrap_or_else(PoisonError::into_inner) = Some(notify);
    }
}

/// One resident fake model context whose destruction can be observed and gated
/// with bounded waits.
pub(crate) struct FakeContext {
    drop_entered: Option<Arc<Mutex<Sender<()>>>>,
    drop_gate: Option<Arc<Mutex<Receiver<()>>>>,
    destructions: Arc<AtomicU32>,
}

impl Drop for FakeContext {
    fn drop(&mut self) {
        if let Some(entered) = &self.drop_entered {
            let _sent = entered
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .send(());
        }
        if let Some(gate) = &self.drop_gate {
            let _opened = gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .recv_timeout(PATIENCE);
        }
        let _prev = self.destructions.fetch_add(1, Ordering::SeqCst);
    }
}

/// A transcriber that answers from a queue ("hello world" when it is empty),
/// optionally waiting for a message on `gate` before each answer. Its model
/// is missing while `model` names a file that does not exist. Its "model"
/// is a [`LoadOnce`], so `release` and `unload` behave like the real adapter's:
/// `release` frees reversibly and `unload` closes terminally after waiting for
/// in-flight work and destruction.
#[derive(Clone, Default)]
pub(crate) struct FakeTranscriber {
    pub(crate) model: Option<PathBuf>,
    pub(crate) answers: Arc<Mutex<VecDeque<Result<String, String>>>>,
    pub(crate) gate: Option<Arc<Mutex<Receiver<()>>>>,
    pub(crate) warms: Arc<AtomicU32>,
    /// Context initializations executed by the loader.
    pub(crate) loads: Arc<AtomicU32>,
    /// Scripted load failures; `Ok(())` initializes, `Err(msg)` fails the load.
    pub(crate) load_results: Arc<Mutex<VecDeque<Result<(), String>>>>,
    pub(crate) dropped: DropFlag,
    pub(crate) once: Arc<LoadOnce<FakeContext>>,
    /// Models freed by `release`.
    pub(crate) releases: Arc<AtomicU32>,
    /// Models freed by `unload`.
    pub(crate) unloads: Arc<AtomicU32>,
    /// Contexts whose `Drop` completed.
    pub(crate) destructions: Arc<AtomicU32>,
    /// Calls to `warm`, `transcribe` or `transcribe_loaded`, refused or not.
    pub(crate) asks: Arc<AtomicU32>,
    /// Calls to `transcribe`.
    pub(crate) eager_decodes: Arc<AtomicU32>,
    /// Calls to `transcribe_loaded`.
    pub(crate) loaded_decodes: Arc<AtomicU32>,
    /// Prompts passed to `transcribe` and `transcribe_loaded`, in call order.
    pub(crate) prompts: Arc<Mutex<Vec<Option<String>>>>,
    /// Told when a transcription has the model, before its gate.
    pub(crate) entered: Option<Arc<Mutex<Sender<()>>>>,
    /// Told when the context initializer starts, before `load_gate`.
    pub(crate) load_entered: Option<Arc<Mutex<Sender<()>>>>,
    /// Waits for a message (bounded by `PATIENCE`) inside the initializer.
    pub(crate) load_gate: Option<Arc<Mutex<Receiver<()>>>>,
    /// Told when `release` starts, before `release_gate` and before residency changes.
    pub(crate) release_entered: Option<Arc<Mutex<Sender<()>>>>,
    /// Waits for a message (bounded by `PATIENCE`) inside `release` before freeing.
    pub(crate) release_gate: Option<Arc<Mutex<Receiver<()>>>>,
    /// Told when context `Drop` begins, before `drop_gate`.
    pub(crate) drop_entered: Option<Arc<Mutex<Sender<()>>>>,
    /// Waits for a message (bounded by `PATIENCE`) inside context `Drop`.
    pub(crate) drop_gate: Option<Arc<Mutex<Receiver<()>>>>,
    /// Test-local unwind probes.
    pub(crate) panic_on_load: Arc<AtomicBool>,
    pub(crate) panic_on_decode: Arc<AtomicBool>,
    pub(crate) panic_on_release: Arc<AtomicBool>,
}

impl FakeTranscriber {
    /// Answers `answers` in turn.
    pub(crate) fn answering(answers: &[Result<&str, &str>]) -> Self {
        let queue = answers
            .iter()
            .map(|a| a.map(str::to_string).map_err(str::to_string))
            .collect();
        Self {
            answers: Arc::new(Mutex::new(queue)),
            ..Self::default()
        }
    }

    /// Waits for a message on the returned sender before each answer.
    pub(crate) fn gated(self) -> (Self, Sender<()>) {
        let (tx, rx) = mpsc::channel();
        let gated = Self {
            gate: Some(Arc::new(Mutex::new(rx))),
            ..self
        };
        (gated, tx)
    }

    /// Tells the returned receiver each time a transcription has the model.
    pub(crate) fn entering(self) -> (Self, Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let entering = Self {
            entered: Some(Arc::new(Mutex::new(tx))),
            ..self
        };
        (entering, rx)
    }

    /// Gates context initialization, reporting entry on the returned receiver
    /// and continuing when a message is sent on the returned sender.
    pub(crate) fn gated_load(self) -> (Self, Receiver<()>, Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let gated = Self {
            load_entered: Some(Arc::new(Mutex::new(entered_tx))),
            load_gate: Some(Arc::new(Mutex::new(gate_rx))),
            ..self
        };
        (gated, entered_rx, gate_tx)
    }

    /// Gates `release()` before residency changes, reporting entry on the
    /// returned receiver and continuing on the returned sender.
    pub(crate) fn gated_release(self) -> (Self, Receiver<()>, Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let gated = Self {
            release_entered: Some(Arc::new(Mutex::new(entered_tx))),
            release_gate: Some(Arc::new(Mutex::new(gate_rx))),
            ..self
        };
        (gated, entered_rx, gate_tx)
    }

    /// Gates context destruction inside `Drop`, reporting entry on the
    /// returned receiver and continuing on the returned sender.
    pub(crate) fn gated_drop(self) -> (Self, Receiver<()>, Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let gated = Self {
            drop_entered: Some(Arc::new(Mutex::new(entered_tx))),
            drop_gate: Some(Arc::new(Mutex::new(gate_rx))),
            ..self
        };
        (gated, entered_rx, gate_tx)
    }

    fn init(&self) -> Result<FakeContext, PortError> {
        let _prev = self.loads.fetch_add(1, Ordering::SeqCst);
        if let Some(entered) = &self.load_entered {
            let _sent = entered
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .send(());
        }
        if let Some(gate) = &self.load_gate {
            let _opened = gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .recv_timeout(PATIENCE);
        }
        assert!(
            !self.panic_on_load.swap(false, Ordering::SeqCst),
            "test-local load unwind"
        );
        if let Some(Err(err)) = self
            .load_results
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
        {
            return Err(PortError(err));
        }
        Ok(FakeContext {
            drop_entered: self.drop_entered.clone(),
            drop_gate: self.drop_gate.clone(),
            destructions: Arc::clone(&self.destructions),
        })
    }

    fn decode(&self, samples: &[f32]) -> Result<Vec<Phrase>, PortError> {
        if let Some(entered) = &self.entered {
            let _sent = entered
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .send(());
        }
        if let Some(gate) = &self.gate {
            // A closed gate (the test ended) lets the answer through.
            let _opened = gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .recv_timeout(PATIENCE);
        }
        assert!(
            !self.panic_on_decode.swap(false, Ordering::SeqCst),
            "test-local decode unwind"
        );
        let next = self
            .answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        next.unwrap_or_else(|| Ok("hello world".to_string()))
            .map(|text| {
                vec![Phrase {
                    text,
                    start: 0,
                    end: samples.len(),
                }]
            })
            .map_err(PortError)
    }
}

impl Transcriber for FakeTranscriber {
    fn missing_model(&self) -> Option<String> {
        let path = self.model.as_ref()?;
        (!path.is_file()).then(|| path.display().to_string())
    }

    fn is_loaded(&self) -> bool {
        self.once.is_loaded()
    }

    fn warm(&self) -> Result<(), PortError> {
        let _asked = self.asks.fetch_add(1, Ordering::SeqCst);
        self.once.with(&mut || self.init(), &mut |_| {
            let _before = self.warms.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }

    fn transcribe(&self, samples: &[f32], prompt: Option<&str>) -> Result<Vec<Phrase>, PortError> {
        let _asked = self.asks.fetch_add(1, Ordering::SeqCst);
        let _eager = self.eager_decodes.fetch_add(1, Ordering::SeqCst);
        self.prompts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(prompt.map(str::to_string));
        self.once
            .with(&mut || self.init(), &mut |_| self.decode(samples))
    }

    fn transcribe_loaded(
        &self,
        samples: &[f32],
        prompt: Option<&str>,
    ) -> Result<Vec<Phrase>, PortError> {
        let _asked = self.asks.fetch_add(1, Ordering::SeqCst);
        let _loaded = self.loaded_decodes.fetch_add(1, Ordering::SeqCst);
        self.prompts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(prompt.map(str::to_string));
        self.once.with_loaded(&mut |_| self.decode(samples))
    }

    fn release(&self) -> bool {
        if let Some(entered) = &self.release_entered {
            let _sent = entered
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .send(());
        }
        if let Some(gate) = &self.release_gate {
            let _opened = gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .recv_timeout(PATIENCE);
        }
        assert!(
            !self.panic_on_release.swap(false, Ordering::SeqCst),
            "test-local release unwind"
        );
        let freed = self.once.release();
        if freed {
            let _before = self.releases.fetch_add(1, Ordering::SeqCst);
        }
        freed
    }

    fn unload(&self) -> bool {
        let freed = self.once.close();
        if freed {
            let _before = self.unloads.fetch_add(1, Ordering::SeqCst);
        }
        freed
    }
}

/// Set when any copy of it is dropped.
#[derive(Clone, Default)]
pub(crate) struct DropFlag(Arc<AtomicBool>);

impl DropFlag {
    /// Whether a copy has been dropped.
    pub(crate) fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A network that serves `body` for any URL and counts the requests,
/// optionally waiting for a message on `gate` before answering.
#[derive(Clone, Default)]
pub(crate) struct FakeDownloader {
    pub(crate) body: Vec<u8>,
    pub(crate) opens: Arc<AtomicU32>,
    pub(crate) gate: Option<Arc<Mutex<Receiver<()>>>>,
    pub(crate) panic_on_open: Arc<AtomicBool>,
}

impl FakeDownloader {
    /// Waits for a message on the returned sender before answering.
    pub(crate) fn gated(self) -> (Self, Sender<()>) {
        let (tx, rx) = mpsc::channel();
        let gated = Self {
            gate: Some(Arc::new(Mutex::new(rx))),
            ..self
        };
        (gated, tx)
    }
}

impl Downloader for FakeDownloader {
    fn open(&self, _url: &str) -> Result<Box<dyn Read>, PortError> {
        let _before = self.opens.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.gate {
            // A closed gate (the test ended) lets the answer through.
            let _opened = gate.lock().unwrap_or_else(PoisonError::into_inner).recv();
        }
        assert!(
            !self.panic_on_open.swap(false, Ordering::SeqCst),
            "test-local download unwind"
        );
        Ok(Box::new(Cursor::new(self.body.clone())))
    }
}

/// A clock that always reads 2026-10-26 14:03:09.
#[derive(Clone, Default)]
pub(crate) struct FakeClock;

impl Clock for FakeClock {
    fn now(&self) -> LocalTime {
        LocalTime {
            year: 2026,
            month: 10,
            day: 26,
            hour: 14,
            minute: 3,
            second: 9,
        }
    }
}

/// An encoder that counts its calls and writes nothing (so a decode leaves
/// no WAV to read).
#[derive(Clone, Default)]
pub(crate) struct FakeEncoder {
    pub(crate) calls: Arc<AtomicU32>,
    pub(crate) decodes: Arc<AtomicU32>,
}

impl Encoder for FakeEncoder {
    fn to_m4a(&self, _wav: &str, _m4a: &str) -> Result<(), PortError> {
        let _before = self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn to_wav(&self, _m4a: &str, _wav: &str) -> Result<(), PortError> {
        let _before = self.decodes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// A summarizer that answers "A dictated note.", optionally waiting for a
/// message on `gate` first.
#[derive(Clone, Default)]
pub(crate) struct FakeSummarizer {
    pub(crate) gate: Option<Arc<Mutex<Receiver<()>>>>,
    /// The model each call named.
    pub(crate) models: Arc<Mutex<Vec<String>>>,
}

impl FakeSummarizer {
    /// Waits for a message on the returned sender before each answer.
    pub(crate) fn gated() -> (Self, Sender<()>) {
        let (tx, rx) = mpsc::channel();
        let gated = Self {
            gate: Some(Arc::new(Mutex::new(rx))),
            models: Arc::default(),
        };
        (gated, tx)
    }
}

impl Summarizer for FakeSummarizer {
    fn summarize(&self, model: &str, _transcript: &str) -> Result<String, PortError> {
        self.models
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(model.to_string());
        if let Some(gate) = &self.gate {
            // A closed gate (the test ended) lets the answer through.
            let _opened = gate.lock().unwrap_or_else(PoisonError::into_inner).recv();
        }
        Ok("A dictated note.".to_string())
    }
}

/// A cleanup model that answers `reply` (an empty reply unless set), counts
/// its calls and keeps every request it was given.
#[derive(Clone)]
pub(crate) struct FakeCleaner {
    pub(crate) reply: Arc<Mutex<Result<String, String>>>,
    pub(crate) calls: Arc<AtomicUsize>,
    /// The model each call named.
    pub(crate) models: Arc<Mutex<Vec<String>>>,
    /// The request of each call, in order.
    pub(crate) requests: Arc<Mutex<Vec<String>>>,
    pub(crate) panic_on_clean: Arc<AtomicBool>,
}

impl Default for FakeCleaner {
    fn default() -> Self {
        Self {
            reply: Arc::new(Mutex::new(Ok(String::new()))),
            calls: Arc::default(),
            models: Arc::default(),
            requests: Arc::default(),
            panic_on_clean: Arc::default(),
        }
    }
}

impl Cleaner for FakeCleaner {
    fn clean(
        &self,
        model: &str,
        _system: &str,
        request: &str,
    ) -> Result<cleanup::Reply, PortError> {
        self.models
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(model.to_string());
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.to_string());
        let _before = self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(
            !self.panic_on_clean.swap(false, Ordering::SeqCst),
            "test-local cleaner unwind"
        );
        self.reply
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .map(|answer| {
                if answer.starts_with('{')
                    && let Ok(reply) = serde_json::from_str::<cleanup::Reply>(&answer)
                {
                    return reply;
                }
                cleanup::Reply::new(answer)
            })
            .map_err(PortError)
    }

    /// Answers the same reply as `clean`, as text, recording the transcript
    /// among the requests.
    fn notes(&self, model: &str, _system: &str, transcript: &str) -> Result<String, PortError> {
        self.models
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(model.to_string());
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(transcript.to_string());
        let _before = self.calls.fetch_add(1, Ordering::SeqCst);
        self.reply
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .map_err(PortError)
    }
}

/// A warmer that records each call on entry, as `("warm", model)` or
/// `("release", model)`, fails both while `fail` is set, and optionally waits
/// for a message on a gate before answering.
#[derive(Clone, Default)]
pub(crate) struct FakeWarmer {
    pub(crate) calls: Arc<Mutex<Vec<(String, String)>>>,
    pub(crate) fail: Arc<AtomicBool>,
    pub(crate) warm_gate: Option<Arc<Mutex<Receiver<()>>>>,
    pub(crate) release_gate: Option<Arc<Mutex<Receiver<()>>>>,
}

impl FakeWarmer {
    /// Each warm waits for a message on the returned sender.
    pub(crate) fn gated_warm(self) -> (Self, Sender<()>) {
        let (tx, rx) = mpsc::channel();
        let gated = Self {
            warm_gate: Some(Arc::new(Mutex::new(rx))),
            ..self
        };
        (gated, tx)
    }

    /// Each release waits for a message on the returned sender.
    pub(crate) fn gated_release(self) -> (Self, Sender<()>) {
        let (tx, rx) = mpsc::channel();
        let gated = Self {
            release_gate: Some(Arc::new(Mutex::new(rx))),
            ..self
        };
        (gated, tx)
    }

    /// A copy of the calls so far.
    pub(crate) fn seen(&self) -> Vec<(String, String)> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn call(
        &self,
        kind: &str,
        model: &str,
        gate: Option<&Arc<Mutex<Receiver<()>>>>,
    ) -> Result<(), PortError> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((kind.to_string(), model.to_string()));
        if let Some(gate) = gate {
            // A closed gate (the test ended) lets the answer through.
            let _opened = gate.lock().unwrap_or_else(PoisonError::into_inner).recv();
        }
        if self.fail.load(Ordering::SeqCst) {
            Err(PortError("refused".to_string()))
        } else {
            Ok(())
        }
    }
}

impl Warmer for FakeWarmer {
    fn warm(&self, model: &str) -> Result<(), PortError> {
        self.call("warm", model, self.warm_gate.as_ref())
    }

    fn release(&self, model: &str) -> Result<(), PortError> {
        self.call("release", model, self.release_gate.as_ref())
    }
}

/// A clipboard that keeps every write.
#[derive(Clone, Default)]
pub(crate) struct RecordingClipboard {
    pub(crate) writes: Arc<Mutex<Vec<String>>>,
}

impl Clipboard for RecordingClipboard {
    fn write(&self, text: &str) -> Result<(), PortError> {
        self.writes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(text.to_string());
        Ok(())
    }
}

/// A stand-in for the paste keystroke: macOS allows it when `allowed` is
/// set (and a request grants it when `grant` is), Scriber is frontmost when
/// `frontmost` is, a paste fails when `fail` is; every request is counted
/// and every paste kept with the moment it came.
#[derive(Clone, Default)]
pub(crate) struct FakePaster {
    pub(crate) allowed: Arc<AtomicBool>,
    pub(crate) grant: Arc<AtomicBool>,
    pub(crate) frontmost: Arc<AtomicBool>,
    pub(crate) fail: Arc<AtomicBool>,
    pub(crate) requests: Arc<AtomicUsize>,
    pub(crate) pastes: Arc<Mutex<Vec<Instant>>>,
}

impl FakePaster {
    /// A paster macOS allows.
    pub(crate) fn allowed() -> Self {
        let paster = Self::default();
        paster.allowed.store(true, Ordering::SeqCst);
        paster
    }

    /// The moments of the pastes so far.
    pub(crate) fn pasted(&self) -> Vec<Instant> {
        self.pastes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Paster for FakePaster {
    fn allowed(&self) -> bool {
        self.allowed.load(Ordering::SeqCst)
    }

    fn request(&self) -> bool {
        let _before = self.requests.fetch_add(1, Ordering::SeqCst);
        if self.grant.load(Ordering::SeqCst) {
            self.allowed.store(true, Ordering::SeqCst);
        }
        self.allowed.load(Ordering::SeqCst)
    }

    fn scriber_frontmost(&self) -> bool {
        self.frontmost.load(Ordering::SeqCst)
    }

    fn paste(&self) -> Result<(), PortError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(PortError("the keystroke was refused".to_string()));
        }
        self.pastes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Instant::now());
        Ok(())
    }
}

/// A stand-in for the `claude` CLI: every launch is logged in `spawns`,
/// each line written to it in `turns`, and each turn is answered with a
/// stream-json `result` event carrying `reply`. Each kill of a live
/// process is counted in `kills`.
#[derive(Clone)]
pub(crate) struct FakeClaude {
    pub(crate) spawns: Arc<Mutex<Vec<ClaudeSpawn>>>,
    pub(crate) turns: Arc<Mutex<Vec<String>>>,
    pub(crate) kills: Arc<AtomicUsize>,
    pub(crate) reply: Arc<Mutex<String>>,
}

impl Default for FakeClaude {
    fn default() -> Self {
        Self {
            spawns: Arc::default(),
            turns: Arc::default(),
            kills: Arc::default(),
            reply: Arc::new(Mutex::new(
                r#"{"replacements":[],"learned":[],"transcript":"Zed world"}"#.to_string(),
            )),
        }
    }
}

impl FakeClaude {
    /// The launches so far.
    pub(crate) fn spawns(&self) -> Vec<ClaudeSpawn> {
        self.spawns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The kills of a live process so far.
    pub(crate) fn kills(&self) -> usize {
        self.kills.load(Ordering::SeqCst)
    }
}

/// The fake CLI's output: blocks until a line or the end.
struct ClaudeOut {
    rx: Receiver<Vec<u8>>,
    buf: Cursor<Vec<u8>>,
}

impl Read for ClaudeOut {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let n = self.buf.read(out)?;
        if n > 0 {
            return Ok(n);
        }
        match self.rx.recv() {
            Ok(bytes) => {
                self.buf = Cursor::new(bytes);
                self.buf.read(out)
            }
            Err(_) => Ok(0),
        }
    }
}

/// The fake CLI's input: answers each line with the reply.
struct ClaudeIn {
    fake: FakeClaude,
    out: Arc<Mutex<Option<Sender<Vec<u8>>>>>,
}

impl std::io::Write for ClaudeIn {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.fake
            .turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(String::from_utf8_lossy(buf).into_owned());
        let reply = self
            .fake
            .reply
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let event = serde_json::json!({
            "type": "result", "subtype": "success", "is_error": false, "result": reply,
        });
        if let Some(tx) = &*self.out.lock().unwrap_or_else(PoisonError::into_inner) {
            let _sent = tx.send(format!("{event}\n").into_bytes());
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl ClaudeLauncher for FakeClaude {
    fn launch(&self, spawn: &ClaudeSpawn) -> Result<ClaudeChild, PortError> {
        self.spawns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(spawn.clone());
        let (tx, rx) = mpsc::channel();
        let out = Arc::new(Mutex::new(Some(tx)));
        let (killed, kills) = (Arc::clone(&out), Arc::clone(&self.kills));
        Ok(ClaudeChild {
            stdin: Box::new(ClaudeIn {
                fake: self.clone(),
                out,
            }),
            stdout: Box::new(ClaudeOut {
                rx,
                buf: Cursor::new(Vec::new()),
            }),
            kill: Arc::new(move || {
                let live = killed.lock().unwrap_or_else(PoisonError::into_inner).take();
                if live.is_some() {
                    let _before = kills.fetch_add(1, Ordering::SeqCst);
                }
            }),
        })
    }
}

/// Every fake, and the engine's events.
#[derive(Default)]
pub(crate) struct Fakes {
    pub(crate) recorder: FakeRecorder,
    pub(crate) transcriber: FakeTranscriber,
    pub(crate) downloader: FakeDownloader,
    pub(crate) encoder: FakeEncoder,
    pub(crate) summarizer: FakeSummarizer,
    pub(crate) cleaner: FakeCleaner,
    pub(crate) warmer: FakeWarmer,
    /// Makes the Trash refuse every folder ([`broken_trash`]).
    pub(crate) trash_broken: bool,
    /// The paste keystroke's stand-in.
    pub(crate) paster: FakePaster,
    /// The `claude` CLI's stand-in.
    pub(crate) claude: FakeClaude,
    /// The real `afconvert` adapter over this binary (a stub script) in
    /// place of the fake encoder.
    pub(crate) afconvert: Option<PathBuf>,
    /// The system audio, a meeting's second track; `None` refuses meetings.
    pub(crate) system: Option<FakeRecorder>,
}

impl Fakes {
    /// Fakes whose transcriber is `transcriber`.
    pub(crate) fn with(transcriber: FakeTranscriber) -> Self {
        Self {
            transcriber,
            ..Self::default()
        }
    }

    /// An engine over clones of the fakes, and its events.
    pub(crate) fn open(&self, config: EngineConfig) -> (Engine, Receiver<Event>) {
        let recorder = self.recorder.clone();
        self.open_over(config, move |level| {
            *recorder
                .level
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(level);
            Box::new(recorder)
        })
    }

    /// [`Self::open`] with `stream` as the recorder, given the level sink.
    pub(crate) fn open_with_stream(
        &self,
        config: EngineConfig,
        stream: StreamRecorder,
    ) -> (Engine, Receiver<Event>) {
        self.open_over(config, move |level| {
            stream.with_level(level);
            Box::new(stream)
        })
    }

    /// The one body of both openers: the fakes, with the recorder `recorder`
    /// builds from the level sink.
    fn open_over(
        &self,
        config: EngineConfig,
        recorder: impl FnOnce(LevelSink) -> Box<dyn Recorder + Send + Sync> + 'static,
    ) -> (Engine, Receiver<Event>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let (transcriber, downloader) = (self.transcriber.clone(), self.downloader.clone());
        let (encoder, summarizer, cleaner) = (
            self.encoder.clone(),
            self.summarizer.clone(),
            self.cleaner.clone(),
        );
        let warmer = self.warmer.clone();
        let paster = self.paster.clone();
        let claude = self.claude.clone();
        let system = self.system.clone();
        let encoder: Box<dyn Encoder + Send + Sync> = match &self.afconvert {
            Some(binary) => Box::new(Afconvert::new(binary.clone(), config.data_dir.clone())),
            None => Box::new(encoder),
        };
        let trash: TrashFolder = if self.trash_broken {
            broken_trash
        } else {
            test_trash
        };
        let engine = Engine::with_adapters(
            config,
            move |level| Adapters {
                recorder: recorder(level),
                transcriber: Box::new(transcriber),
                downloader: Box::new(downloader),
                clock: Box::new(FakeClock),
                encoder,
                summarizer: Box::new(summarizer),
                cleaner: Box::new(cleaner),
                warmer: Arc::new(warmer),
                trash,
                paster: Arc::new(paster),
                claude: Arc::new(claude),
                system_audio: system.map(|r| -> Box<dyn Recorder + Send + Sync> { Box::new(r) }),
            },
            events(tx),
        );
        (engine, rx)
    }
}

/// A stand-in for the user's Trash: moves `path` into `Trash/` in the
/// data folder (beside the `library` folder that holds it), so a test sees
/// what was trashed and the real Trash is never touched.
pub(crate) fn test_trash(path: &Path) -> Result<(), PortError> {
    let fail = |e: &dyn std::fmt::Display| PortError(e.to_string());
    let (Some(name), Some(root)) = (path.file_name(), path.parent().and_then(Path::parent)) else {
        return Err(PortError("not in a folder".to_string()));
    };
    std::fs::create_dir_all(root.join("Trash")).map_err(|e| fail(&e))?;
    std::fs::rename(path, root.join("Trash").join(name)).map_err(|e| fail(&e))
}

/// A Trash that refuses every folder.
pub(crate) fn broken_trash(_path: &Path) -> Result<(), PortError> {
    Err(PortError("the Trash is unavailable".to_string()))
}

/// An events callback that forwards to `tx`.
pub(crate) fn events(tx: Mutex<Sender<Event>>) -> Arc<dyn Fn(Event) + Send + Sync> {
    Arc::new(move |e| {
        let _sent = tx.lock().unwrap_or_else(PoisonError::into_inner).send(e);
    })
}

/// The first snapshot from `rx` that `want` accepts, within [`PATIENCE`].
pub(crate) fn until(
    rx: &Receiver<Event>,
    want: impl Fn(&Snapshot) -> bool,
) -> Result<Snapshot, RecvTimeoutError> {
    let started = Instant::now();
    loop {
        match rx.recv_timeout(PATIENCE.saturating_sub(started.elapsed()))? {
            Event::State(s) if want(&s) => return Ok(s),
            Event::State(_) | Event::Level(_) | Event::OthersLevel(_) => {}
        }
    }
}

/// A server at the returned URL that answers one request with the raw HTTP
/// `response`, after reading the request's head.
#[cfg(test)]
pub(crate) fn serve_once(response: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let _server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
            line.clear();
        }
        let _written = reader.get_mut().write_all(response.as_bytes());
    });
    format!("http://127.0.0.1:{port}")
}

/// A URL where nothing listens.
#[cfg(test)]
pub(crate) fn closed_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}
