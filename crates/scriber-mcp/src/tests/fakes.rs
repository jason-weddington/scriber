//! Adapter fakes, a test harness that opens a real `Engine` over them (with a
//! `StreamRecorder` standing in for the microphone), and in-memory streams.

use std::collections::VecDeque;
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use scriber_core::cleanup;
use scriber_core::sync::LoadOnce;
use scriber_engine::{
    Adapters, ClaudeSource, Cleaner, Clock, Downloader, Encoder, Engine, EngineConfig,
    LexiconSource, LocalTime, ModelSource, NoLauncher, NoPaster, Phrase, PortError, StreamRecorder,
    Summarizer, Transcriber, Warmer,
};
use tempfile::TempDir;

use crate::dictate::{Events, Opener};
use crate::paths::Paths;
use crate::tools::Tools;

/// Locks `m`, ignoring poison.
pub(crate) fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A transcriber answering queued texts (then `"hello from the mic"`),
/// recording each prompt; the model is missing while `model` is set and not a
/// file.
#[derive(Clone, Default)]
pub(crate) struct FakeTranscriber {
    pub(crate) model: Option<PathBuf>,
    pub(crate) answers: Arc<Mutex<VecDeque<Result<String, String>>>>,
    pub(crate) prompts: Arc<Mutex<Vec<Option<String>>>>,
    pub(crate) once: Arc<LoadOnce<()>>,
}

/// What [`FakeTranscriber`] answers when nothing is queued.
pub(crate) const HEARD: &str = "hello from the mic";

impl FakeTranscriber {
    pub(crate) fn answer(&self, answer: Result<&str, &str>) {
        locked(&self.answers).push_back(answer.map(str::to_string).map_err(str::to_string));
    }

    fn decode(&self, samples: &[f32], prompt: Option<&str>) -> Result<Vec<Phrase>, PortError> {
        locked(&self.prompts).push(prompt.map(str::to_string));
        let next = locked(&self.answers).pop_front();
        next.unwrap_or_else(|| Ok(HEARD.to_string()))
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
        self.once.with(&mut || Ok(()), &mut |()| Ok(()))
    }

    fn transcribe(&self, samples: &[f32], prompt: Option<&str>) -> Result<Vec<Phrase>, PortError> {
        self.once
            .with(&mut || Ok(()), &mut |()| self.decode(samples, prompt))
    }

    fn transcribe_loaded(
        &self,
        samples: &[f32],
        prompt: Option<&str>,
    ) -> Result<Vec<Phrase>, PortError> {
        self.once
            .with_loaded(&mut |()| self.decode(samples, prompt))
    }

    fn release(&self) -> bool {
        self.once.release()
    }

    fn unload(&self) -> bool {
        self.once.close()
    }
}

/// A downloader serving a body too short to verify, counting its opens.
#[derive(Clone, Default)]
pub(crate) struct FakeDownloader {
    pub(crate) opens: Arc<AtomicU32>,
}

impl Downloader for FakeDownloader {
    fn open(&self, _url: &str) -> Result<Box<dyn Read>, PortError> {
        let _prev = self.opens.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Cursor::new(b"not a model".to_vec())))
    }
}

struct FakeClock;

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

struct FakeEncoder;

impl Encoder for FakeEncoder {
    fn to_m4a(&self, _wav: &str, _m4a: &str) -> Result<(), PortError> {
        Ok(())
    }

    fn to_wav(&self, _m4a: &str, _wav: &str) -> Result<(), PortError> {
        Ok(())
    }
}

struct FakeSummarizer;

impl Summarizer for FakeSummarizer {
    fn summarize(&self, _model: &str, _transcript: &str) -> Result<String, PortError> {
        Ok("A summary.".to_string())
    }
}

/// What [`FakeCleaner`] answers.
pub(crate) const CLEANED: &str = "Hello from the mic.";

/// A cleaner recording each request and answering [`CLEANED`].
#[derive(Clone, Default)]
pub(crate) struct FakeCleaner {
    pub(crate) requests: Arc<Mutex<Vec<String>>>,
}

impl Cleaner for FakeCleaner {
    fn clean(
        &self,
        _model: &str,
        system: &str,
        request: &str,
    ) -> Result<cleanup::Reply, PortError> {
        locked(&self.requests).push(format!("{system}\n{request}"));
        Ok(cleanup::Reply::new(CLEANED))
    }

    fn notes(&self, _model: &str, _system: &str, _transcript: &str) -> Result<String, PortError> {
        Ok("## Notes\n".to_string())
    }
}

struct FakeWarmer;

impl Warmer for FakeWarmer {
    fn warm(&self, _model: &str) -> Result<(), PortError> {
        Ok(())
    }

    fn release(&self, _model: &str) -> Result<(), PortError> {
        Ok(())
    }
}

/// The library is off, so nothing is ever trashed.
fn no_trash(_path: &Path) -> Result<(), PortError> {
    Err(PortError("no trash in tests".to_string()))
}

/// What the opener was given and made, for a test to inspect.
pub(crate) struct Opened {
    pub(crate) data_dir: PathBuf,
    pub(crate) model: ModelSource,
    pub(crate) library: bool,
    pub(crate) library_summaries: bool,
    pub(crate) claude: ClaudeSource,
    pub(crate) engine: Engine,
    pub(crate) events: Events,
}

/// Runs on the engine before the opener returns it.
pub(crate) type Prepare = Arc<dyn Fn(&Engine) + Send + Sync>;

/// Two data folders in a temporary home, fakes, and a record of every open.
pub(crate) struct Harness {
    pub(crate) home: TempDir,
    pub(crate) paths: Paths,
    pub(crate) recorder: StreamRecorder,
    pub(crate) transcriber: FakeTranscriber,
    pub(crate) downloader: FakeDownloader,
    pub(crate) cleaner: FakeCleaner,
    pub(crate) opened: Arc<Mutex<Vec<Opened>>>,
    pub(crate) prepare: Option<Prepare>,
}

impl Harness {
    /// A harness whose app folder has a model file, so the engine is opened
    /// with it as a local model.
    pub(crate) fn new() -> Self {
        let harness = Self::without_model();
        let model = harness.paths.app_model();
        std::fs::create_dir_all(model.parent().unwrap()).unwrap();
        std::fs::write(&model, b"model").unwrap();
        harness
    }

    /// A harness with no model anywhere.
    pub(crate) fn without_model() -> Self {
        let home = TempDir::new().unwrap();
        let paths = Paths::under_home(home.path());
        Self {
            home,
            paths,
            recorder: StreamRecorder::new(),
            transcriber: FakeTranscriber::default(),
            downloader: FakeDownloader::default(),
            cleaner: FakeCleaner::default(),
            opened: Arc::new(Mutex::new(Vec::new())),
            prepare: None,
        }
    }

    /// The opener: `Engine::with_adapters` over the fakes, recorded in
    /// [`Self::opened`].
    pub(crate) fn opener(&self) -> Opener {
        let recorder = self.recorder.clone();
        let transcriber = self.transcriber.clone();
        let downloader = self.downloader.clone();
        let cleaner = self.cleaner.clone();
        let opened = Arc::clone(&self.opened);
        let prepare = self.prepare.clone();
        Box::new(move |config: EngineConfig, events: Events| {
            let data_dir = config.data_dir.clone();
            let model = config.model.clone();
            let library = config.library;
            let library_summaries = config.library_summaries;
            let claude = config.claude.clone();
            let config = EngineConfig {
                lexicon: LexiconSource::None,
                ..config
            };
            let recorder = recorder.clone();
            let transcriber = transcriber.clone();
            let downloader = downloader.clone();
            let cleaner = cleaner.clone();
            let engine = Engine::with_adapters(
                config,
                move |level| {
                    recorder.with_level(level);
                    Adapters {
                        recorder: Box::new(recorder),
                        transcriber: Box::new(transcriber),
                        downloader: Box::new(downloader),
                        clock: Box::new(FakeClock),
                        encoder: Box::new(FakeEncoder),
                        summarizer: Box::new(FakeSummarizer),
                        cleaner: Box::new(cleaner),
                        warmer: Arc::new(FakeWarmer),
                        trash: no_trash,
                        paster: Arc::new(NoPaster),
                        claude: Arc::new(NoLauncher),
                        system_audio: None,
                    }
                },
                Arc::clone(&events),
            );
            if let Some(prepare) = &prepare {
                prepare(&engine);
            }
            locked(&opened).push(Opened {
                data_dir,
                model,
                library,
                library_summaries,
                claude,
                engine: engine.clone(),
                events,
            });
            engine
        })
    }

    /// The tools over this harness.
    pub(crate) fn tools(&self) -> Tools {
        Tools::new(self.paths.clone(), self.opener())
    }

    /// The engine opened last.
    pub(crate) fn engine(&self) -> Engine {
        locked(&self.opened).last().unwrap().engine.clone()
    }

    /// How many engines were opened.
    pub(crate) fn opens(&self) -> usize {
        locked(&self.opened).len()
    }
}

/// One 50 ms window of loud sound or of silence.
#[expect(
    clippy::cast_precision_loss,
    clippy::as_conversions,
    reason = "a synthetic test tone"
)]
pub(crate) fn window(loud: bool) -> Vec<f32> {
    (0..800)
        .map(|i| {
            if loud {
                0.5 * (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / 16_000.0).sin()
            } else {
                0.0
            }
        })
        .collect()
}

/// A voice at the microphone: once recording starts, `loud` loud windows,
/// then silence, until stopped.
pub(crate) struct Voice {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Voice {
    pub(crate) fn speak(recorder: &StreamRecorder, loud: u64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let recorder = recorder.clone();
        let stopping = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let mut said = 0u64;
            while !stopping.load(Ordering::SeqCst) {
                let before = recorder.dropped_samples();
                recorder.push(&window(said < loud));
                if recorder.dropped_samples() == before {
                    said = said.saturating_add(1);
                }
                thread::sleep(Duration::from_millis(10));
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

/// A writer into a shared buffer that remembers how much had been written
/// at the last flush, and can be told to fail.
#[derive(Clone, Default)]
pub(crate) struct Output {
    pub(crate) bytes: Arc<Mutex<Vec<u8>>>,
    pub(crate) flushed: Arc<Mutex<usize>>,
    pub(crate) broken: bool,
}

impl Output {
    pub(crate) fn text(&self) -> String {
        String::from_utf8(locked(&self.bytes).clone()).unwrap()
    }
}

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.broken {
            return Err(io::Error::other("broken pipe"));
        }
        locked(&self.bytes).extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        *locked(&self.flushed) = locked(&self.bytes).len();
        Ok(())
    }
}

/// A reader that fails.
pub(crate) struct Broken;

impl Read for Broken {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("stdin failed"))
    }
}
