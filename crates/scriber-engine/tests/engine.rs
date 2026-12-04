//! The engine over fake adapters: sessions, waiting, the model's download,
//! recovery and the threading around them. No microphone, model or network.

mod common;

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    use scriber_core::dictation::{DOWNLOADING, download_failed, model_missing};
    use scriber_core::ports::Lexicon as _;
    use scriber_engine::{
        Action, Clipboard, DEFAULT_OLLAMA_URL, DEFAULT_SUMMARY_MODEL, DictationError, Download,
        Engine, EngineConfig, EngineError, Event, InputDevices, LexiconSource, LibraryEntry,
        ModelLifecycle, ModelSource, ModelStatus, OLLAMA_CLOUD_PREFIX, OLLAMA_CLOUD_URL,
        OllamaCloudConfig, Phase, PortError, Recorder, Settings, ShutdownReport, Source,
        StreamRecorder, VocabularyOrder, WordList, level_sink,
    };
    use sha2::{Digest as _, Sha256};
    use tempfile::TempDir;

    use serde_json::{Value, json};

    use crate::common::{
        FakeCleaner, FakeDownloader, FakeSummarizer, FakeTranscriber, FakeWarmer, Fakes, PATIENCE,
        RecordingClipboard, closed_url, events, serve_once, until,
    };

    /// The SHA-256 of b"abcd".
    const ABCD: &str = "88d4266fd4e6338d13b845fcf289579d209c897823b9217da3e161936f031589";

    fn config(dir: &TempDir) -> EngineConfig {
        // Most engine tests disable the lexicon to stay fast and deterministic;
        // the lexicon tests exercise Bundled, File and None explicitly.
        EngineConfig {
            lexicon: LexiconSource::None,
            ..EngineConfig::new(dir.path())
        }
    }

    fn write(dir: &TempDir, path: &str, bytes: &[u8]) {
        let file = dir.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, bytes).unwrap();
    }

    #[test]
    fn the_engine_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Engine>();
    }

    #[test]
    fn the_default_model_is_the_pinned_download() {
        assert_eq!(
            ModelSource::default(),
            ModelSource::Download(Source::default()),
            "large-v3-turbo from Hugging Face"
        );
        let c = EngineConfig::new("/data");
        assert_eq!(
            (c.data_dir, c.model, c.clipboard.is_none()),
            (
                Path::new("/data").to_path_buf(),
                ModelSource::default(),
                true
            ),
            "the default model and no clipboard"
        );
    }

    #[test]
    fn the_error_sentences() {
        assert_eq!(
            [
                EngineError::Refused(DictationError::NoDownload).to_string(),
                EngineError::Refused(DictationError::LocalModel).to_string(),
                EngineError::Refused(DictationError::ModelNotLoaded).to_string(),
                EngineError::Refused(DictationError::ModelMissing(DOWNLOADING.into())).to_string(),
                EngineError::Refused(DictationError::ModelMissing(model_missing("/m.bin")))
                    .to_string(),
                EngineError::Refused(DictationError::ModelMissing(download_failed("offline")))
                    .to_string(),
                EngineError::Failed("it broke".into()).to_string(),
                EngineError::Timeout.to_string(),
                EngineError::NotStopped.to_string(),
                EngineError::ShutDown.to_string(),
                EngineError::ModelBusy.to_string(),
            ],
            [
                "The speech model is already installed or downloading.",
                "The speech model is a local file, so there is nothing to download.",
                "The speech model is not loaded.",
                "The speech model is still downloading.",
                "The speech model is missing from /m.bin.",
                "Could not download the speech model: offline.",
                "it broke",
                "The transcript was not ready in time.",
                "There is no stopped session to wait for.",
                "The engine has shut down.",
                "The speech model is busy.",
            ],
            "sentences"
        );
    }

    #[test]
    fn record_then_stop_answers_with_the_transcript() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(config(&dir));
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE),
            Ok("hello world".to_string()),
            "the text"
        );
        assert_eq!(
            (
                fakes.recorder.starts.load(Ordering::SeqCst),
                fakes.recorder.stops.load(Ordering::SeqCst)
            ),
            (1, 1),
            "one start, one stop"
        );
        let s = engine.state();
        assert_eq!(s.segments, 1, "one segment");
        assert_eq!(
            s.notice,
            Some("Copied to the clipboard.".to_string()),
            "the notice, even with no clipboard"
        );
        let finished = until(&rx, |f| f.phase == Phase::Finished).unwrap();
        assert_eq!(finished.text, "hello world", "reported as an event");
    }

    #[test]
    fn a_given_clipboard_gets_the_transcript() {
        struct Board(Mutex<Vec<String>>);
        impl Clipboard for Board {
            fn write(&self, text: &str) -> Result<(), PortError> {
                self.0.lock().unwrap().push(text.to_string());
                Ok(())
            }
        }
        let dir = TempDir::new().unwrap();
        let board = Arc::new(Board(Mutex::default()));
        let mut c = config(&dir);
        let shared: Arc<dyn Clipboard + Send + Sync> = board.clone();
        c.clipboard = Some(shared);
        let (engine, _rx) = Fakes::default().open(c);
        let _recording = engine.record().unwrap();
        let _text = engine.stop_and_wait(PATIENCE).unwrap();
        assert_eq!(
            *board.0.lock().unwrap(),
            ["hello world"],
            "copied to the given clipboard"
        );
    }

    #[test]
    fn pause_and_resume_join_the_segments() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::with(FakeTranscriber::answering(&[Ok("one"), Ok("two")]));
        let (engine, _rx) = fakes.open(config(&dir));
        assert_eq!(engine.record().unwrap().phase, Phase::Recording, "record");
        assert_eq!(engine.pause().unwrap().phase, Phase::Paused, "pause");
        assert_eq!(engine.resume().unwrap().phase, Phase::Recording, "resume");
        assert_eq!(engine.stop().unwrap().phase, Phase::Transcribing, "stop");
        assert_eq!(
            engine.wait(PATIENCE),
            Ok("one\n\ntwo".to_string()),
            "two paragraphs"
        );
    }

    #[test]
    fn record_from_finished_starts_a_new_session() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let _recording = engine.record().unwrap();
        let _text = engine.stop_and_wait(PATIENCE).unwrap();
        let s = engine.record().unwrap();
        assert_eq!(
            (s.phase, s.segments),
            (Phase::Recording, 0),
            "a new session"
        );
    }

    #[test]
    fn wait_needs_a_stopped_session_and_times_out() {
        let dir = TempDir::new().unwrap();
        let (transcriber, _gate) = FakeTranscriber::default().gated();
        let (engine, _rx) = Fakes::with(transcriber).open(config(&dir));
        let _ready = engine.act(Action::New, "").unwrap();
        assert_eq!(engine.wait(PATIENCE), Err(EngineError::NotStopped), "ready");
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.wait(PATIENCE),
            Err(EngineError::NotStopped),
            "recording"
        );
        assert_eq!(
            engine.stop().unwrap().phase,
            Phase::Transcribing,
            "transcribing"
        );
        let started = Instant::now();
        assert_eq!(
            engine.wait(Duration::from_millis(100)),
            Err(EngineError::Timeout),
            "not in time"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "and returns at the deadline"
        );
    }

    #[test]
    fn a_failed_session_is_reported_and_can_be_retried() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::with(FakeTranscriber::answering(&[Err("boom")]));
        let (engine, _rx) = fakes.open(config(&dir));
        let _recording = engine.record().unwrap();
        let _stopped = engine.stop().unwrap();
        assert_eq!(
            engine.wait(PATIENCE),
            Err(EngineError::Failed(
                "Part 1 of 1 could not be transcribed: boom. Retry to try again.".into()
            )),
            "the session's error"
        );
        assert_eq!(
            engine.retry().unwrap().phase,
            Phase::Transcribing,
            "retried"
        );
        assert_eq!(
            engine.wait(PATIENCE),
            Ok("hello world".to_string()),
            "and transcribed"
        );
    }

    #[test]
    fn discard_stops_the_recording_and_empties_the_session() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        let _recording = engine.record().unwrap();
        let s = engine.discard().unwrap();
        assert_eq!((s.phase, s.segments), (Phase::Ready, 0), "empty and ready");
        assert_eq!(fakes.recorder.stops.load(Ordering::SeqCst), 1, "stopped");
    }

    /// Fakes that download b"abcd" into `dir`'s model path.
    fn downloading(dir: &TempDir) -> (Fakes, EngineConfig) {
        let fakes = Fakes {
            transcriber: FakeTranscriber {
                model: Some(dir.path().join("models/ggml-large-v3-turbo.bin")),
                ..FakeTranscriber::default()
            },
            downloader: FakeDownloader {
                body: b"abcd".to_vec(),
                ..FakeDownloader::default()
            },
            ..Fakes::default()
        };
        let mut c = config(dir);
        c.model = ModelSource::Download(Source {
            url: "fake://model".into(),
            bytes: 4,
            sha256: ABCD.into(),
        });
        (fakes, c)
    }

    #[test]
    fn a_missing_model_downloads_at_launch_and_warms_up() {
        let dir = TempDir::new().unwrap();
        let (fakes, c) = downloading(&dir);
        assert_eq!(
            c.model_lifecycle,
            ModelLifecycle::Eager,
            "EngineConfig::new defaults to Eager model lifecycle"
        );
        let (engine, rx) = fakes.open(c);
        let _progress = until(&rx, |s| {
            matches!(s.download, Some(Download { total_bytes: 4, .. }))
        })
        .unwrap();
        let _done = until(&rx, |s| s.download.is_none()).unwrap();
        // The warm-up it queued reports when it is done.
        let _warm = until(&rx, |_| true).unwrap();
        let s = engine.state();
        assert_eq!((s.download, s.model_error), (None, None), "installed");
        let status = engine.model_status();
        assert_eq!(
            status,
            ModelStatus {
                missing_path: None,
                loaded: true,
                can_download: true,
            },
            "eager download leaves model installed, resident and download-capable"
        );
        assert!(status.is_installed(), "installed helper matches");
        assert_eq!(
            std::fs::read(dir.path().join("models/ggml-large-v3-turbo.bin")).unwrap(),
            b"abcd",
            "the verified model"
        );
        assert_eq!(fakes.transcriber.warms.load(Ordering::SeqCst), 1, "warmed");
        assert_eq!(
            fakes.downloader.opens.load(Ordering::SeqCst),
            1,
            "one request"
        );
        assert_eq!(engine.record().unwrap().phase, Phase::Recording, "usable");
    }

    #[test]
    fn the_launch_download_never_races_the_launch() {
        for round in 0..20 {
            let dir = TempDir::new().unwrap();
            let (fakes, c) = downloading(&dir);
            let (engine, rx) = fakes.open(c);
            let s = until(&rx, |s| s.download.is_none()).unwrap();
            assert_eq!(
                (s.download, s.model_error),
                (None, None),
                "round {round}: installed"
            );
            drop(engine);
        }
    }

    #[test]
    fn a_local_model_is_never_downloaded() {
        let dir = TempDir::new().unwrap();
        let absent = dir.path().join("absent.bin");
        let fakes = Fakes::with(FakeTranscriber {
            model: Some(absent.clone()),
            ..FakeTranscriber::default()
        });
        let mut c = config(&dir);
        c.model = ModelSource::Local(absent.clone());
        let (engine, _rx) = fakes.open(c);
        let missing = format!("The speech model is missing from {}.", absent.display());
        assert_eq!(engine.state().model_error, Some(missing.clone()), "missing");
        assert_eq!(
            engine.download_model(),
            Err(EngineError::Refused(DictationError::LocalModel)),
            "nothing to download"
        );
        assert_eq!(
            engine.record(),
            Err(EngineError::Refused(DictationError::ModelMissing(missing))),
            "cannot record"
        );
        assert_eq!(engine.state().phase, Phase::Ready, "left ready");
        assert_eq!(
            fakes.downloader.opens.load(Ordering::SeqCst),
            0,
            "no request"
        );
    }

    #[test]
    fn the_recorder_reports_the_level_through_the_events() {
        let dir = TempDir::new().unwrap();
        let (engine, rx) = Fakes::default().open(config(&dir));
        let _recording = engine.record().unwrap();
        let deadline = Instant::now() + PATIENCE;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if rx.recv_timeout(left).unwrap() == Event::Level(0.25) {
                break;
            }
        }
        let (tx, levels) = mpsc::channel();
        level_sink(events(Mutex::new(tx)))(0.5);
        assert_eq!(
            levels.try_iter().collect::<Vec<_>>(),
            [Event::Level(0.5)],
            "one level"
        );
    }

    #[test]
    fn a_finished_session_is_recovered_until_the_next_record() {
        let dir = TempDir::new().unwrap();
        write(&dir, "segments/transcript.txt", b"old text");
        write(&dir, "segments/segment-0000.wav", b"RIFF");
        let fakes = Fakes::with(FakeTranscriber::answering(&[Ok("new")]));
        let (engine, _rx) = fakes.open(config(&dir));
        assert_eq!(engine.state().phase, Phase::Finished, "finished");
        assert_eq!(
            engine.wait(Duration::ZERO),
            Ok("old text".to_string()),
            "the old text"
        );
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE),
            Ok("new".to_string()),
            "the new text"
        );
    }

    #[test]
    fn record_never_wipes_a_failed_session() {
        let dir = TempDir::new().unwrap();
        write(&dir, "segments/segment-0000.wav", b"RIFF");
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(engine.state().phase, Phase::Failed, "failed");
        assert_eq!(
            engine.record(),
            Err(EngineError::Refused(DictationError::Illegal {
                action: Action::Record,
                phase: Phase::Failed,
            })),
            "refused"
        );
        assert!(
            dir.path().join("segments/segment-0000.wav").is_file(),
            "the audio is kept"
        );
    }

    #[test]
    fn concurrent_waiters_all_get_the_transcript() {
        let dir = TempDir::new().unwrap();
        let (transcriber, gate) = FakeTranscriber::default().gated();
        let (engine, _rx) = Fakes::with(transcriber).open(config(&dir));
        let _recording = engine.record().unwrap();
        let _stopped = engine.stop().unwrap();
        let waiters: Vec<_> = (0..2)
            .map(|_| {
                let engine = engine.clone();
                thread::spawn(move || engine.wait(PATIENCE))
            })
            .collect();
        // Both are waiting before the transcript arrives, so only the
        // notification can wake them before the timeout.
        thread::sleep(Duration::from_millis(200));
        let started = Instant::now();
        gate.send(()).unwrap();
        for waiter in waiters {
            assert_eq!(
                waiter.join().unwrap(),
                Ok("hello world".to_string()),
                "each waiter"
            );
        }
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "woken, not timed out"
        );
    }

    #[test]
    fn dropping_the_last_handle_drops_the_adapters() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(config(&dir));
        let _warm = until(&rx, |_| true).unwrap();
        let second = engine.clone();
        drop(engine);
        assert!(!fakes.transcriber.dropped.is_set(), "a handle remains");
        drop(second);
        let deadline = Instant::now() + PATIENCE;
        while !fakes.transcriber.dropped.is_set() {
            assert!(Instant::now() < deadline, "dropped in time");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn open_with_a_missing_local_model_touches_nothing() {
        let dir = TempDir::new().unwrap();
        let absent = dir.path().join("absent.bin");
        let mut c = config(&dir);
        c.model = ModelSource::Local(absent.clone());
        let engine = Engine::open(c, Arc::new(|_| {}));
        let s = engine.state();
        assert_eq!(
            (s.phase, s.model_error),
            (
                Phase::Idle,
                Some(format!(
                    "The speech model is missing from {}.",
                    absent.display()
                ))
            ),
            "idle, the model missing"
        );
    }

    #[test]
    fn open_downloads_over_http_and_reports_a_failure() {
        let dir = TempDir::new().unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut c = config(&dir);
        c.model = ModelSource::Download(Source {
            url: format!("http://127.0.0.1:{port}/m"),
            bytes: 4,
            sha256: ABCD.into(),
        });
        let (tx, rx) = mpsc::channel();
        let _engine = Engine::open(c, events(Mutex::new(tx)));
        let failed = until(&rx, |s| s.model_error.is_some()).unwrap();
        let error = failed.model_error.unwrap();
        assert!(
            error.starts_with("Could not download the speech model: "),
            "{error}"
        );
    }

    /// Waits, within [`PATIENCE`], until `count` reaches `want`.
    fn reaches(count: &AtomicU32, want: u32) {
        let started = Instant::now();
        while count.load(Ordering::SeqCst) != want {
            assert!(started.elapsed() < PATIENCE, "reached {want} in time");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn shutdown_frees_the_model_once_and_is_idempotent() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        reaches(&fakes.transcriber.warms, 1);
        let clone = engine.clone();
        let later = ShutdownReport {
            first: false,
            paused_recording: false,
            freed_model: false,
        };
        assert_eq!(
            engine.shutdown(),
            ShutdownReport {
                first: true,
                paused_recording: false,
                freed_model: true,
            },
            "the first call frees the model"
        );
        assert_eq!(engine.shutdown(), later, "a second call");
        assert_eq!(clone.shutdown(), later, "a call on a clone");
        assert_eq!(
            fakes.transcriber.unloads.load(Ordering::SeqCst),
            1,
            "freed once"
        );
    }

    #[test]
    fn actions_after_shutdown_are_refused() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        reaches(&fakes.transcriber.warms, 1);
        let _ready = engine.act(Action::New, "").unwrap();
        let before = engine.state();
        let _report = engine.shutdown();
        let refused = Err(EngineError::ShutDown);
        assert_eq!(engine.record(), refused, "record");
        assert_eq!(engine.pause(), refused, "pause");
        assert_eq!(engine.resume(), refused, "resume");
        assert_eq!(engine.stop(), refused, "stop");
        assert_eq!(engine.discard(), refused, "discard");
        assert_eq!(engine.retry(), refused, "retry");
        assert_eq!(engine.download_model(), refused, "download");
        assert_eq!(engine.act(Action::Copy, "x"), refused, "copy");
        assert_eq!(
            engine.wait(Duration::ZERO),
            Err(EngineError::ShutDown),
            "wait"
        );
        assert_eq!(
            engine.stop_and_wait(Duration::ZERO),
            Err(EngineError::ShutDown),
            "stop and wait"
        );
        assert_eq!(engine.state(), before, "unchanged, and still answers");
    }

    #[test]
    fn shutdown_while_recording_keeps_the_audio() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        reaches(&fakes.transcriber.warms, 1);
        let _recording = engine.record().unwrap();
        let asked = fakes.transcriber.asks.load(Ordering::SeqCst);
        assert_eq!(
            engine.shutdown(),
            ShutdownReport {
                first: true,
                paused_recording: true,
                freed_model: true,
            },
            "paused, then freed"
        );
        assert_eq!(
            fakes.recorder.stops.load(Ordering::SeqCst),
            1,
            "the microphone stopped"
        );
        let s = engine.state();
        assert_eq!(
            (s.phase, s.segments, s.pending),
            (Phase::Paused, 1, 0),
            "paused, its segment's job refused"
        );
        assert!(
            dir.path().join("segments/segment-0000.wav").is_file(),
            "the audio is kept"
        );
        thread::sleep(Duration::from_millis(200));
        assert_eq!(
            fakes.transcriber.asks.load(Ordering::SeqCst),
            asked,
            "nothing transcribed"
        );
        let (relaunched, _events) = Fakes::default().open(config(&dir));
        assert_eq!(
            relaunched.state().phase,
            Phase::Failed,
            "the next launch offers a retry"
        );
    }

    #[test]
    fn shutdown_waits_for_a_transcription_in_flight() {
        let dir = TempDir::new().unwrap();
        let (transcriber, entered) = FakeTranscriber::default().entering();
        let (transcriber, gate) = transcriber.gated();
        let fakes = Fakes::with(transcriber);
        let (engine, rx) = fakes.open(config(&dir));
        reaches(&fakes.transcriber.warms, 1);
        let _recording = engine.record().unwrap();
        let _stopped = engine.stop().unwrap();
        entered.recv_timeout(PATIENCE).unwrap();
        let (report_tx, report_rx) = mpsc::channel();
        let shutting = {
            let engine = engine.clone();
            thread::spawn(move || report_tx.send(engine.shutdown()).unwrap())
        };
        thread::sleep(Duration::from_millis(200));
        assert!(report_rx.try_recv().is_err(), "shutdown waits");
        assert_eq!(
            fakes.transcriber.unloads.load(Ordering::SeqCst),
            0,
            "the model is still loaded"
        );
        gate.send(()).unwrap();
        let report = report_rx.recv_timeout(PATIENCE).unwrap();
        assert!(report.freed_model, "then frees it");
        assert_eq!(
            fakes.transcriber.unloads.load(Ordering::SeqCst),
            1,
            "freed once"
        );
        assert_eq!(
            fakes.transcriber.destructions.load(Ordering::SeqCst),
            1,
            "context destroyed before shutdown returned"
        );
        assert!(
            !engine.model_status().loaded,
            "model_status reports unloaded after shutdown"
        );
        let _finished = until(&rx, |s| s.phase == Phase::Finished).unwrap();
        shutting.join().unwrap();
    }

    #[test]
    fn a_download_finishing_after_shutdown_never_warms() {
        let dir = TempDir::new().unwrap();
        let (mut fakes, c) = downloading(&dir);
        let (downloader, gate) = fakes.downloader.clone().gated();
        fakes.downloader = downloader;
        let (engine, rx) = fakes.open(c);
        // No event arrives before the gated request answers, so wait for
        // the request itself.
        reaches(&fakes.downloader.opens, 1);
        assert!(engine.state().download.is_some(), "downloading");
        let report = engine.shutdown();
        assert!(!report.freed_model, "nothing was loaded");
        gate.send(()).unwrap();
        let _done = until(&rx, |s| s.download.is_none()).unwrap();
        thread::sleep(Duration::from_millis(200));
        let t = &fakes.transcriber;
        assert_eq!(
            (
                t.asks.load(Ordering::SeqCst),
                t.warms.load(Ordering::SeqCst),
                t.unloads.load(Ordering::SeqCst)
            ),
            (0, 0, 0),
            "never warmed, never loaded"
        );
    }

    fn library_config(dir: &TempDir) -> EngineConfig {
        EngineConfig {
            library: true,
            ..config(dir)
        }
    }

    #[test]
    fn the_library_is_off_by_default_with_ollama_defaults() {
        let c = EngineConfig::new("/data");
        assert!(!c.library, "off");
        assert!(c.library_summaries, "library summaries on by default");
        assert_eq!(c.ollama_url, "http://127.0.0.1:11434", "url");
        assert_eq!(c.summary_model, "qwen3.8:27b-mlx", "model");
        assert_eq!(c.keep_warm_every, Duration::from_secs(240), "keep warm");
        assert_eq!(c.lexicon, LexiconSource::Bundled, "lexicon");
        assert_eq!(
            LexiconSource::default(),
            LexiconSource::Bundled,
            "default lexicon source"
        );
        assert_eq!(
            (DEFAULT_OLLAMA_URL, DEFAULT_SUMMARY_MODEL),
            ("http://127.0.0.1:11434", "qwen3.8:27b-mlx"),
            "the constants"
        );
        assert_eq!(
            [
                EngineError::NotInLibrary.to_string(),
                EngineError::Settings("disk full".into()).to_string(),
                EngineError::Editor("no text editor".into()).to_string(),
            ],
            [
                "That recording is no longer in the library.",
                "Could not save the settings: disk full.",
                "Could not open the vocabulary file: no text editor.",
            ],
            "sentences"
        );
    }

    #[test]
    fn a_finished_session_is_listed_then_summarized() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(library_config(&dir));
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "hello world",
            "text"
        );
        let listed = engine.library();
        assert_eq!(listed.len(), 1, "one entry: {listed:?}");
        assert_eq!(
            listed.first().unwrap().title,
            "2026-10-26 14:03:09",
            "titled by the clock"
        );
        // The archive, the encode and the summary each bump the revision.
        let _summarized = until(&rx, |s| s.library_revision == 3).unwrap();
        assert_eq!(
            engine.library(),
            [LibraryEntry {
                id: "20261026-140309".to_string(),
                title: "2026-10-26 14:03:09".to_string(),
                summary: "A dictated note.".to_string(),
                // The fake encoder writes no m4a, and the encode removed the wav.
                audio: None,
                raw: false,
                kind: scriber_engine::EntryKind::Dictation,
                notes: None,
            }],
            "the summary"
        );
        assert_eq!(
            engine.library_transcript("20261026-140309").unwrap(),
            "hello world",
            "the transcript"
        );
    }

    #[test]
    fn library_summaries_false_archives_and_encodes_without_summarizing() {
        let dir = TempDir::new().unwrap();
        let settings_bytes = br#"{"summaries":true}"#;
        write(&dir, "settings.json", settings_bytes);
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(EngineConfig {
            library_summaries: false,
            ..library_config(&dir)
        });
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "hello world",
            "text"
        );
        let id = "20261026-140309";
        let listed: Vec<_> = engine
            .library()
            .into_iter()
            .map(|e| (e.id, e.title, e.summary))
            .collect();
        assert_eq!(
            listed,
            [(
                id.to_string(),
                "2026-10-26 14:03:09".to_string(),
                "hello world".to_string()
            )],
            "the excerpt stays"
        );
        assert_eq!(
            engine.library_transcript(id).unwrap(),
            "hello world",
            "the transcript"
        );
        reaches(&fakes.encoder.calls, 1);
        let wav = dir.path().join(format!("library/{id}/audio.wav"));
        let started = Instant::now();
        while wav.exists() {
            assert!(
                started.elapsed() < PATIENCE,
                "archived audio.wav should be removed after encoding"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            std::fs::read(dir.path().join("settings.json")).unwrap(),
            settings_bytes,
            "settings.json is preserved byte for byte"
        );
        assert!(
            fakes.summarizer.models.lock().unwrap().is_empty(),
            "summarizer is never called"
        );
        let _encoded = until(&rx, |s| s.library_revision == 2).unwrap();
        assert_eq!(
            engine.state().library_revision,
            2,
            "only the archive and the encode bumped the library revision"
        );
        assert_eq!(
            engine.library().first().map(|e| e.audio.clone()),
            Some(None),
            "the fake encoder writes no m4a, and the wav is gone"
        );
    }

    /// Fakes whose cleanup model answers `reply`.
    fn cleaning(reply: Result<&str, &str>) -> Fakes {
        let cleaner = FakeCleaner::default();
        *cleaner.reply.lock().unwrap() = reply.map(str::to_string).map_err(str::to_string);
        Fakes {
            cleaner,
            ..Fakes::default()
        }
    }

    #[test]
    fn an_accepted_cleanup_is_the_transcript() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"cleanup":true}"#);
        write(&dir, "vocabulary.txt", b"Zed\n");
        let fakes = cleaning(Ok("Zed world"));
        let clipboard = RecordingClipboard::default();
        let (engine, _rx) = fakes.open(EngineConfig {
            clipboard: Some(Arc::new(clipboard.clone())),
            ..library_config(&dir)
        });
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "Zed world",
            "cleaned"
        );
        assert_eq!(*clipboard.writes.lock().unwrap(), ["Zed world"], "copied");
        assert_eq!(fakes.cleaner.calls.load(Ordering::SeqCst), 1, "asked once");
        assert_eq!(
            std::fs::read_to_string(
                dir.path()
                    .join("library/20261026-140309/transcript.raw.txt")
            )
            .unwrap(),
            "hello world",
            "the raw text is kept"
        );
    }

    #[test]
    fn a_failed_cleanup_keeps_the_raw_transcript() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"cleanup":true}"#);
        let fakes = cleaning(Err("down"));
        let (engine, _rx) = fakes.open(library_config(&dir));
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "hello world",
            "raw"
        );
        assert_eq!(fakes.cleaner.calls.load(Ordering::SeqCst), 1, "asked once");
    }

    #[test]
    fn cleanup_is_off_by_default() {
        let dir = TempDir::new().unwrap();
        let fakes = cleaning(Ok("Zed world"));
        let (engine, _rx) = fakes.open(library_config(&dir));
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "hello world",
            "raw"
        );
        assert_eq!(fakes.cleaner.calls.load(Ordering::SeqCst), 0, "never asked");
    }

    fn cleanup_label(dir: &TempDir) -> String {
        let text =
            std::fs::read_to_string(dir.path().join("library/20261026-140309/entry.json")).unwrap();
        let entry: serde_json::Value = serde_json::from_str(&text).unwrap();
        entry
            .get("cleanup")
            .and_then(|v| v.as_str())
            .unwrap()
            .to_string()
    }

    #[test]
    fn a_json_cleanup_reply_is_judged_by_its_fields() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"cleanup":true}"#);
        write(&dir, "vocabulary.txt", b"Zed\n");
        let fakes = cleaning(Ok(
            r#"{"replacements":[{"from":"Yukara","to":"Zed"}],"learned":[],"transcript":"Zed world"}"#,
        ));
        let (engine, _rx) = fakes.open(library_config(&dir));
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "Yukara world",
            "the bogus replacement is reverted"
        );
    }

    #[test]
    fn a_braced_reply_that_is_not_a_reply_is_literal_text() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"cleanup":true}"#);
        let fakes = cleaning(Ok(r#"{"transcript":3}"#));
        let (engine, _rx) = fakes.open(library_config(&dir));
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "hello world",
            "the raw text"
        );
        assert_eq!(cleanup_label(&dir), "rejected-cut-off", "literal text");
    }

    fn http_json(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn chat_reply(content: &str) -> String {
        http_json(
            &json!({
                "message": {"role": "assistant", "content": content},
                "done": true,
                "done_reason": "stop"
            })
            .to_string(),
        )
    }

    struct CloudCapture {
        line: String,
        auth: Option<String>,
        body: Value,
    }

    /// Loopback HTTP stub for Ollama Cloud tests that counts hits and captures
    /// request line, `Authorization` header, and JSON body.
    struct CloudStub {
        url: String,
        hits: Arc<AtomicUsize>,
        captured: Arc<Mutex<Vec<CloudCapture>>>,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl CloudStub {
        fn start(
            responses: Vec<String>,
            first_gate: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let hits = Arc::new(AtomicUsize::new(0));
            let captured = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let t_hits = Arc::clone(&hits);
            let t_captured = Arc::clone(&captured);
            let t_stop = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                let mut responses = responses.into_iter();
                let mut gate = first_gate;
                while !t_stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            let _prev = t_hits.fetch_add(1, Ordering::SeqCst);
                            let mut reader = BufReader::new(stream);
                            let mut line = String::new();
                            let _line_len = reader.read_line(&mut line).unwrap();
                            let mut length = 0usize;
                            let mut auth = None;
                            loop {
                                let mut header = String::new();
                                let _hdr_len = reader.read_line(&mut header).unwrap();
                                if header == "\r\n" || header.is_empty() {
                                    break;
                                }
                                if let Some((name, val)) = header.split_once(':') {
                                    let lower = name.trim().to_ascii_lowercase();
                                    if lower == "content-length" {
                                        length = val.trim().parse().unwrap();
                                    } else if lower == "authorization" {
                                        let raw = val.trim_end_matches(['\r', '\n']);
                                        let raw = raw.strip_prefix(' ').unwrap_or(raw);
                                        auth = Some(raw.to_string());
                                    }
                                }
                            }
                            let mut buf = vec![0; length];
                            reader.read_exact(&mut buf).unwrap();
                            let body: Value =
                                serde_json::from_str(&String::from_utf8(buf).unwrap()).unwrap();
                            t_captured.lock().unwrap().push(CloudCapture {
                                line: line.trim_end().to_string(),
                                auth,
                                body,
                            });
                            if let Some((entered, release)) = gate.take() {
                                let _sent = entered.send(());
                                let _released = release.recv_timeout(PATIENCE);
                            }
                            let resp = responses.next().unwrap_or_else(|| {
                                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                    .to_string()
                            });
                            let _written = reader.into_inner().write_all(resp.as_bytes());
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                url,
                hits,
                captured,
                stop,
                handle: Some(handle),
            }
        }

        fn hits(&self) -> usize {
            self.hits.load(Ordering::SeqCst)
        }
    }

    impl Drop for CloudStub {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                let _joined = handle.join();
            }
        }
    }

    fn entry_json(dir: &TempDir) -> Value {
        let text =
            std::fs::read_to_string(dir.path().join("library/20261026-140309/entry.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn ollama_cloud_config_defaults_and_redacts_debug() {
        const SECRET: &str = "synthetic-debug-secret-key";
        let def = OllamaCloudConfig::default();
        assert_eq!(def.url, OLLAMA_CLOUD_URL, "default cloud url");
        assert!(def.api_key.is_none(), "default cloud key is None");
        assert_eq!(def.clone(), def, "clone and equality");
        let none_debug = format!("{def:?}");
        assert!(none_debug.contains("None"), "None debug: {none_debug}");

        let with_key = OllamaCloudConfig {
            url: OLLAMA_CLOUD_URL.to_string(),
            api_key: Some(SECRET.to_string()),
        };
        let debug = format!("{with_key:?}");
        assert!(debug.contains("[REDACTED]"), "redacted debug: {debug}");
        assert!(!debug.contains(SECRET), "secret redacted from debug");

        let cfg = EngineConfig::new("/tmp/scriber-cloud-default-test");
        assert!(
            cfg.ollama_cloud.is_none(),
            "EngineConfig::new leaves ollama_cloud None"
        );
    }

    #[test]
    fn ollama_cloud_cleanup_archives_cleaned_with_raw_and_bare_tag() {
        const KEY: &str = "synthetic-cloud-clean-key";
        let expected_auth = format!("Bearer {KEY}");
        let fenced = "```json\n{\"replacements\":[{\"from\":\"vortak\",\"to\":\"Vortac\"}],\"learned\":[],\"transcript\":\"hello Vortac\"}\n```";
        let stub = CloudStub::start(vec![chat_reply(fenced)], None);
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"ollama-cloud:gemma4:31b"}"#,
        );
        write(&dir, "vocabulary.txt", b"Vortac\n");
        let fakes = Fakes {
            transcriber: FakeTranscriber::answering(&[Ok("hello vortak")]),
            ..cleaning(Ok("wrong local answer"))
        };
        let (engine, _rx) = fakes.open(EngineConfig {
            ollama_cloud: Some(OllamaCloudConfig {
                url: stub.url.clone(),
                api_key: Some(KEY.to_string()),
            }),
            ..library_config(&dir)
        });
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "hello Vortac",
            "cloud cleaned transcript"
        );
        let state = engine.state();
        assert_eq!(state.phase, Phase::Finished, "finished");
        assert!(!state.post_processing, "post_processing cleared");
        assert_eq!(
            fakes.cleaner.calls.load(Ordering::SeqCst),
            0,
            "local cleaner not called"
        );
        assert_eq!(stub.hits(), 1, "one cloud request");
        let captured = stub.captured.lock().unwrap();
        assert_eq!(captured[0].line, "POST /api/chat HTTP/1.1", "chat path");
        assert!(
            captured[0].auth.as_deref() == Some(expected_auth.as_str()),
            "bearer auth present and matches"
        );
        assert_eq!(
            captured[0].body.get("model"),
            Some(&json!("gemma4:31b")),
            "bare tag sent to cloud"
        );
        assert!(
            captured[0].body.get("keep_alive").is_none(),
            "cloud omits keep_alive"
        );
        drop(captured);

        let entry = entry_json(&dir);
        assert_eq!(entry.get("cleanup"), Some(&json!("cleaned")), "CLEANED");
        assert_eq!(
            std::fs::read_to_string(
                dir.path()
                    .join("library/20261026-140309/transcript.raw.txt")
            )
            .unwrap(),
            "hello vortak",
            "original Whisper text archived"
        );
        let settings_text = std::fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert!(!settings_text.contains(KEY), "key never persisted");
        let _report = engine.shutdown();
    }

    #[test]
    fn cleanup_routing_delegates_local_empty_and_cloud_default_models() {
        const KEY: &str = "synthetic-default-cloud-key";
        // 1. Unprefixed empty cleanup_model delegates raw "" unchanged to local adapter.
        {
            let stub = CloudStub::start(vec![], None);
            let dir = TempDir::new().unwrap();
            write(&dir, "settings.json", br#"{"cleanup":true}"#);
            write(&dir, "vocabulary.txt", b"Zed\n");
            let fakes = cleaning(Ok("Zed world"));
            let (engine, _rx) = fakes.open(EngineConfig {
                ollama_cloud: Some(OllamaCloudConfig {
                    url: stub.url.clone(),
                    api_key: Some("synthetic-unused-key".to_string()),
                }),
                ..library_config(&dir)
            });
            let _recording = engine.record().unwrap();
            assert_eq!(
                engine.stop_and_wait(PATIENCE).unwrap(),
                "Zed world",
                "local cleaned"
            );
            assert_eq!(
                *fakes.cleaner.models.lock().unwrap(),
                [""],
                "raw empty model passed unchanged to local adapter"
            );
            assert_eq!(stub.hits(), 0, "cloud not called for local default");
            let _report = engine.shutdown();
        }

        // 2. Empty stored cleanup_model with cloud summary_model default routes to cloud.
        {
            let stub = CloudStub::start(vec![chat_reply(r#"{"transcript":"Zed world"}"#)], None);
            let dir = TempDir::new().unwrap();
            write(&dir, "settings.json", br#"{"cleanup":true}"#);
            write(&dir, "vocabulary.txt", b"Zed\n");
            let fakes = cleaning(Ok("should not run"));
            let (engine, _rx) = fakes.open(EngineConfig {
                summary_model: format!("{OLLAMA_CLOUD_PREFIX}gemma4:31b"),
                ollama_cloud: Some(OllamaCloudConfig {
                    url: stub.url.clone(),
                    api_key: Some(KEY.to_string()),
                }),
                ..library_config(&dir)
            });
            let _recording = engine.record().unwrap();
            assert_eq!(
                engine.stop_and_wait(PATIENCE).unwrap(),
                "Zed world",
                "cloud default cleaned"
            );
            assert_eq!(
                fakes.cleaner.calls.load(Ordering::SeqCst),
                0,
                "local adapter skipped for cloud default"
            );
            assert_eq!(stub.hits(), 1, "cloud hit once");
            assert_eq!(
                stub.captured.lock().unwrap()[0].body.get("model"),
                Some(&json!("gemma4:31b")),
                "bare tag from cloud default"
            );
            let _report = engine.shutdown();
        }
    }

    #[test]
    fn cleanup_routing_uses_provider_saved_before_cleanup_job_runs() {
        const KEY: &str = "synthetic-switch-cloud-key";
        let stub = CloudStub::start(vec![chat_reply(r#"{"transcript":"Zed world"}"#)], None);
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"local:1"}"#,
        );
        write(&dir, "vocabulary.txt", b"Zed\n");
        let (transcriber, decode_gate) = FakeTranscriber::default().gated();
        let (transcriber, decode_entered) = transcriber.entering();
        let fakes = Fakes {
            transcriber,
            ..cleaning(Ok("local should not run"))
        };
        let (engine, _rx) = fakes.open(EngineConfig {
            ollama_cloud: Some(OllamaCloudConfig {
                url: stub.url.clone(),
                api_key: Some(KEY.to_string()),
            }),
            ..library_config(&dir)
        });
        let _recording = engine.record().unwrap();
        let _stopped = engine.stop().unwrap();
        decode_entered.recv_timeout(PATIENCE).unwrap();
        let _saved = engine
            .set_settings(cleanup(
                &engine,
                true,
                &format!("{OLLAMA_CLOUD_PREFIX}deepseek-v4.1-flash"),
            ))
            .unwrap();
        decode_gate.send(()).unwrap();
        assert_eq!(
            engine.wait(PATIENCE).unwrap(),
            "Zed world",
            "routed to newly saved cloud provider"
        );
        assert_eq!(
            fakes.cleaner.calls.load(Ordering::SeqCst),
            0,
            "old local provider not called"
        );
        assert_eq!(stub.hits(), 1, "new cloud provider called");
        assert_eq!(
            stub.captured.lock().unwrap()[0].body.get("model"),
            Some(&json!("deepseek-v4.1-flash")),
            "newly saved bare tag"
        );
        let _report = engine.shutdown();
    }

    #[test]
    fn ollama_cloud_preflight_refusals_archive_failed_with_zero_calls() {
        const SECRET: &str = "synthetic-refusal-secret-42";
        enum Preflight {
            MissingKey,
            BlankInitialKey,
            ClearedKey,
            BlankSetterKey,
            EmptyTag,
            BlankTag,
        }
        for (label, case) in [
            ("missing key", Preflight::MissingKey),
            ("blank initial key", Preflight::BlankInitialKey),
            ("cleared key", Preflight::ClearedKey),
            ("blank setter key", Preflight::BlankSetterKey),
            ("empty tag", Preflight::EmptyTag),
            ("blank tag", Preflight::BlankTag),
        ] {
            let stub = CloudStub::start(vec![], None);
            let dir = TempDir::new().unwrap();
            let model = match case {
                Preflight::EmptyTag => OLLAMA_CLOUD_PREFIX,
                Preflight::BlankTag => "ollama-cloud:   ",
                Preflight::MissingKey
                | Preflight::BlankInitialKey
                | Preflight::ClearedKey
                | Preflight::BlankSetterKey => "ollama-cloud:gemma4:31b",
            };
            write(
                &dir,
                "settings.json",
                format!(r#"{{"cleanup":true,"cleanup_model":"{model}"}}"#).as_bytes(),
            );
            let initial_key = match case {
                Preflight::MissingKey => None,
                Preflight::BlankInitialKey => Some("  \t ".to_string()),
                Preflight::ClearedKey
                | Preflight::BlankSetterKey
                | Preflight::EmptyTag
                | Preflight::BlankTag => Some(SECRET.to_string()),
            };
            let cloud_url = match case {
                Preflight::BlankInitialKey => "   ".to_string(),
                Preflight::MissingKey
                | Preflight::ClearedKey
                | Preflight::BlankSetterKey
                | Preflight::EmptyTag
                | Preflight::BlankTag => stub.url.clone(),
            };
            let fakes = cleaning(Ok("should not run"));
            let (engine, _rx) = fakes.open(EngineConfig {
                ollama_cloud: Some(OllamaCloudConfig {
                    url: cloud_url,
                    api_key: initial_key,
                }),
                ..library_config(&dir)
            });
            match case {
                Preflight::ClearedKey => engine.set_ollama_cloud_key(None),
                Preflight::BlankSetterKey => {
                    engine.set_ollama_cloud_key(Some(" \r\n\t ".to_string()));
                }
                Preflight::MissingKey
                | Preflight::BlankInitialKey
                | Preflight::EmptyTag
                | Preflight::BlankTag => {}
            }
            let _recording = engine.record().unwrap();
            assert_eq!(
                engine.stop_and_wait(PATIENCE).unwrap(),
                "hello world",
                "{label}: raw fallback"
            );
            let state = engine.state();
            assert_eq!(state.phase, Phase::Finished, "{label}: Finished");
            assert!(!state.post_processing, "{label}: postProcessing cleared");
            assert_eq!(stub.hits(), 0, "{label}: zero cloud HTTP calls");
            assert_eq!(
                fakes.cleaner.calls.load(Ordering::SeqCst),
                0,
                "{label}: zero local cleaner calls"
            );
            let entry = entry_json(&dir);
            assert_eq!(
                entry.get("cleanup"),
                Some(&json!("failed")),
                "{label}: FAILED"
            );
            let reason = entry
                .get("cleanup_error")
                .and_then(Value::as_str)
                .expect("cleanup_error present");
            assert!(!reason.is_empty(), "{label}: non-empty reason");
            assert!(!reason.contains(SECRET), "{label}: no secret in error");
            let _report = engine.shutdown();
        }
    }

    #[test]
    fn ollama_cloud_upstream_refusals_archive_failed_without_echoing_key() {
        const SECRET: &str = "synthetic-refusal-secret-42";
        let echoed_401 = format!(
            "HTTP/1.1 401 Unauthorized\r\nX-Echo: {SECRET}\r\nContent-Length: {}\r\nConnection: close\r\n\r\nrejected {SECRET}",
            format!("rejected {SECRET}").len()
        );
        let echoed_malformed = chat_reply(&format!("Sorry {SECRET}, I cannot comply."));
        for (label, resp, want_reason) in [
            ("http 401", echoed_401, "the server answered with HTTP 401"),
            ("malformed reply", echoed_malformed, "the reply is not JSON"),
        ] {
            let stub = CloudStub::start(vec![resp], None);
            let dir = TempDir::new().unwrap();
            write(
                &dir,
                "settings.json",
                br#"{"cleanup":true,"cleanup_model":"ollama-cloud:gemma4:31b"}"#,
            );
            let fakes = cleaning(Ok("should not run"));
            let (engine, _rx) = fakes.open(EngineConfig {
                ollama_cloud: Some(OllamaCloudConfig {
                    url: stub.url.clone(),
                    api_key: Some(SECRET.to_string()),
                }),
                ..library_config(&dir)
            });
            let _recording = engine.record().unwrap();
            assert_eq!(
                engine.stop_and_wait(PATIENCE).unwrap(),
                "hello world",
                "{label}: raw fallback"
            );
            let state = engine.state();
            assert_eq!(state.phase, Phase::Finished, "{label}: Finished");
            assert!(!state.post_processing, "{label}: postProcessing cleared");
            assert_eq!(stub.hits(), 1, "{label}: one cloud attempt");
            assert_eq!(
                fakes.cleaner.calls.load(Ordering::SeqCst),
                0,
                "{label}: zero local calls"
            );
            let entry = entry_json(&dir);
            assert_eq!(
                entry.get("cleanup"),
                Some(&json!("failed")),
                "{label}: FAILED"
            );
            let reason = entry
                .get("cleanup_error")
                .and_then(Value::as_str)
                .expect("cleanup_error present");
            assert_eq!(reason, want_reason, "{label}: safe reason");
            assert!(!reason.contains(SECRET), "{label}: no echoed key");
            let _report = engine.shutdown();
        }
    }

    #[test]
    fn set_ollama_cloud_key_rotates_while_http_is_gated() {
        const KEY_1: &str = "synthetic-rotation-key-1";
        const KEY_2: &str = "synthetic-rotation-key-2";
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let stub = CloudStub::start(
            vec![
                chat_reply(r#"{"transcript":"Zed first"}"#),
                chat_reply(r#"{"transcript":"Zed second"}"#),
            ],
            Some((entered_tx, release_rx)),
        );
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"ollama-cloud:gemma4:31b"}"#,
        );
        write(&dir, "vocabulary.txt", b"Zed\n");
        let fakes = Fakes::with(FakeTranscriber::answering(&[
            Ok("hello first"),
            Ok("hello second"),
        ]));
        let (engine, _rx) = fakes.open(EngineConfig {
            ollama_cloud: Some(OllamaCloudConfig {
                url: stub.url.clone(),
                api_key: Some(KEY_1.to_string()),
            }),
            ..library_config(&dir)
        });

        let _rec1 = engine.record().unwrap();
        let _stop1 = engine.stop().unwrap();
        entered_rx.recv_timeout(PATIENCE).unwrap();

        let (done_tx, done_rx) = mpsc::channel();
        let engine_for_setter = engine.clone();
        let setter_thread = thread::spawn(move || {
            engine_for_setter.set_ollama_cloud_key(Some(KEY_2.to_string()));
            let _sent = done_tx.send(());
        });
        done_rx.recv_timeout(PATIENCE).unwrap();
        setter_thread.join().unwrap();

        release_tx.send(()).unwrap();
        assert_eq!(
            engine.wait(PATIENCE).unwrap(),
            "Zed first",
            "first request finishes"
        );

        let _rec2 = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "Zed second",
            "second request finishes"
        );

        let captured = stub.captured.lock().unwrap();
        assert_eq!(captured.len(), 2, "two cloud requests");
        let auth_1 = format!("Bearer {KEY_1}");
        let auth_2 = format!("Bearer {KEY_2}");
        assert!(
            captured[0].auth.as_deref() == Some(auth_1.as_str()),
            "in-flight request kept original key"
        );
        assert!(
            captured[1].auth.as_deref() == Some(auth_2.as_str()),
            "next request used rotated key"
        );
        drop(captured);
        let _report = engine.shutdown();
    }

    #[test]
    fn set_ollama_cloud_key_completes_inside_state_callback() {
        const KEY_CB: &str = "synthetic-callback-key";
        let dir = TempDir::new().unwrap();
        let stub = CloudStub::start(vec![chat_reply(r#"{"transcript":"Zed callback"}"#)], None);
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"ollama-cloud:gemma4:31b"}"#,
        );
        write(&dir, "vocabulary.txt", b"Zed\n");
        let slot: Arc<Mutex<Option<Engine>>> = Arc::new(Mutex::new(None));
        let callback_ran = Arc::new(AtomicBool::new(false));
        let slot_cb = Arc::clone(&slot);
        let ran_cb = Arc::clone(&callback_ran);
        let fakes = Fakes::with(FakeTranscriber::answering(&[Ok("hello callback")]));
        let (rec, tr, dl, enc, sum, cln, warm) = (
            fakes.recorder.clone(),
            fakes.transcriber.clone(),
            fakes.downloader.clone(),
            fakes.encoder.clone(),
            fakes.summarizer.clone(),
            fakes.cleaner.clone(),
            fakes.warmer.clone(),
        );
        let engine = Engine::with_adapters(
            EngineConfig {
                ollama_cloud: Some(OllamaCloudConfig {
                    url: stub.url.clone(),
                    api_key: None,
                }),
                ..library_config(&dir)
            },
            move |_level| scriber_engine::Adapters {
                recorder: Box::new(rec),
                transcriber: Box::new(tr),
                downloader: Box::new(dl),
                clock: Box::new(crate::common::FakeClock),
                encoder: Box::new(enc),
                summarizer: Box::new(sum),
                cleaner: Box::new(cln),
                warmer: Arc::new(warm),
                trash: crate::common::test_trash,
                paster: Arc::new(scriber_engine::NoPaster),
                claude: Arc::new(scriber_engine::NoLauncher),
                system_audio: None,
            },
            Arc::new(move |ev| {
                if let Event::State(s) = ev
                    && s.phase == Phase::Recording
                    && let Some(eng) = slot_cb.lock().unwrap().as_ref()
                {
                    eng.set_ollama_cloud_key(Some(KEY_CB.to_string()));
                    ran_cb.store(true, Ordering::SeqCst);
                }
            }),
        );
        *slot.lock().unwrap() = Some(engine.clone());
        let (rec_done_tx, rec_done_rx) = mpsc::channel();
        let eng_rec = engine.clone();
        let rec_thread = thread::spawn(move || {
            let _snap = eng_rec.record().unwrap();
            let _sent = rec_done_tx.send(());
        });
        rec_done_rx.recv_timeout(PATIENCE).unwrap();
        rec_thread.join().unwrap();
        assert!(
            callback_ran.load(Ordering::SeqCst),
            "setter ran inside Event::State while session lock held"
        );
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "Zed callback",
            "key set inside Event::State used for cleanup"
        );
        let auth_cb = format!("Bearer {KEY_CB}");
        assert!(
            stub.captured.lock().unwrap()[0].auth.as_deref() == Some(auth_cb.as_str()),
            "callback-installed key reached cloud stub"
        );
        *slot.lock().unwrap() = None;
        let _report = engine.shutdown();
    }

    #[test]
    fn a_slow_summary_never_holds_up_the_next_session() {
        let dir = TempDir::new().unwrap();
        let (summarizer, gate) = FakeSummarizer::gated();
        let fakes = Fakes {
            summarizer,
            ..Fakes::default()
        };
        let (engine, _rx) = fakes.open(library_config(&dir));
        for _ in 0..2 {
            let _recording = engine.record().unwrap();
            assert_eq!(
                engine.stop_and_wait(PATIENCE).unwrap(),
                "hello world",
                "text"
            );
        }
        let listed = engine.library();
        assert_eq!(
            listed.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["20261026-140309-2", "20261026-140309"],
            "both listed while the summaries wait"
        );
        assert!(
            listed.iter().all(|e| e.summary == "hello world"),
            "with their excerpts: {listed:?}"
        );
        drop(gate);
    }

    #[test]
    fn with_the_library_off_nothing_is_kept() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        let _recording = engine.record().unwrap();
        let _text = engine.stop_and_wait(PATIENCE).unwrap();
        assert_eq!(engine.library(), [], "nothing listed");
        assert!(!dir.path().join("library").exists(), "no library folder");
        assert_eq!(
            engine.library_transcript("20261026-140309"),
            Err(EngineError::NotInLibrary),
            "no transcript"
        );
    }

    #[test]
    fn an_id_outside_the_library_is_refused() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(library_config(&dir));
        write(&dir, "segments/transcript.txt", b"current");
        for id in ["../segments", "20261026-140309"] {
            assert_eq!(
                engine.library_transcript(id),
                Err(EngineError::NotInLibrary),
                "{id}"
            );
            assert_eq!(
                engine.library_copy(id),
                Err(EngineError::NotInLibrary),
                "{id}"
            );
        }
    }

    #[test]
    fn library_copy_puts_the_transcript_on_the_clipboard() {
        let dir = TempDir::new().unwrap();
        let board = RecordingClipboard::default();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(EngineConfig {
            clipboard: Some(Arc::new(board.clone())),
            ..library_config(&dir)
        });
        write(
            &dir,
            "library/20261026-090000/transcript.txt",
            b"kept words",
        );
        engine.library_copy("20261026-090000").unwrap();
        assert_eq!(*board.writes.lock().unwrap(), ["kept words"], "copied");
    }

    #[test]
    fn a_library_copy_the_clipboard_refuses_is_an_error() {
        struct Broken;
        impl Clipboard for Broken {
            fn write(&self, _text: &str) -> Result<(), PortError> {
                Err(PortError("pasteboard unavailable".to_string()))
            }
        }
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(EngineConfig {
            clipboard: Some(Arc::new(Broken)),
            ..library_config(&dir)
        });
        write(
            &dir,
            "library/20261026-090000/transcript.txt",
            b"kept words",
        );
        assert_eq!(
            engine.library_copy("20261026-090000"),
            Err(EngineError::Refused(DictationError::Clipboard(PortError(
                "pasteboard unavailable".to_string()
            )))),
            "refused"
        );
    }

    #[test]
    fn library_delete_moves_an_entry_to_the_trash_and_relists() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(library_config(&dir));
        let _recording = engine.record().unwrap();
        let _text = engine.stop_and_wait(PATIENCE).unwrap();
        let summarized = until(&rx, |s| s.library_revision == 3).unwrap();
        engine.library_delete("20261026-140309").unwrap();
        let relisted = until(&rx, |s| s.library_revision == 4).unwrap();
        assert_eq!(
            scriber_engine::Snapshot {
                revision: summarized.revision,
                library_revision: summarized.library_revision,
                ..relisted.clone()
            },
            summarized,
            "only the revisions move"
        );
        assert_eq!(engine.library(), [], "no longer listed");
        assert!(
            dir.path()
                .join("library-trash/20261026-140309/transcript.txt")
                .exists(),
            "held for Undo, whole"
        );
        assert!(!dir.path().join("Trash").exists(), "not in the Trash yet");
        let _finished = engine.act(Action::FinishDelete, "").unwrap();
        assert!(
            dir.path()
                .join("Trash/20261026-140309/transcript.txt")
                .exists(),
            "in the Trash, whole"
        );
        assert!(
            !dir.path().join("library/20261026-140309").exists(),
            "gone from the library"
        );
        assert!(
            !dir.path().join("library-trash/20261026-140309").exists(),
            "no longer held"
        );
        assert_eq!(
            engine.library_delete("20261026-140309"),
            Err(EngineError::NotInLibrary),
            "a second delete"
        );
    }

    #[test]
    fn several_entries_are_deleted_together_and_undone() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(library_config(&dir));
        for id in ["20261026-090000", "20261026-100000", "20261026-110000"] {
            put_entry(&dir, id, id, "words");
        }
        let ids = r#"["20261026-090000","20261026-110000"]"#;
        let deleted = engine.act(Action::DeleteEntries, ids).unwrap();
        assert_eq!(deleted.library_revision, 1, "relisted");
        let listed: Vec<String> = engine.library().into_iter().map(|e| e.id).collect();
        assert_eq!(listed, ["20261026-100000"], "the other one is left");
        assert!(
            dir.path()
                .join("library-trash/20261026-090000/entry.json")
                .exists()
                && dir
                    .path()
                    .join("library-trash/20261026-110000/entry.json")
                    .exists(),
            "both held"
        );
        let undone = engine.act(Action::UndoDelete, "").unwrap();
        assert_eq!(undone.library_revision, 2, "relisted again");
        let _state = until(&rx, |s| s.library_revision == 2).unwrap();
        assert_eq!(engine.library().len(), 3, "all three are back");
        assert!(
            !dir.path().join("library-trash/20261026-090000").exists(),
            "no longer held"
        );
        assert_eq!(
            engine.act(Action::UndoDelete, ""),
            Err(EngineError::Refused(DictationError::NothingToUndo)),
            "once"
        );
        assert!(!dir.path().join("Trash").exists(), "nothing in the Trash");
    }

    #[test]
    fn an_undo_never_replaces_an_entry_that_took_the_id_again() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(library_config(&dir));
        put_entry(&dir, "20261026-090000", "the first", "words");
        engine.library_delete("20261026-090000").unwrap();
        put_entry(&dir, "20261026-090000", "the second", "other words");
        assert_eq!(
            engine.act(Action::UndoDelete, ""),
            Err(EngineError::Refused(DictationError::UndoTaken(
                "20261026-090000".to_string()
            ))),
            "refused"
        );
        assert_eq!(engine.library()[0].summary, "the second", "kept");
        assert!(
            dir.path()
                .join("library-trash/20261026-090000/entry.json")
                .exists(),
            "the first is still held"
        );
    }

    #[test]
    fn a_delete_held_at_launch_goes_to_the_trash() {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "library-trash/20261026-090000/entry.json",
            br#"{"title":"2026-10-26 09:00:00","summary":"held"}"#,
        );
        write(&dir, "library-trash/notes/keep.txt", b"not an id");
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(library_config(&dir));
        assert!(
            dir.path().join("Trash/20261026-090000/entry.json").exists(),
            "on to the Trash"
        );
        assert!(
            dir.path().join("library-trash/notes/keep.txt").exists(),
            "what is not an id is left alone"
        );
        assert_eq!(engine.library(), [], "never listed");
    }

    #[test]
    fn old_entries_go_to_the_trash_at_launch_when_the_setting_says_so() {
        let dir = TempDir::new().unwrap();
        // The fake clock reads 2026-10-26 14:03:09; 30 days before it is
        // 2026-09-26 14:03:09.
        write(&dir, "settings.json", br#"{"trash_after_days":30}"#);
        for (id, title) in [
            ("20260926-140308", "2026-09-26 14:03:08"),
            ("20260926-140309", "2026-09-26 14:03:09"),
        ] {
            write(
                &dir,
                &format!("library/{id}/entry.json"),
                json!({"title": title, "summary": "old"})
                    .to_string()
                    .as_bytes(),
            );
        }
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(library_config(&dir));
        let listed: Vec<String> = engine.library().into_iter().map(|e| e.id).collect();
        assert_eq!(listed, ["20260926-140309"], "exactly 30 days old stays");
        assert!(
            dir.path().join("Trash/20260926-140308/entry.json").exists(),
            "a second older goes to the Trash"
        );
        assert_eq!(engine.settings().trash_after_days, 30, "answered");
    }

    #[test]
    fn library_delete_refuses_what_the_library_does_not_list() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(library_config(&dir));
        write(&dir, "segments/entry.json", b"{}");
        write(
            &dir,
            "library/20261026-090000/transcript.txt",
            b"no entry.json",
        );
        for id in ["../segments", "20261026-090000", "20261026-140309"] {
            assert_eq!(
                engine.library_delete(id),
                Err(EngineError::NotInLibrary),
                "{id}"
            );
        }
        assert!(
            dir.path()
                .join("library/20261026-090000/transcript.txt")
                .exists(),
            "kept"
        );
        assert!(!dir.path().join("Trash").exists(), "nothing trashed");
    }

    #[test]
    fn library_delete_with_the_library_off_or_shut_down_is_refused() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        write(
            &dir,
            "library/20261026-090000/entry.json",
            br#"{"title":"2026-10-26 09:00:00","summary":"kept"}"#,
        );
        let (engine, _rx) = fakes.open(config(&dir));
        assert_eq!(
            engine.library_delete("20261026-090000"),
            Err(EngineError::NotInLibrary),
            "library off"
        );
        let _off = engine.shutdown();
        let (on, _on_rx) = fakes.open(library_config(&dir));
        let _report = on.shutdown();
        assert_eq!(
            on.library_delete("20261026-090000"),
            Err(EngineError::ShutDown),
            "shut down"
        );
        assert!(
            dir.path()
                .join("library/20261026-090000/entry.json")
                .exists(),
            "kept"
        );
    }

    #[test]
    fn a_library_delete_the_trash_refuses_is_an_error() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes {
            trash_broken: true,
            ..Fakes::default()
        };
        let (engine, _rx) = fakes.open(library_config(&dir));
        write(
            &dir,
            "library/20261026-090000/entry.json",
            br#"{"title":"2026-10-26 09:00:00","summary":"kept"}"#,
        );
        assert_eq!(engine.library_delete("20261026-090000"), Ok(()), "held");
        assert_eq!(
            engine.act(Action::FinishDelete, ""),
            Err(EngineError::Refused(DictationError::Trash(PortError(
                "the Trash is unavailable".to_string()
            )))),
            "refused"
        );
        assert!(
            dir.path()
                .join("library-trash/20261026-090000/entry.json")
                .exists(),
            "still held, never lost"
        );
        let _undone = engine.act(Action::UndoDelete, "").unwrap();
        assert_eq!(engine.library().len(), 1, "and can still be undone");
    }

    fn put_entry(dir: &TempDir, id: &str, summary: &str, transcript: &str) {
        write(
            dir,
            &format!("library/{id}/entry.json"),
            json!({"title": "2026-10-26 09:00:00", "summary": summary})
                .to_string()
                .as_bytes(),
        );
        write(
            dir,
            &format!("library/{id}/transcript.txt"),
            transcript.as_bytes(),
        );
    }

    #[test]
    fn library_search_finds_summaries_and_transcripts() {
        let dir = TempDir::new().unwrap();
        put_entry(&dir, "20261026-090000", "Budget review", "Numbers.");
        put_entry(&dir, "20261026-100000", "Standup", "The budget\nis fine.");
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(library_config(&dir));
        let ids = |q: &str| -> Vec<String> {
            engine.library_search(q).into_iter().map(|e| e.id).collect()
        };
        assert_eq!(
            ids("BUDGET"),
            ["20261026-100000", "20261026-090000"],
            "both"
        );
        assert_eq!(ids("budget is"), ["20261026-100000"], "transcript");
        assert_eq!(ids("nothing"), Vec::<String>::new(), "none");
        assert_eq!(ids(""), ids(" "), "blank is all");
        assert_eq!(engine.library().len(), 2, "library lists all");
        let _off = engine.shutdown();
        let (off, _off_rx) = fakes.open(config(&dir));
        assert_eq!(off.library_search(""), [], "library off");
    }

    #[test]
    fn library_rename_names_an_entry_and_relists() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(library_config(&dir));
        let _recording = engine.record().unwrap();
        let _text = engine.stop_and_wait(PATIENCE).unwrap();
        let summarized = until(&rx, |s| s.library_revision == 3).unwrap();
        engine
            .library_rename("20261026-140309", "  Board\n notes ")
            .unwrap();
        let relisted = until(&rx, |s| s.library_revision == 4).unwrap();
        assert_eq!(
            scriber_engine::Snapshot {
                revision: summarized.revision,
                library_revision: summarized.library_revision,
                ..relisted
            },
            summarized,
            "only the revisions move"
        );
        assert_eq!(
            engine
                .library()
                .into_iter()
                .map(|e| e.summary)
                .collect::<Vec<_>>(),
            ["Board notes"],
            "listed by its name"
        );
        let entry: Value = serde_json::from_slice(
            &std::fs::read(dir.path().join("library/20261026-140309/entry.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(entry["summary_source"], "user", "named by the user");
        assert_eq!(
            engine.library_rename("20261026-140309", " "),
            Err(EngineError::Refused(DictationError::EmptyName)),
            "blank"
        );
        assert_eq!(
            engine.library_rename("20261026-150000", "x"),
            Err(EngineError::NotInLibrary),
            "missing"
        );
        let _report = engine.shutdown();
        assert_eq!(
            engine.library_rename("20261026-140309", "x"),
            Err(EngineError::ShutDown),
            "shut down"
        );
    }

    #[test]
    fn library_export_writes_markdown_where_asked() {
        let dir = TempDir::new().unwrap();
        let out = TempDir::new().unwrap();
        put_entry(&dir, "20261026-090000", "Budget review", "Numbers.\n");
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(library_config(&dir));
        let path = out.path().join("Budget review.md");
        let path = path.to_str().unwrap();
        engine.library_export("20261026-090000", path).unwrap();
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "# Budget review\n\nNumbers.\n",
            "the markdown"
        );
        assert_eq!(
            engine.library_export("20261026-090000", "notes.md"),
            Err(EngineError::Refused(DictationError::ExportPath)),
            "relative"
        );
        assert_eq!(
            engine.library_export("20261026-100000", path),
            Err(EngineError::NotInLibrary),
            "missing"
        );
        let blocked = out.path().join("file.md");
        std::fs::write(&blocked, b"x").unwrap();
        let inside = blocked.join("x.md");
        assert!(
            matches!(
                engine.library_export("20261026-090000", inside.to_str().unwrap()),
                Err(EngineError::Refused(DictationError::Export(_)))
            ),
            "unwritable"
        );
    }

    #[test]
    fn library_reveal_shows_the_entry_folder_with_open_dash_r() {
        let dir = TempDir::new().unwrap();
        let bin = TempDir::new().unwrap();
        let (stub, log) = editor(&bin, 0);
        put_entry(&dir, "20261026-090000", "Budget review", "Numbers.");
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(EngineConfig {
            editor: stub,
            ..library_config(&dir)
        });
        engine.library_reveal("20261026-090000").unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!(
                "-R\n{}\n",
                dir.path().join("library/20261026-090000").display()
            ),
            "open -R <folder>"
        );
        std::fs::remove_file(&log).unwrap();
        assert_eq!(
            engine.library_reveal("20261026-100000"),
            Err(EngineError::NotInLibrary),
            "missing"
        );
        assert!(!log.exists(), "open never ran");
        let failing = TempDir::new().unwrap();
        let (bad, _bad_log) = editor(&failing, 1);
        let (refused, _refused_rx) = fakes.open(EngineConfig {
            editor: bad,
            ..library_config(&dir)
        });
        assert_eq!(
            refused.library_reveal("20261026-090000"),
            Err(EngineError::Refused(DictationError::Reveal(PortError(
                "open failed (exit status: 1): nope".to_string()
            )))),
            "the opener's failure"
        );
    }

    /// The default glossary's absolute path in `dir`.
    fn default_vocabulary(dir: &TempDir) -> String {
        dir.path()
            .join("vocabulary.txt")
            .to_string_lossy()
            .into_owned()
    }

    /// The default learned list's absolute path in `dir`.
    fn default_learned(dir: &TempDir) -> String {
        dir.path()
            .join("learned.txt")
            .to_string_lossy()
            .into_owned()
    }

    /// The default model folder's absolute path in `dir`.
    fn default_model(dir: &TempDir) -> String {
        dir.path().join("models").to_string_lossy().into_owned()
    }

    fn saved(dir: &TempDir) -> String {
        std::fs::read_to_string(dir.path().join("settings.json")).unwrap()
    }

    /// The model log's lines, parsed.
    fn model_log(dir: &TempDir) -> Vec<Value> {
        std::fs::read_to_string(dir.path().join("model-log.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The menu bar log's lines, parsed.
    fn menubar_log(dir: &TempDir) -> Vec<Value> {
        std::fs::read_to_string(dir.path().join("menubar-log.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn toggle_starts_recording_from_idle_ready_and_finished() {
        let dir = TempDir::new().unwrap();
        let (engine, rx) = Fakes::default().open(config(&dir));
        let idle = engine.state();
        assert_eq!(idle.phase, Phase::Idle, "idle");
        let recording = engine.toggle().unwrap();
        assert_eq!(recording.phase, Phase::Recording, "idle -> recording");
        assert!(recording.revision > idle.revision, "revision grew");

        // A second press is Done: the session transcribes, then finishes.
        let transcribing = engine.toggle().unwrap();
        assert_eq!(transcribing.phase, Phase::Transcribing, "recording -> done");
        assert!(transcribing.revision > recording.revision, "revision grew");
        let finished = until(&rx, |s| s.phase == Phase::Finished).unwrap();
        assert_eq!(finished.phase, Phase::Finished, "finished after the job");

        let again = engine.toggle().unwrap();
        assert_eq!(
            (again.phase, again.recorded_ms),
            (Phase::Recording, 0),
            "finished -> a new recording session"
        );
        assert!(again.revision > finished.revision, "revision grew");

        // Discard from recording is Ready; the toggle records at once.
        let ready = engine.act(Action::Discard, "").unwrap();
        assert_eq!(ready.phase, Phase::Ready, "ready");
        let started = engine.toggle().unwrap();
        assert_eq!(started.phase, Phase::Recording, "ready -> recording");
        assert!(started.revision > ready.revision, "revision grew");
    }

    #[test]
    fn toggle_resumes_a_paused_session() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let _recording = engine.record().unwrap();
        let paused = engine.act(Action::Pause, "").unwrap();
        assert_eq!(paused.phase, Phase::Paused, "paused");
        let resumed = engine.toggle().unwrap();
        assert_eq!(
            resumed.phase,
            Phase::Recording,
            "paused -> recording (resume)"
        );
        assert!(resumed.revision > paused.revision, "revision grew");
    }

    #[test]
    fn toggle_does_nothing_while_transcribing() {
        let dir = TempDir::new().unwrap();
        let (transcriber, gate) = FakeTranscriber::default().gated();
        let fakes = Fakes::with(transcriber);
        let (engine, _rx) = fakes.open(config(&dir));
        let _recording = engine.record().unwrap();
        let done = engine.act(Action::Done, "").unwrap();
        assert_eq!(done.phase, Phase::Transcribing, "transcribing");
        let before = engine.state();
        assert_eq!(before.phase, Phase::Transcribing, "still transcribing");
        let after = engine.toggle().unwrap();
        assert_eq!(after.phase, Phase::Transcribing, "nothing");
        assert_eq!(after.revision, before.revision, "revision unchanged");
        let line = menubar_log(&dir).pop().unwrap();
        assert_eq!(line["toggle"], "nothing", "logged");
        assert_eq!(line["outcome"], "nothing", "logged");
        assert_eq!(line["phase"], "transcribing", "logged");
        assert_eq!(line["action"], Value::Null, "no action");
        let _opened = gate.send(());
    }

    #[test]
    fn toggle_does_nothing_on_a_failed_session() {
        let dir = TempDir::new().unwrap();
        write(&dir, "segments/segment-0000.wav", b"RIFF");
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let before = engine.state();
        assert_eq!(before.phase, Phase::Failed, "failed");
        let after = engine.toggle().unwrap();
        assert_eq!(after.phase, Phase::Failed, "nothing");
        assert_eq!(after.revision, before.revision, "revision unchanged");
        assert!(engine.retry().is_ok(), "the failed slot is still retryable");
    }

    #[test]
    fn a_refused_toggle_is_logged_with_the_engine_sentence() {
        let dir = TempDir::new().unwrap();
        let model = dir.path().join("missing.bin");
        let fakes = Fakes::with(FakeTranscriber {
            model: Some(model),
            ..FakeTranscriber::default()
        });
        let (engine, _rx) = fakes.open(config(&dir));
        let err = engine.toggle().unwrap_err();
        assert!(
            matches!(err, EngineError::Refused(DictationError::ModelMissing(_))),
            "refused: {err}"
        );
        let line = menubar_log(&dir).pop().unwrap();
        assert_eq!(line["toggle"], "record", "logged");
        assert_eq!(line["outcome"], "refused", "logged");
        assert_eq!(line["error"], err.to_string(), "the engine's sentence");
        assert_eq!(line["phase_after"], "idle", "the phase before, unchanged");
    }

    #[test]
    fn toggle_after_shutdown_fails_in_every_phase() {
        let dir = TempDir::new().unwrap();
        write(&dir, "segments/segment-0000.wav", b"RIFF");
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(engine.state().phase, Phase::Failed, "failed");
        let _report = engine.shutdown();
        assert_eq!(engine.toggle(), Err(EngineError::ShutDown), "refused");
        let line = menubar_log(&dir).pop().unwrap();
        assert_eq!(line["outcome"], "failed", "logged");
        assert_eq!(line["error"], "The engine has shut down.", "the sentence");
    }

    /// A press that does nothing in `phase` writes the pinned `pause` line.
    fn nothing_press(engine: &Engine, dir: &TempDir, phase: &str) {
        let before = engine.state();
        let after = engine.press_pause().unwrap();
        assert_eq!(after.phase, before.phase, "{phase}: phase unchanged");
        assert_eq!(
            after.revision, before.revision,
            "{phase}: revision unchanged"
        );
        assert_eq!(
            menubar_log(dir).pop().unwrap(),
            json!({
                "event": "pause",
                "phase": phase,
                "action": null,
                "outcome": "nothing",
                "error": null,
                "phase_after": phase
            }),
            "{phase}: logged"
        );
    }

    #[test]
    fn the_pause_shortcut_pauses_and_resumes() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let _recording = engine.record().unwrap();
        let paused = engine.press_pause().unwrap();
        assert_eq!(paused.phase, Phase::Paused, "recording -> paused");
        assert_eq!(
            menubar_log(&dir).pop().unwrap(),
            json!({
                "event": "pause",
                "phase": "recording",
                "action": "pause",
                "outcome": "ok",
                "error": null,
                "phase_after": "paused"
            }),
            "the pause line"
        );
        let resumed = engine.press_pause().unwrap();
        assert_eq!(resumed.phase, Phase::Recording, "paused -> recording");
        assert!(resumed.revision > paused.revision, "revision grew");
        assert_eq!(
            menubar_log(&dir).pop().unwrap(),
            json!({
                "event": "pause",
                "phase": "paused",
                "action": "resume",
                "outcome": "ok",
                "error": null,
                "phase_after": "recording"
            }),
            "the resume line"
        );
    }

    #[test]
    fn the_pause_shortcut_does_nothing_in_every_other_phase() {
        let dir = TempDir::new().unwrap();
        let (idle, _idle_rx) = Fakes::default().open(config(&dir));
        nothing_press(&idle, &dir, "idle");

        let ready_dir = TempDir::new().unwrap();
        let (ready, _ready_rx) = Fakes::default().open(config(&ready_dir));
        let _ready_recording = ready.record().unwrap();
        let _ready = ready.act(Action::Discard, "").unwrap();
        nothing_press(&ready, &ready_dir, "ready");

        let transcribing_dir = TempDir::new().unwrap();
        let (transcriber, gate) = FakeTranscriber::default().gated();
        let (transcribing, _transcribing_rx) =
            Fakes::with(transcriber).open(config(&transcribing_dir));
        let _transcribing_recording = transcribing.record().unwrap();
        let done = transcribing.act(Action::Done, "").unwrap();
        assert_eq!(done.phase, Phase::Transcribing, "transcribing");
        nothing_press(&transcribing, &transcribing_dir, "transcribing");
        let _opened = gate.send(());

        let finished_dir = TempDir::new().unwrap();
        let (finished, _finished_rx) = Fakes::default().open(config(&finished_dir));
        let _finished_recording = finished.record().unwrap();
        assert_eq!(finished.stop_and_wait(PATIENCE).unwrap(), "hello world");
        nothing_press(&finished, &finished_dir, "finished");

        let failed_dir = TempDir::new().unwrap();
        write(&failed_dir, "segments/segment-0000.wav", b"RIFF");
        let (failed, _failed_rx) = Fakes::default().open(config(&failed_dir));
        assert_eq!(failed.state().phase, Phase::Failed, "failed");
        nothing_press(&failed, &failed_dir, "failed");
    }

    #[test]
    fn a_refused_pause_press_is_logged_with_the_engine_sentence() {
        let dir = TempDir::new().unwrap();
        let model = dir.path().join("model.bin");
        std::fs::write(&model, b"model").unwrap();
        let fakes = Fakes::with(FakeTranscriber {
            model: Some(model.clone()),
            ..FakeTranscriber::default()
        });
        let (engine, _rx) = fakes.open(config(&dir));
        let _recording = engine.record().unwrap();
        let paused = engine.act(Action::Pause, "").unwrap();
        assert_eq!(paused.phase, Phase::Paused, "paused");
        std::fs::remove_file(&model).unwrap();
        let err = engine.press_pause().unwrap_err();
        assert!(
            matches!(err, EngineError::Refused(DictationError::ModelMissing(_))),
            "refused: {err}"
        );
        assert_eq!(engine.state().phase, Phase::Paused, "still paused");
        assert_eq!(
            menubar_log(&dir).pop().unwrap(),
            json!({
                "event": "pause",
                "phase": "paused",
                "action": "resume",
                "outcome": "refused",
                "error": err.to_string(),
                "phase_after": "paused"
            }),
            "the refused resume line"
        );
    }

    #[test]
    fn a_pause_press_after_shutdown_fails_in_every_phase() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let _report = engine.shutdown();
        assert_eq!(engine.press_pause(), Err(EngineError::ShutDown), "refused");
        assert_eq!(
            menubar_log(&dir).pop().unwrap(),
            json!({
                "event": "pause",
                "phase": "idle",
                "action": null,
                "outcome": "failed",
                "error": "The engine has shut down.",
                "phase_after": "idle"
            }),
            "logged"
        );
    }

    #[test]
    fn the_pause_accelerator_follows_the_saved_shortcut() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(
            engine.pause_accelerator(),
            Some("Alt+Super+KeyP".to_string()),
            "the default"
        );
        let saved = engine
            .set_settings(Settings {
                pause_shortcut: "Opt+Cmd+Q".to_string(),
                ..engine.settings()
            })
            .unwrap();
        assert_eq!(saved.pause_shortcut, "Opt+Cmd+Q", "saved");
        assert_eq!(
            engine.pause_accelerator(),
            Some("Alt+Super+KeyQ".to_string()),
            "after the save"
        );
    }

    #[test]
    fn a_toggle_on_the_pause_chord_leaves_no_pause_accelerator() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"toggle_shortcut":"Opt+Cmd+P"}"#);
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(engine.pause_accelerator(), None, "no second shortcut");
    }

    #[test]
    fn a_commands_snapshot_is_delivered_as_an_event() {
        let dir = TempDir::new().unwrap();
        let (engine, rx) = Fakes::default().open(config(&dir));
        let _recording = engine.record().unwrap();
        while rx.try_recv().is_ok() {}
        let answered = engine.act(Action::Pause, "").unwrap();
        assert_eq!(answered.phase, Phase::Paused, "paused");
        let delivered = until(&rx, |s| s.phase == Phase::Paused).unwrap();
        assert_eq!(
            delivered, answered,
            "the same snapshot, on the caller's thread"
        );
    }

    #[test]
    fn the_toggle_accelerator_follows_the_saved_shortcut() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(engine.toggle_accelerator(), "Alt+Super+KeyD", "the default");
        let saved = engine
            .set_settings(Settings {
                toggle_shortcut: "Opt+Cmd+K".to_string(),
                ..engine.settings()
            })
            .unwrap();
        assert_eq!(saved.toggle_shortcut, "Opt+Cmd+K", "saved");
        assert_eq!(
            engine.toggle_accelerator(),
            "Alt+Super+KeyK",
            "after the save"
        );
    }

    #[test]
    fn settings_round_trip_through_the_data_folder() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        let defaults = Settings {
            summaries: true,
            library_open: true,
            vocabulary: default_vocabulary(&dir),
            cleanup: false,
            summary_model: DEFAULT_SUMMARY_MODEL.to_string(),
            cleanup_model: DEFAULT_SUMMARY_MODEL.to_string(),
            library_width: 220,
            input_device: String::new(),
            silence_split_ms: 0,
            keep_segments: false,
            learned_vocabulary: default_learned(&dir),
            model_folder: default_model(&dir),
            toggle_shortcut: "Opt+Cmd+D".to_string(),
            pause_shortcut: "Opt+Cmd+P".to_string(),
            copy_sound: true,
            trash_after_days: 0,
            paste_into_app: false,
            paste_permission: false,
            cleanup_backend: scriber_engine::CleanupBackend::Ollama,
            meeting_consent: false,
        };
        assert_eq!(engine.settings(), defaults, "the defaults");
        let off = Settings {
            summaries: false,
            ..defaults.clone()
        };
        assert_eq!(engine.set_settings(off.clone()), Ok(off.clone()), "saved");
        assert_eq!(engine.settings(), off, "read back");
        assert_eq!(
            saved(&dir),
            r#"{"summaries":false,"library_open":true,"vocabulary":"","cleanup":false,"summary_model":"","cleanup_model":"","library_width":220,"input_device":"","silence_split_ms":0,"keep_segments":false,"learned_vocabulary":"","model_folder":"","toggle_shortcut":"Opt+Cmd+D","pause_shortcut":"Opt+Cmd+P","copy_sound":true,"paste_into_app":false}"#,
            "snake_case on disk, the default glossary as empty"
        );
        let _report = engine.shutdown();
        assert_eq!(
            engine.set_settings(defaults),
            Err(EngineError::ShutDown),
            "refused after shutdown"
        );
        assert_eq!(engine.settings(), off, "still readable after shutdown");
    }

    #[test]
    fn settings_json_owns_keep_segments() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"keep_segments":true}"#);
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let off = Settings {
            keep_segments: false,
            summaries: false,
            ..engine.settings()
        };
        let back = engine.set_settings(off).unwrap();
        assert!(back.keep_segments, "returned");
        assert!(engine.settings().keep_segments, "read back");
        assert!(!back.summaries, "the other keys are saved");
        assert!(
            saved(&dir)
                .ends_with(r#""keep_segments":true,"learned_vocabulary":"","model_folder":"","toggle_shortcut":"Opt+Cmd+D","pause_shortcut":"Opt+Cmd+P","copy_sound":true,"paste_into_app":false}"#),
            "on disk, before the learned list's default"
        );
    }

    #[test]
    fn a_settings_change_cannot_turn_keep_segments_on() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let on = Settings {
            keep_segments: true,
            ..engine.settings()
        };
        assert!(!engine.set_settings(on).unwrap().keep_segments, "returned");
        assert!(!engine.settings().keep_segments, "read back");
        assert!(
            saved(&dir)
                .ends_with(r#""keep_segments":false,"learned_vocabulary":"","model_folder":"","toggle_shortcut":"Opt+Cmd+D","pause_shortcut":"Opt+Cmd+P","copy_sound":true,"paste_into_app":false}"#),
            "on disk, before the learned list's default"
        );
    }

    #[test]
    fn copy_sound_is_replaced_like_summaries() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let off = Settings {
            copy_sound: false,
            trash_after_days: 0,
            paste_into_app: false,
            paste_permission: false,
            cleanup_backend: scriber_engine::CleanupBackend::Ollama,
            meeting_consent: false,
            ..engine.settings()
        };
        let _saved = engine.set_settings(off).unwrap();
        assert!(!engine.settings().copy_sound, "read back");
        assert!(
            saved(&dir).ends_with(",\"copy_sound\":false,\"paste_into_app\":false}"),
            "stored false: {}",
            saved(&dir)
        );
        assert!(
            !saved(&dir).contains("\"copy_sound\":true"),
            "the old value is replaced"
        );
    }

    #[test]
    fn keep_segments_keeps_each_part_on_disk() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"keep_segments":true}"#);
        let (engine, _rx) = Fakes::default().open(library_config(&dir));
        let _recording = engine.record().unwrap();
        assert_eq!(engine.stop_and_wait(PATIENCE).unwrap(), "hello world");
        let kept = std::fs::read(
            dir.path()
                .join("library/20261026-140309/segments/segment-0000.wav"),
        )
        .unwrap();
        assert_eq!(&kept[..4], b"RIFF", "a WAV file");
        assert_eq!(kept.len(), 44 + 2 * 16_000, "one second of 16-bit PCM");
        assert!(
            !dir.path().join("segments/segment-0000.wav").exists(),
            "the source is removed"
        );
    }

    #[test]
    fn the_library_width_passes_through_and_is_clamped() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let wide = |library_width| Settings {
            library_width,
            ..engine.settings()
        };
        assert_eq!(engine.set_settings(wide(300)).unwrap().library_width, 300);
        assert_eq!(engine.settings().library_width, 300, "read back");
        assert_eq!(engine.set_settings(wide(5000)).unwrap().library_width, 440);
    }

    #[test]
    fn settings_that_cannot_be_saved_are_an_error() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        std::fs::create_dir_all(dir.path().join("settings.json")).unwrap();
        let saved = engine.set_settings(Settings {
            summaries: false,
            library_open: false,
            vocabulary: String::new(),
            cleanup: false,
            summary_model: DEFAULT_SUMMARY_MODEL.to_string(),
            cleanup_model: DEFAULT_SUMMARY_MODEL.to_string(),
            library_width: 220,
            input_device: String::new(),
            silence_split_ms: 0,
            keep_segments: false,
            learned_vocabulary: String::new(),
            model_folder: String::new(),
            toggle_shortcut: "Opt+Cmd+D".to_string(),
            pause_shortcut: "Opt+Cmd+P".to_string(),
            copy_sound: true,
            trash_after_days: 0,
            paste_into_app: false,
            paste_permission: false,
            cleanup_backend: scriber_engine::CleanupBackend::Ollama,
            meeting_consent: false,
        });
        assert!(
            matches!(&saved, Err(EngineError::Settings(_))),
            "an error: {saved:?}"
        );
    }

    #[test]
    fn the_editor_is_macos_open_by_default() {
        assert_eq!(
            EngineConfig::new("/data").editor,
            PathBuf::from("/usr/bin/open"),
            "editor"
        );
    }

    #[test]
    fn a_vocabulary_path_is_saved_and_an_empty_one_keeps_it() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        let elsewhere = Settings {
            summaries: true,
            library_open: true,
            vocabulary: "/x/terms.txt".to_string(),
            cleanup: false,
            summary_model: DEFAULT_SUMMARY_MODEL.to_string(),
            cleanup_model: DEFAULT_SUMMARY_MODEL.to_string(),
            library_width: 220,
            input_device: String::new(),
            silence_split_ms: 0,
            keep_segments: false,
            learned_vocabulary: default_learned(&dir),
            model_folder: default_model(&dir),
            toggle_shortcut: "Opt+Cmd+D".to_string(),
            pause_shortcut: "Opt+Cmd+P".to_string(),
            copy_sound: true,
            trash_after_days: 0,
            paste_into_app: false,
            paste_permission: false,
            cleanup_backend: scriber_engine::CleanupBackend::Ollama,
            meeting_consent: false,
        };
        assert_eq!(
            engine.set_settings(elsewhere.clone()),
            Ok(elsewhere.clone()),
            "saved"
        );
        assert_eq!(engine.settings().vocabulary, "/x/terms.txt", "read back");
        assert!(
            saved(&dir).contains(r#""vocabulary":"/x/terms.txt""#),
            "on disk"
        );
        let unknown = Settings {
            summaries: false,
            library_open: true,
            vocabulary: String::new(),
            cleanup: false,
            summary_model: DEFAULT_SUMMARY_MODEL.to_string(),
            cleanup_model: DEFAULT_SUMMARY_MODEL.to_string(),
            library_width: 220,
            input_device: String::new(),
            silence_split_ms: 0,
            keep_segments: false,
            learned_vocabulary: String::new(),
            model_folder: String::new(),
            toggle_shortcut: "Opt+Cmd+D".to_string(),
            pause_shortcut: "Opt+Cmd+P".to_string(),
            copy_sound: true,
            trash_after_days: 0,
            paste_into_app: false,
            paste_permission: false,
            cleanup_backend: scriber_engine::CleanupBackend::Ollama,
            meeting_consent: false,
        };
        let kept = Settings {
            summaries: false,
            ..elsewhere
        };
        assert_eq!(engine.set_settings(unknown), Ok(kept.clone()), "kept");
        assert_eq!(engine.settings(), kept, "read back");
    }

    #[test]
    fn the_default_vocabulary_path_is_saved_as_empty() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        let _: Settings = engine
            .set_settings(Settings {
                summaries: true,
                library_open: true,
                vocabulary: "/x/terms.txt".to_string(),
                cleanup: false,
                summary_model: DEFAULT_SUMMARY_MODEL.to_string(),
                cleanup_model: DEFAULT_SUMMARY_MODEL.to_string(),
                library_width: 220,
                input_device: String::new(),
                silence_split_ms: 0,
                keep_segments: false,
                learned_vocabulary: String::new(),
                model_folder: String::new(),
                toggle_shortcut: "Opt+Cmd+D".to_string(),
                pause_shortcut: "Opt+Cmd+P".to_string(),
                copy_sound: true,
                trash_after_days: 0,
                paste_into_app: false,
                paste_permission: false,
                cleanup_backend: scriber_engine::CleanupBackend::Ollama,
                meeting_consent: false,
            })
            .unwrap();
        let back = engine
            .set_settings(Settings {
                summaries: true,
                library_open: true,
                vocabulary: default_vocabulary(&dir),
                cleanup: false,
                summary_model: DEFAULT_SUMMARY_MODEL.to_string(),
                cleanup_model: DEFAULT_SUMMARY_MODEL.to_string(),
                library_width: 220,
                input_device: String::new(),
                silence_split_ms: 0,
                keep_segments: false,
                learned_vocabulary: String::new(),
                model_folder: String::new(),
                toggle_shortcut: "Opt+Cmd+D".to_string(),
                pause_shortcut: "Opt+Cmd+P".to_string(),
                copy_sound: true,
                trash_after_days: 0,
                paste_into_app: false,
                paste_permission: false,
                cleanup_backend: scriber_engine::CleanupBackend::Ollama,
                meeting_consent: false,
            })
            .unwrap();
        assert_eq!(back.vocabulary, default_vocabulary(&dir), "answered");
        assert!(saved(&dir).contains(r#""vocabulary":"""#), "stored empty");
        assert_eq!(
            engine.settings().vocabulary,
            default_vocabulary(&dir),
            "read back"
        );
    }

    #[test]
    fn a_relative_vocabulary_path_is_the_default_and_dropped_on_save() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"vocabulary":"terms.txt"}"#);
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        assert_eq!(
            engine.settings().vocabulary,
            default_vocabulary(&dir),
            "the default"
        );
        let _: Settings = engine
            .set_settings(Settings {
                summaries: true,
                library_open: true,
                vocabulary: String::new(),
                cleanup: false,
                summary_model: DEFAULT_SUMMARY_MODEL.to_string(),
                cleanup_model: DEFAULT_SUMMARY_MODEL.to_string(),
                library_width: 220,
                input_device: String::new(),
                silence_split_ms: 0,
                keep_segments: false,
                learned_vocabulary: String::new(),
                model_folder: String::new(),
                toggle_shortcut: "Opt+Cmd+D".to_string(),
                pause_shortcut: "Opt+Cmd+P".to_string(),
                copy_sound: true,
                trash_after_days: 0,
                paste_into_app: false,
                paste_permission: false,
                cleanup_backend: scriber_engine::CleanupBackend::Ollama,
                meeting_consent: false,
            })
            .unwrap();
        assert!(saved(&dir).contains(r#""vocabulary":"""#), "discarded");
    }

    #[test]
    fn the_learned_vocabulary_defaults_to_the_data_folder_and_is_absolute() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(
            engine.settings().learned_vocabulary,
            default_learned(&dir),
            "no file"
        );
        assert!(
            engine.settings().learned_vocabulary.starts_with('/'),
            "absolute"
        );
    }

    #[test]
    fn the_learned_vocabulary_in_the_settings_is_answered() {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"learned_vocabulary":"/x/learned.txt"}"#,
        );
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(
            engine.settings().learned_vocabulary,
            "/x/learned.txt",
            "configured"
        );
    }

    #[test]
    fn a_relative_learned_vocabulary_path_is_the_default() {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"learned_vocabulary":"learned.txt"}"#,
        );
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(
            engine.settings().learned_vocabulary,
            default_learned(&dir),
            "the default"
        );
    }

    #[test]
    fn a_learned_vocabulary_path_is_saved_and_an_empty_one_keeps_it() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let elsewhere = Settings {
            learned_vocabulary: "/x/learned.txt".to_string(),
            ..engine.settings()
        };
        assert_eq!(
            engine.set_settings(elsewhere.clone()),
            Ok(elsewhere),
            "saved"
        );
        assert_eq!(
            engine.settings().learned_vocabulary,
            "/x/learned.txt",
            "read back"
        );
        assert!(
            saved(&dir).contains(r#""learned_vocabulary":"/x/learned.txt""#),
            "on disk"
        );
        let unknown = Settings {
            summaries: false,
            learned_vocabulary: String::new(),
            ..engine.settings()
        };
        let back = engine.set_settings(unknown).unwrap();
        assert_eq!(
            back.learned_vocabulary, "/x/learned.txt",
            "'' keeps the saved path"
        );
        assert_eq!(engine.settings().learned_vocabulary, "/x/learned.txt");
    }

    #[test]
    fn the_default_learned_vocabulary_path_is_saved_as_empty() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let _: Settings = engine
            .set_settings(Settings {
                learned_vocabulary: "/x/learned.txt".to_string(),
                ..engine.settings()
            })
            .unwrap();
        let back = engine
            .set_settings(Settings {
                learned_vocabulary: default_learned(&dir),
                ..engine.settings()
            })
            .unwrap();
        assert_eq!(back.learned_vocabulary, default_learned(&dir), "answered");
        assert!(
            saved(&dir).contains(r#""learned_vocabulary":"""#),
            "stored empty"
        );
        assert_eq!(
            engine.settings().learned_vocabulary,
            default_learned(&dir),
            "read back"
        );
    }

    #[test]
    fn a_relative_learned_vocabulary_path_is_written_verbatim_and_dropped_on_read() {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"learned_vocabulary":"learned.txt"}"#,
        );
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(
            engine.settings().learned_vocabulary,
            default_learned(&dir),
            "the default"
        );
        let _: Settings = engine
            .set_settings(Settings {
                learned_vocabulary: "terms.txt".to_string(),
                ..engine.settings()
            })
            .unwrap();
        assert!(
            saved(&dir).contains(r#""learned_vocabulary":"terms.txt""#),
            "written verbatim"
        );
        assert_eq!(
            engine.settings().learned_vocabulary,
            default_learned(&dir),
            "read back as the default"
        );
    }

    #[test]
    fn the_model_folder_defaults_to_the_data_folder_and_is_absolute() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(
            engine.settings().model_folder,
            default_model(&dir),
            "no file"
        );
        assert!(engine.settings().model_folder.starts_with('/'), "absolute");
    }

    #[test]
    fn the_model_folder_in_the_settings_is_answered() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"model_folder":"/x/models"}"#);
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(engine.settings().model_folder, "/x/models", "configured");
    }

    #[test]
    fn a_relative_model_folder_is_the_default() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"model_folder":"models"}"#);
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(
            engine.settings().model_folder,
            default_model(&dir),
            "the default"
        );
    }

    #[test]
    fn a_model_folder_path_is_saved_and_an_empty_one_keeps_it() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let elsewhere = Settings {
            model_folder: "/x/models".to_string(),
            ..engine.settings()
        };
        assert_eq!(
            engine.set_settings(elsewhere.clone()),
            Ok(elsewhere),
            "saved"
        );
        assert_eq!(engine.settings().model_folder, "/x/models", "read back");
        assert!(
            saved(&dir).contains(r#""model_folder":"/x/models""#),
            "on disk"
        );
        let unknown = Settings {
            model_folder: String::new(),
            ..engine.settings()
        };
        let back = engine.set_settings(unknown).unwrap();
        assert_eq!(back.model_folder, "/x/models", "'' keeps the saved path");
        assert_eq!(engine.settings().model_folder, "/x/models");
    }

    #[test]
    fn the_default_model_folder_is_saved_as_empty() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let back = engine
            .set_settings(Settings {
                model_folder: default_model(&dir),
                ..engine.settings()
            })
            .unwrap();
        assert_eq!(back.model_folder, default_model(&dir), "answered");
        assert!(saved(&dir).contains(r#""model_folder":"""#), "stored empty");
        assert_eq!(
            engine.settings().model_folder,
            default_model(&dir),
            "read back"
        );
        let _: Settings = engine
            .set_settings(Settings {
                model_folder: "models".to_string(),
                ..engine.settings()
            })
            .unwrap();
        assert!(
            saved(&dir).contains(r#""model_folder":"models""#),
            "written verbatim"
        );
        assert_eq!(
            engine.settings().model_folder,
            default_model(&dir),
            "read back as the default"
        );
    }

    #[test]
    fn an_empty_model_folder_with_nothing_saved_is_logged() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let _: Settings = engine
            .set_settings(Settings {
                model_folder: String::new(),
                ..engine.settings()
            })
            .unwrap();
        assert_eq!(
            model_log(&dir).last(),
            Some(&json!({
                "event": "settings",
                "requested": "",
                "stored": "",
                "answered": default_model(&dir),
                "dropped": false
            })),
            "the last line, exactly"
        );
    }

    #[test]
    fn a_shared_model_folder_is_logged_as_kept() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let _: Settings = engine
            .set_settings(Settings {
                model_folder: "/x/models".to_string(),
                ..engine.settings()
            })
            .unwrap();
        assert_eq!(
            model_log(&dir).last(),
            Some(&json!({
                "event": "settings",
                "requested": "/x/models",
                "stored": "/x/models",
                "answered": "/x/models",
                "dropped": false
            })),
            "the last line, exactly"
        );
    }

    #[test]
    fn the_default_model_folder_is_logged_as_stored_empty() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let _: Settings = engine
            .set_settings(Settings {
                model_folder: default_model(&dir),
                ..engine.settings()
            })
            .unwrap();
        assert_eq!(
            model_log(&dir).last(),
            Some(&json!({
                "event": "settings",
                "requested": default_model(&dir),
                "stored": "",
                "answered": default_model(&dir),
                "dropped": false
            })),
            "the last line, exactly"
        );
    }

    #[test]
    fn a_relative_model_folder_is_logged_as_dropped() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let _: Settings = engine
            .set_settings(Settings {
                model_folder: "models".to_string(),
                ..engine.settings()
            })
            .unwrap();
        assert_eq!(
            model_log(&dir).last(),
            Some(&json!({
                "event": "settings",
                "requested": "models",
                "stored": "models",
                "answered": default_model(&dir),
                "dropped": true
            })),
            "the last line, exactly"
        );
    }

    /// An editor stub in `dir` that writes its arguments, one per line, to
    /// `argv.txt` there, then exits with `status`.
    fn editor(dir: &TempDir, status: u8) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt as _;
        let log = dir.path().join("argv.txt");
        let path = dir.path().join("open");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do echo \"$a\"; done > '{}'\necho nope >&2\nexit {status}\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        (path, log)
    }

    #[test]
    fn open_vocabulary_creates_and_opens_the_default_glossary() {
        let dir = TempDir::new().unwrap();
        let bin = TempDir::new().unwrap();
        let (stub, log) = editor(&bin, 0);
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(EngineConfig {
            editor: stub,
            ..config(&dir)
        });
        engine.open_vocabulary().unwrap();
        let file = dir.path().join("vocabulary.txt");
        assert_eq!(std::fs::read(&file).unwrap(), b"", "created empty");
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!("-t\n{}\n", file.display()),
            "opened as text"
        );
        let _report = engine.shutdown();
        std::fs::remove_file(&log).unwrap();
        engine.open_vocabulary().unwrap();
        assert!(log.exists(), "still opens after shutdown");
    }

    #[test]
    fn open_vocabulary_opens_the_configured_glossary() {
        let dir = TempDir::new().unwrap();
        let other = TempDir::new().unwrap();
        let bin = TempDir::new().unwrap();
        let (stub, log) = editor(&bin, 0);
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(EngineConfig {
            editor: stub,
            ..config(&dir)
        });
        let file = other.path().join("words/terms.txt");
        let _: Settings = engine
            .set_settings(Settings {
                summaries: true,
                library_open: true,
                vocabulary: file.to_string_lossy().into_owned(),
                cleanup: false,
                summary_model: DEFAULT_SUMMARY_MODEL.to_string(),
                cleanup_model: DEFAULT_SUMMARY_MODEL.to_string(),
                library_width: 220,
                input_device: String::new(),
                silence_split_ms: 0,
                keep_segments: false,
                learned_vocabulary: String::new(),
                model_folder: String::new(),
                toggle_shortcut: "Opt+Cmd+D".to_string(),
                pause_shortcut: "Opt+Cmd+P".to_string(),
                copy_sound: true,
                trash_after_days: 0,
                paste_into_app: false,
                paste_permission: false,
                cleanup_backend: scriber_engine::CleanupBackend::Ollama,
                meeting_consent: false,
            })
            .unwrap();
        engine.open_vocabulary().unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"", "created empty");
        assert!(
            !dir.path().join("vocabulary.txt").exists(),
            "not the default"
        );
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!("-t\n{}\n", file.display()),
            "opened"
        );
    }

    #[test]
    fn a_failing_editor_is_an_editor_error() {
        let dir = TempDir::new().unwrap();
        let bin = TempDir::new().unwrap();
        let (stub, _log) = editor(&bin, 3);
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(EngineConfig {
            editor: stub,
            ..config(&dir)
        });
        let opened = engine.open_vocabulary();
        assert!(
            matches!(&opened, Err(EngineError::Editor(_))),
            "an error: {opened:?}"
        );
        let text = opened.unwrap_err().to_string();
        assert!(
            text.starts_with("Could not open the vocabulary file: "),
            "{text}"
        );
        assert!(text.contains("nope"), "with the reason: {text}");
    }

    #[test]
    fn open_learned_vocabulary_creates_and_opens_the_default_list() {
        let dir = TempDir::new().unwrap();
        let bin = TempDir::new().unwrap();
        let (stub, log) = editor(&bin, 0);
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(EngineConfig {
            editor: stub,
            ..config(&dir)
        });
        engine.open_learned_vocabulary().unwrap();
        let file = dir.path().join("learned.txt");
        assert_eq!(std::fs::read(&file).unwrap(), b"", "created empty");
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!("-t\n{}\n", file.display()),
            "opened as text"
        );
        let _report = engine.shutdown();
        std::fs::remove_file(&log).unwrap();
        engine.open_learned_vocabulary().unwrap();
        assert!(log.exists(), "still opens after shutdown");
    }

    #[test]
    fn open_learned_vocabulary_opens_the_configured_list() {
        let dir = TempDir::new().unwrap();
        let other = TempDir::new().unwrap();
        let bin = TempDir::new().unwrap();
        let (stub, log) = editor(&bin, 0);
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(EngineConfig {
            editor: stub,
            ..config(&dir)
        });
        let file = other.path().join("words/learned.txt");
        let _: Settings = engine
            .set_settings(Settings {
                learned_vocabulary: file.to_string_lossy().into_owned(),
                ..engine.settings()
            })
            .unwrap();
        engine.open_learned_vocabulary().unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"", "created empty");
        assert!(!dir.path().join("learned.txt").exists(), "not the default");
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!("-t\n{}\n", file.display()),
            "opened"
        );
    }

    #[test]
    fn a_failing_editor_is_an_editor_error_for_the_learned_list() {
        let dir = TempDir::new().unwrap();
        let bin = TempDir::new().unwrap();
        let (stub, _log) = editor(&bin, 3);
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(EngineConfig {
            editor: stub,
            ..config(&dir)
        });
        let opened = engine.open_learned_vocabulary();
        assert!(
            matches!(&opened, Err(EngineError::Editor(_))),
            "an error: {opened:?}"
        );
        let text = opened.unwrap_err().to_string();
        assert!(
            text.starts_with("Could not open the vocabulary file: "),
            "{text}"
        );
        assert!(text.contains("nope"), "with the reason: {text}");
    }

    const DEFAULT: &str = "qwen3.8:27b-mlx";

    /// The settings as answered with nothing saved, but with these models.
    fn with_models(dir: &TempDir, summary_model: &str, cleanup_model: &str) -> Settings {
        Settings {
            summaries: true,
            library_open: true,
            vocabulary: default_vocabulary(dir),
            cleanup: false,
            summary_model: summary_model.to_string(),
            cleanup_model: cleanup_model.to_string(),
            library_width: 220,
            input_device: String::new(),
            silence_split_ms: 0,
            keep_segments: false,
            learned_vocabulary: default_learned(dir),
            model_folder: default_model(dir),
            toggle_shortcut: "Opt+Cmd+D".to_string(),
            pause_shortcut: "Opt+Cmd+P".to_string(),
            copy_sound: true,
            trash_after_days: 0,
            paste_into_app: false,
            paste_permission: false,
            cleanup_backend: scriber_engine::CleanupBackend::Ollama,
            meeting_consent: false,
        }
    }

    #[test]
    fn with_no_model_saved_both_are_answered_as_the_default() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(
            engine.settings(),
            with_models(&dir, DEFAULT, DEFAULT),
            "no file"
        );
        write(
            &dir,
            "settings.json",
            br#"{"summaries":true,"library_open":true,"vocabulary":"","cleanup":false,"summary_model":"","cleanup_model":""}"#,
        );
        assert_eq!(
            engine.settings(),
            with_models(&dir, DEFAULT, DEFAULT),
            "saved empty"
        );
        write(&dir, "settings.json", br#"{"summary_model":42}"#);
        assert_eq!(engine.settings().summary_model, DEFAULT, "not a string");
    }

    #[test]
    fn the_models_are_saved_kept_when_empty_and_the_default_stored_empty() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let chosen = with_models(&dir, "gemma3:4b", "llama3:8b");
        assert_eq!(
            engine.set_settings(chosen.clone()),
            Ok(chosen.clone()),
            "saved"
        );
        assert_eq!(engine.settings(), chosen, "read back");
        assert!(
            saved(&dir).contains(r#""summary_model":"gemma3:4b","cleanup_model":"llama3:8b""#),
            "on disk: {}",
            saved(&dir)
        );
        assert_eq!(
            engine.set_settings(with_models(&dir, "", "")),
            Ok(chosen.clone()),
            "empty keeps both"
        );
        let back = engine
            .set_settings(with_models(&dir, DEFAULT, "llama3:8b"))
            .unwrap();
        assert_eq!(back, with_models(&dir, DEFAULT, "llama3:8b"), "answered");
        assert!(
            saved(&dir).contains(r#""summary_model":"","cleanup_model":"llama3:8b""#),
            "the default stored empty: {}",
            saved(&dir)
        );
        assert_eq!(engine.settings().summary_model, DEFAULT, "read back");
        let _: Settings = engine
            .set_settings(with_models(&dir, "gemma3:4b", DEFAULT))
            .unwrap();
        assert!(
            saved(&dir).contains(r#""summary_model":"gemma3:4b","cleanup_model":"""#),
            "each on its own: {}",
            saved(&dir)
        );
    }

    #[test]
    fn the_summary_asks_the_model_saved_after_the_engine_opened() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(library_config(&dir));
        let _: Settings = engine
            .set_settings(with_models(&dir, "gemma3:4b", DEFAULT))
            .unwrap();
        let _recording = engine.record().unwrap();
        let _text = engine.stop_and_wait(PATIENCE).unwrap();
        // The archive, the encode and the summary each bump it.
        let _summarized = until(&rx, |s| s.library_revision == 3).unwrap();
        assert_eq!(
            *fakes.summarizer.models.lock().unwrap(),
            ["gemma3:4b"],
            "chosen"
        );
    }

    #[test]
    fn with_no_model_saved_the_summary_asks_for_the_default() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(library_config(&dir));
        let _recording = engine.record().unwrap();
        let _text = engine.stop_and_wait(PATIENCE).unwrap();
        // The archive, the encode and the summary each bump it.
        let _summarized = until(&rx, |s| s.library_revision == 3).unwrap();
        assert_eq!(
            *fakes.summarizer.models.lock().unwrap(),
            [""],
            "the default"
        );
    }

    #[test]
    fn the_cleanup_asks_its_own_model() {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"llama3:8b"}"#,
        );
        let fakes = cleaning(Ok("hello world"));
        let (engine, _rx) = fakes.open(library_config(&dir));
        let _recording = engine.record().unwrap();
        let _text = engine.stop_and_wait(PATIENCE).unwrap();
        assert_eq!(
            *fakes.cleaner.models.lock().unwrap(),
            ["llama3:8b"],
            "chosen"
        );
    }

    const TAGS: &str = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 42\r\nConnection: close\r\n\r\n{\"models\":[{\"name\":\"b:1\"},{\"name\":\"a:1\"}]}";

    /// An engine whose Ollama answers the tags request once.
    fn listing_engine(dir: &TempDir) -> Engine {
        Fakes::default()
            .open(EngineConfig {
                ollama_url: serve_once(TAGS),
                ..config(dir)
            })
            .0
    }

    #[test]
    fn the_installed_models_are_listed() {
        let dir = TempDir::new().unwrap();
        let engine = listing_engine(&dir);
        assert_eq!(engine.ollama_models().unwrap(), ["a:1", "b:1"], "sorted");
    }

    #[test]
    fn the_installed_models_are_listed_after_shutdown() {
        let dir = TempDir::new().unwrap();
        let engine = listing_engine(&dir);
        let _report = engine.shutdown();
        assert_eq!(
            engine.ollama_models().unwrap(),
            ["a:1", "b:1"],
            "after shutdown"
        );
    }

    #[test]
    fn no_ollama_is_an_ollama_error() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(EngineConfig {
            ollama_url: closed_url(),
            ..config(&dir)
        });
        let listed = engine.ollama_models();
        assert!(matches!(&listed, Err(EngineError::Ollama(_))), "{listed:?}");
        let text = listed.unwrap_err().to_string();
        assert!(text.starts_with("Local AI needs Ollama: "), "{text}");
        assert!(text.ends_with('.'), "{text}");
    }

    /// The keep-warm tests' heartbeat.
    const TICK: Duration = Duration::from_millis(10);

    /// How long a test waits to see that nothing follows.
    const QUIET: Duration = Duration::from_millis(50);

    /// A config renewing the keep-alive every `every`.
    fn warm_config(dir: &TempDir, every: Duration) -> EngineConfig {
        EngineConfig {
            keep_warm_every: every,
            ..config(dir)
        }
    }

    /// One recorded warmer call.
    fn call(kind: &str, model: &str) -> (String, String) {
        (kind.to_string(), model.to_string())
    }

    /// The calls once `want` accepts them, polled every 5 ms within
    /// [`PATIENCE`].
    fn calls_until(
        warmer: &FakeWarmer,
        want: impl Fn(&[(String, String)]) -> bool,
    ) -> Vec<(String, String)> {
        let started = Instant::now();
        loop {
            let seen = warmer.seen();
            if want(&seen) {
                return seen;
            }
            assert!(started.elapsed() < PATIENCE, "in time: {seen:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// How many times `c` was recorded.
    fn count(calls: &[(String, String)], c: &(String, String)) -> usize {
        calls.iter().filter(|x| *x == c).count()
    }

    /// The settings with cleanup `on` and asking `model`.
    fn cleanup(engine: &Engine, on: bool, model: &str) -> Settings {
        Settings {
            cleanup: on,
            cleanup_model: model.to_string(),
            library_width: 220,
            input_device: String::new(),
            silence_split_ms: 0,
            keep_segments: false,
            ..engine.settings()
        }
    }

    /// Writes settings with cleanup on, asking `model`.
    fn cleanup_on(dir: &TempDir, model: &str) {
        let json = format!(r#"{{"cleanup":true,"cleanup_model":"{model}"}}"#);
        write(dir, "settings.json", json.as_bytes());
    }

    #[test]
    fn with_cleanup_off_nothing_is_warmed() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(warm_config(&dir, TICK));
        thread::sleep(QUIET);
        let _report = engine.shutdown();
        assert!(fakes.warmer.seen().is_empty(), "no call");
    }

    #[test]
    fn with_cleanup_on_the_model_is_warmed_and_renewed() {
        for lifecycle in [ModelLifecycle::Eager, ModelLifecycle::Managed] {
            let dir = TempDir::new().unwrap();
            cleanup_on(&dir, "llama3:8b");
            let fakes = Fakes::default();
            let (engine, _rx) = fakes.open(EngineConfig {
                model_lifecycle: lifecycle,
                ..warm_config(&dir, TICK)
            });
            let warm = call("warm", "llama3:8b");
            let seen = calls_until(&fakes.warmer, |c| count(c, &warm) >= 3);
            assert_eq!(seen.first(), Some(&warm), "{lifecycle:?}: warmed first");
            assert!(
                seen.iter().all(|c| *c == warm),
                "{lifecycle:?}: no release: {seen:?}"
            );
            if lifecycle == ModelLifecycle::Managed {
                assert_eq!(
                    fakes.transcriber.loads.load(Ordering::SeqCst),
                    0,
                    "Managed mode warms Ollama cleanup without loading speech"
                );
                assert!(
                    !engine.model_status().loaded,
                    "speech stays unloaded while cleanup warmer runs"
                );
            }
            let _report = engine.shutdown();
        }
    }

    #[test]
    fn an_unset_cleanup_model_warms_the_default() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"cleanup":true}"#);
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(warm_config(&dir, TICK));
        let warm = call("warm", DEFAULT_SUMMARY_MODEL);
        let seen = calls_until(&fakes.warmer, |c| count(c, &warm) >= 2);
        assert_eq!(seen.first(), Some(&warm), "the default");
        let _report = engine.shutdown();
        assert!(
            fakes.warmer.seen().iter().all(|(_, m)| !m.is_empty()),
            "never unnamed"
        );
    }

    #[test]
    fn turning_cleanup_off_releases_the_model() {
        let dir = TempDir::new().unwrap();
        cleanup_on(&dir, "a:1");
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(warm_config(&dir, TICK));
        let _warmed = calls_until(&fakes.warmer, |c| !c.is_empty());
        let _off: Settings = engine.set_settings(cleanup(&engine, false, "a:1")).unwrap();
        let release = call("release", "a:1");
        let _released = calls_until(&fakes.warmer, |c| c.contains(&release));
        thread::sleep(QUIET);
        let seen = fakes.warmer.seen();
        assert_eq!(seen.last(), Some(&release), "nothing after: {seen:?}");
        let _report = engine.shutdown();
        assert_eq!(fakes.warmer.seen(), seen, "shutdown sends nothing");
    }

    #[test]
    fn changing_the_model_releases_the_old_and_warms_the_new() {
        let dir = TempDir::new().unwrap();
        cleanup_on(&dir, "a:1");
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(warm_config(&dir, TICK));
        let _warmed = calls_until(&fakes.warmer, |c| !c.is_empty());
        let _b: Settings = engine.set_settings(cleanup(&engine, true, "b:1")).unwrap();
        let (release, warm_a, warm_b) = (
            call("release", "a:1"),
            call("warm", "a:1"),
            call("warm", "b:1"),
        );
        let seen = calls_until(&fakes.warmer, |c| {
            c.iter()
                .position(|x| *x == release)
                .is_some_and(|i| c.iter().skip(i).any(|x| *x == warm_b))
        });
        let at = seen.iter().position(|x| *x == release).unwrap();
        assert!(
            !seen.iter().skip(at).any(|x| *x == warm_a),
            "the old one is not warmed again: {seen:?}"
        );
        let _report = engine.shutdown();
    }

    #[test]
    fn turning_cleanup_on_warms_without_reopening() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(warm_config(&dir, TICK));
        let _on: Settings = engine.set_settings(cleanup(&engine, true, "a:1")).unwrap();
        let seen = calls_until(&fakes.warmer, |c| !c.is_empty());
        assert_eq!(seen.first(), Some(&call("warm", "a:1")), "warmed");
        let _report = engine.shutdown();
    }

    #[test]
    fn shutdown_releases_the_warm_model_once() {
        let dir = TempDir::new().unwrap();
        cleanup_on(&dir, "a:1");
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(warm_config(&dir, TICK));
        let _warmed = calls_until(&fakes.warmer, |c| !c.is_empty());
        let _report = engine.shutdown();
        thread::sleep(QUIET);
        let seen = fakes.warmer.seen();
        assert_eq!(seen.last(), Some(&call("release", "a:1")), "released");
        thread::sleep(QUIET);
        assert_eq!(fakes.warmer.seen(), seen, "nothing follows");
        let second = engine.shutdown();
        assert!(!second.first, "not the first");
        assert_eq!(fakes.warmer.seen(), seen, "a second shutdown sends nothing");
    }

    #[test]
    fn shutdown_never_waits_for_a_warm_in_flight() {
        let dir = TempDir::new().unwrap();
        cleanup_on(&dir, "a:1");
        let (warmer, gate) = FakeWarmer::default().gated_warm();
        let fakes = Fakes {
            warmer,
            ..Fakes::default()
        };
        let (engine, _rx) = fakes.open(warm_config(&dir, TICK));
        let _warming = calls_until(&fakes.warmer, |c| !c.is_empty());
        let report = engine.shutdown();
        assert!(report.first, "shut down while the warm is blocked");
        let (warm, release) = (call("warm", "a:1"), call("release", "a:1"));
        assert_eq!(
            fakes.warmer.seen(),
            [warm.clone(), release.clone()],
            "released"
        );
        gate.send(()).unwrap();
        let _again = calls_until(&fakes.warmer, |c| c.len() >= 3);
        thread::sleep(QUIET);
        assert_eq!(
            fakes.warmer.seen(),
            [warm, release.clone(), release],
            "the finished warm is released once more, and nothing is warmed"
        );
    }

    #[test]
    fn a_failing_warmer_is_retried_and_never_stops_dictation() {
        let dir = TempDir::new().unwrap();
        cleanup_on(&dir, "a:1");
        let fakes = Fakes::default();
        fakes.warmer.fail.store(true, Ordering::SeqCst);
        let (engine, _rx) = fakes.open(warm_config(&dir, TICK));
        let warm = call("warm", "a:1");
        let _retried = calls_until(&fakes.warmer, |c| count(c, &warm) >= 2);
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE),
            Ok("hello world".to_string()),
            "the transcript"
        );
        let _report = engine.shutdown();
    }

    #[test]
    fn dictation_never_waits_for_a_warm() {
        let dir = TempDir::new().unwrap();
        cleanup_on(&dir, "a:1");
        write(&dir, "vocabulary.txt", b"Zed\n");
        let (warmer, _gate) = FakeWarmer::default().gated_warm();
        let fakes = Fakes {
            warmer,
            ..cleaning(Ok("Zed world"))
        };
        let (engine, _rx) = fakes.open(EngineConfig {
            keep_warm_every: TICK,
            ..library_config(&dir)
        });
        let _warming = calls_until(&fakes.warmer, |c| !c.is_empty());
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE),
            Ok("Zed world".to_string()),
            "cleaned while the warm is blocked"
        );
        let _report = engine.shutdown();
    }

    #[test]
    fn saving_the_same_settings_warms_nothing_more() {
        let dir = TempDir::new().unwrap();
        cleanup_on(&dir, "a:1");
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(warm_config(&dir, Duration::from_secs(60)));
        let _warmed = calls_until(&fakes.warmer, |c| !c.is_empty());
        let _same: Settings = engine.set_settings(engine.settings()).unwrap();
        thread::sleep(QUIET);
        assert_eq!(fakes.warmer.seen(), [call("warm", "a:1")], "one warm");
        let _report = engine.shutdown();
    }

    #[test]
    fn dropping_the_engine_stops_keeping_warm() {
        let dir = TempDir::new().unwrap();
        cleanup_on(&dir, "a:1");
        let fakes = Fakes::default();
        let base = Arc::strong_count(&fakes.warmer.calls);
        let (engine, rx) = fakes.open(warm_config(&dir, TICK));
        let _warmed = calls_until(&fakes.warmer, |c| !c.is_empty());
        let _launched = until(&rx, |_| true).unwrap();
        drop(engine);
        let started = Instant::now();
        while Arc::strong_count(&fakes.warmer.calls) != base {
            assert!(started.elapsed() < PATIENCE, "the thread let go in time");
            thread::sleep(Duration::from_millis(5));
        }
        // Drop can overlap a warm call; that call releases its model when
        // it observes stopped. Once the thread is gone, no renewal follows.
        let stopped = fakes.warmer.seen();
        thread::sleep(QUIET);
        assert_eq!(
            fakes.warmer.seen(),
            stopped,
            "no calls after the thread stops"
        );
    }

    #[test]
    fn shutdown_during_a_release_warms_nothing_after() {
        let dir = TempDir::new().unwrap();
        cleanup_on(&dir, "a:1");
        let (warmer, gate) = FakeWarmer::default().gated_release();
        let fakes = Fakes {
            warmer,
            ..Fakes::default()
        };
        let (engine, _rx) = fakes.open(warm_config(&dir, TICK));
        let _warmed = calls_until(&fakes.warmer, |c| !c.is_empty());
        let _b: Settings = engine.set_settings(cleanup(&engine, true, "b:1")).unwrap();
        let release = call("release", "a:1");
        let _releasing = calls_until(&fakes.warmer, |c| c.contains(&release));
        let _report = engine.shutdown();
        gate.send(()).unwrap();
        thread::sleep(QUIET);
        assert!(
            !fakes.warmer.seen().contains(&call("warm", "b:1")),
            "never warmed: {:?}",
            fakes.warmer.seen()
        );
    }

    #[test]
    fn turning_cleanup_off_mid_warm_releases_at_once() {
        let dir = TempDir::new().unwrap();
        cleanup_on(&dir, "a:1");
        let (warmer, gate) = FakeWarmer::default().gated_warm();
        let fakes = Fakes {
            warmer,
            ..Fakes::default()
        };
        let (engine, _rx) = fakes.open(warm_config(&dir, Duration::from_secs(60)));
        let _warming = calls_until(&fakes.warmer, |c| !c.is_empty());
        let _off: Settings = engine.set_settings(cleanup(&engine, false, "a:1")).unwrap();
        gate.send(()).unwrap();
        let release = call("release", "a:1");
        let _released = calls_until(&fakes.warmer, |c| c.contains(&release));
        let _report = engine.shutdown();
    }

    #[test]
    fn changing_the_model_mid_warm_switches_at_once() {
        let dir = TempDir::new().unwrap();
        cleanup_on(&dir, "a:1");
        let (warmer, gate) = FakeWarmer::default().gated_warm();
        let fakes = Fakes {
            warmer,
            ..Fakes::default()
        };
        let (engine, _rx) = fakes.open(warm_config(&dir, Duration::from_secs(60)));
        let _warming = calls_until(&fakes.warmer, |c| !c.is_empty());
        let _b: Settings = engine.set_settings(cleanup(&engine, true, "b:1")).unwrap();
        gate.send(()).unwrap();
        let (release, warm_b) = (call("release", "a:1"), call("warm", "b:1"));
        let seen = calls_until(&fakes.warmer, |c| c.contains(&warm_b));
        assert_eq!(
            seen,
            [call("warm", "a:1"), release, warm_b],
            "released, then the new one"
        );
        drop(gate);
        let _report = engine.shutdown();
    }

    #[test]
    fn cloud_and_empty_cleanup_models_schedule_no_warmer_calls_at_startup() {
        // Explicit ollama-cloud:* model at startup.
        let dir1 = TempDir::new().unwrap();
        cleanup_on(&dir1, "ollama-cloud:gemma4:31b");
        let fakes1 = Fakes::default();
        let (engine1, _rx1) = fakes1.open(warm_config(&dir1, TICK));
        thread::sleep(QUIET);
        let _report1 = engine1.shutdown();
        assert!(
            fakes1.warmer.seen().is_empty(),
            "cloud model schedules no warmer calls: {:?}",
            fakes1.warmer.seen()
        );

        // Cloud default via summary_model with unset cleanup_model.
        let dir2 = TempDir::new().unwrap();
        write(&dir2, "settings.json", br#"{"cleanup":true}"#);
        let fakes2 = Fakes::default();
        let (engine2, _rx2) = fakes2.open(EngineConfig {
            summary_model: "ollama-cloud:gemma4:31b".to_string(),
            ..warm_config(&dir2, TICK)
        });
        thread::sleep(QUIET);
        let _report2 = engine2.shutdown();
        assert!(
            fakes2.warmer.seen().is_empty(),
            "cloud default schedules no warmer calls: {:?}",
            fakes2.warmer.seen()
        );

        // Empty effective cleanup model (both stored cleanup_model and summary_model empty).
        let dir3 = TempDir::new().unwrap();
        write(&dir3, "settings.json", br#"{"cleanup":true}"#);
        let fakes3 = Fakes::default();
        let (engine3, _rx3) = fakes3.open(EngineConfig {
            summary_model: String::new(),
            ..warm_config(&dir3, TICK)
        });
        thread::sleep(QUIET);
        let _report3 = engine3.shutdown();
        assert!(
            fakes3.warmer.seen().is_empty(),
            "empty effective model schedules no warmer calls: {:?}",
            fakes3.warmer.seen()
        );
    }

    #[test]
    fn switching_from_local_to_cloud_releases_local_model_without_cloud_calls() {
        // Switching while idle releases local model immediately and makes no cloud calls.
        let dir = TempDir::new().unwrap();
        cleanup_on(&dir, "a:1");
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(warm_config(&dir, Duration::from_secs(60)));
        let _warmed = calls_until(&fakes.warmer, |c| !c.is_empty());
        let _saved: Settings = engine
            .set_settings(cleanup(&engine, true, "ollama-cloud:gemma4:31b"))
            .unwrap();
        let release = call("release", "a:1");
        let seen = calls_until(&fakes.warmer, |c| c.contains(&release));
        thread::sleep(QUIET);
        assert_eq!(
            fakes.warmer.seen(),
            [call("warm", "a:1"), release.clone()],
            "released local model once and made no cloud calls"
        );
        let _report1 = engine.shutdown();
        assert_eq!(
            fakes.warmer.seen(),
            seen,
            "shutdown sends nothing after cloud switch release"
        );

        // Switching mid-warm releases old local model as soon as warm returns, before renewal.
        let dir2 = TempDir::new().unwrap();
        cleanup_on(&dir2, "a:1");
        let (warmer, gate) = FakeWarmer::default().gated_warm();
        let fakes2 = Fakes {
            warmer,
            ..Fakes::default()
        };
        let (engine2, _rx2) = fakes2.open(warm_config(&dir2, TICK));
        let _warming = calls_until(&fakes2.warmer, |c| !c.is_empty());
        let _saved2: Settings = engine2
            .set_settings(cleanup(&engine2, true, "ollama-cloud:gemma4:31b"))
            .unwrap();
        gate.send(()).unwrap();
        let seen2 = calls_until(&fakes2.warmer, |c| c.contains(&release));
        thread::sleep(QUIET);
        assert_eq!(
            seen2,
            [call("warm", "a:1"), release.clone()],
            "released immediately after active warm returned, before renewal"
        );
        assert_eq!(
            fakes2.warmer.seen(),
            [call("warm", "a:1"), release],
            "no further local renewals or cloud warmer calls"
        );
        drop(gate);
        let _report2 = engine2.shutdown();
    }

    #[test]
    fn settings_after_shutdown_warm_nothing() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(warm_config(&dir, TICK));
        let _report = engine.shutdown();
        assert_eq!(
            engine.set_settings(cleanup(&engine, true, "a:1")),
            Err(EngineError::ShutDown),
            "refused"
        );
        thread::sleep(QUIET);
        assert!(fakes.warmer.seen().is_empty(), "no call");
    }

    #[test]
    fn the_input_devices_are_listed_from_the_recorder() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        assert_eq!(
            engine.input_devices(),
            Ok(InputDevices {
                default_device: Some("Fake Mic".to_string()),
                others: vec!["Other Mic".to_string()],
            }),
            "listed"
        );
        *fakes.recorder.inputs_error.lock().unwrap() = Some("Core Audio is busy".to_string());
        let listed = engine.input_devices();
        assert_eq!(
            listed,
            Err(EngineError::Microphones("Core Audio is busy".to_string())),
            "an error"
        );
        assert_eq!(
            listed.unwrap_err().to_string(),
            "Could not list the microphones: Core Audio is busy.",
            "sentence"
        );
    }

    #[test]
    fn the_chosen_input_device_is_opened_by_record() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        let _saved = engine
            .set_settings(Settings {
                input_device: "AirPods Pro".to_string(),
                silence_split_ms: 0,
                keep_segments: false,
                ..engine.settings()
            })
            .unwrap();
        let recording = engine.record().unwrap();
        assert_eq!(
            *fakes.recorder.opened.lock().unwrap(),
            ["AirPods Pro"],
            "asked for the choice"
        );
        assert_eq!(
            recording.microphone.as_deref(),
            Some("AirPods Pro"),
            "the snapshot names it"
        );
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::as_conversions,
        reason = "a test sine in -0.5..0.5 scaled to i16 fits"
    )]
    fn sine_i16(samples: usize) -> Vec<i16> {
        (0..samples)
            .map(|i| {
                let i = f32::from(u16::try_from(i).unwrap());
                let x = 0.5 * (2.0 * std::f32::consts::PI * 440.0 * i / 16_000.0).sin();
                (x * 32767.0).round() as i16
            })
            .collect()
    }

    #[test]
    fn open_uses_the_configs_stream_recorder_and_wires_its_level() {
        let dir = TempDir::new().unwrap();
        let (tx, rx) = mpsc::channel();
        let mut c = config(&dir);
        c.model = ModelSource::Local(dir.path().join("absent.bin"));
        let stream = StreamRecorder::new();
        c.recorder = Some(stream.clone());
        let _engine = Engine::open(c, events(Mutex::new(tx)));
        let _name = Recorder::start(&stream, "", 0).unwrap();
        for chunk in sine_i16(16_000).chunks(4_000) {
            stream.push_pcm16(chunk);
        }
        let started = Instant::now();
        loop {
            match rx.recv_timeout(PATIENCE.saturating_sub(started.elapsed())) {
                Ok(Event::Level(l)) if l > 0.0 => break,
                Ok(_) => {}
                Err(e) => panic!("no level: {e}"),
            }
        }
    }

    #[test]
    fn a_session_records_pauses_and_finishes_from_pushed_audio() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::with(FakeTranscriber::answering(&[Ok("one"), Ok("two")]));
        let stream = StreamRecorder::new();
        let (engine, rx) = fakes.open_with_stream(config(&dir), stream.clone());
        let second = sine_i16(16_000);
        assert_eq!(engine.record().unwrap().phase, Phase::Recording, "record");
        for chunk in second.chunks(4_000) {
            stream.push_pcm16(chunk);
        }
        assert_eq!(engine.pause().unwrap().phase, Phase::Paused, "pause");
        let before = stream.dropped_samples();
        stream.push_pcm16(&second[..4_000]);
        assert_eq!(stream.dropped_samples() - before, 4_000, "paused drops");
        assert_eq!(engine.resume().unwrap().phase, Phase::Recording, "resume");
        for chunk in second.chunks(4_000) {
            stream.push_pcm16(chunk);
        }
        assert_eq!(engine.stop().unwrap().phase, Phase::Transcribing, "stop");
        assert_eq!(
            engine.wait(PATIENCE),
            Ok("one\n\ntwo".to_string()),
            "two paragraphs"
        );
        assert!(
            rx.try_iter()
                .any(|e| matches!(e, Event::Level(l) if l > 0.0)),
            "a level arrived"
        );
    }

    #[test]
    fn the_stream_recorders_label_is_the_microphone() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open_with_stream(config(&dir), StreamRecorder::new());
        let choose = |name: &str| Settings {
            input_device: name.to_string(),
            silence_split_ms: 0,
            keep_segments: false,
            ..engine.settings()
        };
        let _saved = engine.set_settings(choose("Pixel 9 mic")).unwrap();
        let recording = engine.record().unwrap();
        assert_eq!(recording.microphone.as_deref(), Some("Pixel 9 mic"));
        assert_eq!(
            engine.input_devices().unwrap().default_device.as_deref(),
            Some("Pixel 9 mic")
        );
        let _paused = engine.pause().unwrap();
        let _cleared = engine.set_settings(choose("")).unwrap();
        let resumed = engine.resume().unwrap();
        assert_eq!(
            resumed.microphone.as_deref(),
            Some("Remote microphone"),
            "the default label"
        );
    }

    #[test]
    fn an_empty_input_device_is_saved_and_answered_as_empty() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let choose = |name: &str| Settings {
            input_device: name.to_string(),
            silence_split_ms: 0,
            keep_segments: false,
            ..engine.settings()
        };
        assert_eq!(
            engine
                .set_settings(choose("AirPods Pro"))
                .unwrap()
                .input_device,
            "AirPods Pro",
            "chosen"
        );
        assert_eq!(
            engine.set_settings(choose("")).unwrap().input_device,
            "",
            "the Mac default"
        );
        assert_eq!(engine.settings().input_device, "", "read back");
        assert!(
            saved(&dir).contains(r#""input_device":"""#),
            "{}",
            saved(&dir)
        );
    }

    // The silence split.

    fn one_second() -> scriber_engine::Captured {
        scriber_engine::Captured {
            samples: vec![0.5; 16_000],
            channels: 1,
            sample_rate: 16_000,
        }
    }

    #[test]
    fn the_silence_split_is_a_setting_passed_to_the_recorder() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        let split = |ms| Settings {
            silence_split_ms: ms,
            ..engine.settings()
        };
        assert_eq!(
            engine.set_settings(split(500)).unwrap().silence_split_ms,
            0,
            "out of range"
        );
        assert_eq!(engine.settings().silence_split_ms, 0, "read back");
        assert_eq!(
            engine.set_settings(split(2_500)).unwrap().silence_split_ms,
            2_500,
            "kept"
        );
        assert_eq!(engine.settings().silence_split_ms, 2_500, "read back");
        let _recording = engine.record().unwrap();
        assert_eq!(*fakes.recorder.splits.lock().unwrap(), [2_500], "passed");
    }

    #[test]
    fn a_segment_closed_at_a_silence_transcribes_while_recording_goes_on() {
        let dir = TempDir::new().unwrap();
        let (transcriber, gate) = FakeTranscriber::answering(&[Ok("One."), Ok("Two.")]).gated();
        let fakes = Fakes::with(transcriber);
        let (engine, rx) = fakes.open(config(&dir));
        let _recording = engine.record().unwrap();
        fakes.recorder.close_at_silence(one_second());
        let split = until(&rx, |s| s.segments == 1).unwrap();
        assert_eq!(
            (
                split.phase,
                split.segments,
                split.pending,
                split.recorded_ms
            ),
            (Phase::Recording, 1, 1, 1_000),
            "recording goes on"
        );
        assert_eq!(
            (
                fakes.recorder.starts.load(Ordering::SeqCst),
                fakes.recorder.stops.load(Ordering::SeqCst)
            ),
            (1, 0),
            "the device was never stopped"
        );
        gate.send(()).unwrap();
        gate.send(()).unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE),
            Ok("One.\n\nTwo.".to_string()),
            "both parts"
        );
        assert_eq!(fakes.recorder.stops.load(Ordering::SeqCst), 1, "one stop");
    }

    /// With library and cleanup on and every turn set before the recording, the
    /// glossary block (the terms between `Glossary:` and `Transcript:`) of the
    /// first cleanup request.
    fn context_glossary(config: EngineConfig) -> String {
        let turn = vec!["the yukara thing StreamRecorder".to_string()];
        context_glossary_of(config, &turn)
    }

    fn context_glossary_of(config: EngineConfig, turns: &[String]) -> String {
        let fakes = cleaning(Ok("hello world"));
        let (engine, _rx) = fakes.open(config);
        engine.set_context(turns.to_vec());
        let _recording = engine.record().unwrap();
        let _text = engine.stop_and_wait(PATIENCE).unwrap();
        let requests = fakes.cleaner.requests.lock().unwrap().clone();
        let request = requests.first().unwrap().clone();
        let block = request
            .split_once("Glossary:\n")
            .unwrap()
            .1
            .split_once("\n\nTranscript:\n")
            .unwrap()
            .0;
        block.to_string()
    }

    #[test]
    fn the_context_survives_a_new_recording_and_is_cleared_only_by_clear_context() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"cleanup":true}"#);
        let fakes = cleaning(Ok("hello world"));
        let (engine, _rx) = fakes.open(EngineConfig {
            lexicon: LexiconSource::None,
            ..library_config(&dir)
        });

        let _first = engine.record().unwrap();
        engine.set_context(vec!["Ask StreamRecorder".into()]);
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "hello world",
            "cleaned"
        );
        let asked = fakes.cleaner.requests.lock().unwrap().clone();
        assert!(
            asked
                .first()
                .unwrap()
                .starts_with("Glossary:\nStreamRecorder\n\nTranscript:\n"),
            "{asked:?}"
        );

        // A new recording from finished keeps the embedder's turns.
        let _second = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "hello world",
            "second"
        );
        let twice = fakes.cleaner.requests.lock().unwrap().clone();
        assert_eq!(twice.len(), 2, "asked twice");
        assert!(
            twice[1].starts_with("Glossary:\nStreamRecorder\n\nTranscript:\n"),
            "{twice:?}"
        );

        engine.clear_context();
        let _third = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "hello world",
            "third"
        );
        let thrice = fakes.cleaner.requests.lock().unwrap().clone();
        assert_eq!(thrice.len(), 3, "asked three times");
        assert!(
            thrice[2].starts_with("Glossary: none\n\nTranscript:\n"),
            "{thrice:?}"
        );

        // A discard keeps them too: only clear_context (and set_context) change
        // them.
        engine.set_context(vec!["Ask StreamRecorder".into()]);
        let _fourth = engine.record().unwrap();
        let _discarded = engine.discard().unwrap();
        let _fifth = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "hello world",
            "fourth"
        );
        let all = fakes.cleaner.requests.lock().unwrap().clone();
        assert_eq!(all.len(), 4, "asked four times");
        assert!(
            all[3].starts_with("Glossary:\nStreamRecorder\n\nTranscript:\n"),
            "{all:?}"
        );
    }

    #[test]
    fn the_context_calls_are_legal_after_shutdown_and_change_no_snapshot() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        let before = engine.state();
        engine.set_context(vec!["Ask StreamRecorder".into()]);
        engine.clear_context();
        assert_eq!(engine.state(), before, "the snapshot is untouched");
        let _report = engine.shutdown();
        let phase = engine.state().phase;
        engine.set_context(vec!["Ask StreamRecorder".into()]);
        engine.clear_context();
        assert_eq!(engine.state().phase, phase, "still legal after shutdown");
    }

    #[test]
    fn the_context_word_list_decides_which_words_are_jargon() {
        let no_list = TempDir::new().unwrap();
        write(&no_list, "settings.json", br#"{"cleanup":true}"#);
        assert_eq!(
            context_glossary(EngineConfig {
                lexicon: LexiconSource::None,
                ..library_config(&no_list)
            }),
            "StreamRecorder",
            "rule (e) is off without a word list"
        );

        let listed = TempDir::new().unwrap();
        write(&listed, "settings.json", br#"{"cleanup":true}"#);
        write(&listed, "words.txt", b"the\nyukara\n");
        assert_eq!(
            context_glossary(EngineConfig {
                lexicon: LexiconSource::File(listed.path().join("words.txt")),
                ..library_config(&listed)
            }),
            "thing\nStreamRecorder",
            "a word the list does not know is jargon"
        );

        let absent = TempDir::new().unwrap();
        write(&absent, "settings.json", br#"{"cleanup":true}"#);
        assert_eq!(
            context_glossary(EngineConfig {
                lexicon: LexiconSource::File(absent.path().join("absent.txt")),
                ..library_config(&absent)
            }),
            "StreamRecorder",
            "an unreadable list leaves rule (e) off"
        );

        let not_text = TempDir::new().unwrap();
        write(&not_text, "settings.json", br#"{"cleanup":true}"#);
        write(&not_text, "words.txt", &[0xFF]);
        assert_eq!(
            context_glossary(EngineConfig {
                lexicon: LexiconSource::File(not_text.path().join("words.txt")),
                ..library_config(&not_text)
            }),
            "StreamRecorder",
            "a list that is not UTF-8 leaves rule (e) off"
        );

        let empty = TempDir::new().unwrap();
        write(&empty, "settings.json", br#"{"cleanup":true}"#);
        write(&empty, "empty.txt", b"");
        assert_eq!(
            context_glossary(EngineConfig {
                lexicon: LexiconSource::File(empty.path().join("empty.txt")),
                ..library_config(&empty)
            }),
            "the\nyukara\nthing\nStreamRecorder",
            "an empty attached file knows no word, so every 3+ letter alphabetic word is jargon"
        );

        // Lowercase alphabetic fixtures only so structural rules cannot match.
        let turn = vec!["deploying routers emailed podcast scriber vortac yukara".to_string()];

        let bundled_dir = TempDir::new().unwrap();
        write(&bundled_dir, "settings.json", br#"{"cleanup":true}"#);
        write(&bundled_dir, "vocabulary.txt", b"userterm\n");
        assert_eq!(
            context_glossary_of(
                EngineConfig {
                    library: true,
                    ..EngineConfig::new(bundled_dir.path())
                },
                &turn,
            ),
            "userterm\nscriber\nvortac\nyukara",
            "EngineConfig::new defaults to Bundled: removes ordinary words and retains custom terms"
        );

        let override_dir = TempDir::new().unwrap();
        write(&override_dir, "settings.json", br#"{"cleanup":true}"#);
        write(&override_dir, "vocabulary.txt", b"userterm\n");
        write(&override_dir, "other.txt", b"zzzonly\n");
        assert_eq!(
            context_glossary_of(
                EngineConfig {
                    lexicon: LexiconSource::File(override_dir.path().join("other.txt")),
                    ..library_config(&override_dir)
                },
                &turn,
            ),
            "userterm\ndeploying\nrouters\nemailed\npodcast\nscriber\nvortac\nyukara",
            "a nonmatching File override keeps the ordinary words on the same turn and user glossary"
        );
    }

    #[test]
    fn bundled_scowl_dictionary_matches_recipe_fixtures_and_ordering() {
        let unicode_dir = TempDir::new().unwrap();
        write(&unicode_dir, "words.txt", "  Café\tFOO\r\n".as_bytes());
        let loaded = WordList::load(&unicode_dir.path().join("words.txt")).unwrap();
        assert!(loaded.is_word("café"), "Unicode lowercasing");
        assert!(loaded.is_word("foo"), "whitespace splitting");
        assert!(!loaded.is_word("bar"), "absent word");

        let bundled = WordList::bundled();
        for ordinary in [
            "lead",
            "leads",
            "deploying",
            "deployed",
            "emailed",
            "podcast",
            "blog",
            "streaming",
            "refactoring",
            "routers",
            "testing",
            "colour",
            "color",
        ] {
            assert!(
                bundled.is_word(ordinary),
                "bundled SCOWL 60 must include ordinary word {ordinary:?}"
            );
        }
        for custom in [
            "scriber",
            "vortac",
            "tightbeam",
            "claude",
            "yukara",
            "ollama",
        ] {
            assert!(
                !bundled.is_word(custom),
                "bundled SCOWL 60 must exclude custom term {custom:?}"
            );
        }

        let data_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let dict_bytes = std::fs::read(data_dir.join("scowl-en-60.txt")).unwrap();
        assert_eq!(dict_bytes.len(), 762_573, "pinned byte count");
        assert!(dict_bytes.ends_with(b"\n"), "LF final newline");
        assert!(!dict_bytes.contains(&b'\r'), "LF only, no CR");
        assert_eq!(
            format!("{:x}", Sha256::digest(&dict_bytes)),
            "4ff42db4b8561e16d80b68ed8a80fadd13997d6a3adc0baed28fadf8f1743fc4",
            "scowl-en-60.txt SHA-256 matches pinned recipe"
        );

        let text = std::str::from_utf8(&dict_bytes).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 79_685, "pinned word count");
        let mut prev: Option<&str> = None;
        for line in lines {
            assert!(
                !line.is_empty() && line.bytes().all(|b| b.is_ascii_lowercase()),
                "every entry matches ^[a-z]+$: {line:?}"
            );
            if let Some(p) = prev {
                assert!(
                    p.as_bytes() < line.as_bytes(),
                    "strict LC_ALL=C ascending order: {p:?} < {line:?}"
                );
            }
            prev = Some(line);
        }

        let copyright_bytes = std::fs::read(data_dir.join("SCOWL-COPYRIGHT")).unwrap();
        assert_eq!(
            format!("{:x}", Sha256::digest(&copyright_bytes)),
            "283326a422e29c510e2ba6805518c418ce3c35ed1fadc3eec83d2da4f6c5a055",
            "SCOWL-COPYRIGHT SHA-256 matches pinned archive member"
        );
    }

    #[test]
    fn a_split_after_the_engine_is_gone_does_nothing() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(config(&dir));
        let _report = engine.shutdown();
        drop(engine);
        let deadline = Instant::now() + PATIENCE;
        while !fakes.transcriber.dropped.is_set() {
            assert!(Instant::now() < deadline, "dropped in time");
            thread::sleep(Duration::from_millis(10));
        }
        while rx.try_recv().is_ok() {}
        fakes.recorder.close_at_silence(one_second());
        assert!(
            rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "no event"
        );
    }

    #[test]
    fn app_terms_survive_new_and_discard_and_only_setters_replace_them() {
        use scriber_engine::AppTerm;
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"cleanup":true}"#);
        let fakes = cleaning(Ok("hello world"));
        let (engine, _rx) = fakes.open(library_config(&dir));
        let app = || {
            vec![AppTerm {
                term: "tightbeam-lead".into(),
                spoken: Some("tightbeam lead".into()),
            }]
        };
        engine.set_terms(app());
        let _new = engine.act(Action::New, "").unwrap();
        let _discarded = engine.discard().unwrap();
        let _recording1 = engine.record().unwrap();
        assert_eq!(engine.stop_and_wait(PATIENCE).unwrap(), "hello world");
        assert!(
            fakes.cleaner.requests.lock().unwrap()[0]
                .starts_with("Glossary:\ntightbeam-lead (spoken: tightbeam lead)\n\nTranscript:\n")
        );
        engine.set_terms(vec![]);
        let _recording2 = engine.record().unwrap();
        let _text1 = engine.stop_and_wait(PATIENCE).unwrap();
        assert!(
            fakes.cleaner.requests.lock().unwrap()[1]
                .starts_with("Glossary: none\n\nTranscript:\n")
        );
        engine.set_terms(app());
        engine.clear_terms();
        let _recording3 = engine.record().unwrap();
        let _text2 = engine.stop_and_wait(PATIENCE).unwrap();
        assert!(
            fakes.cleaner.requests.lock().unwrap()[2]
                .starts_with("Glossary: none\n\nTranscript:\n")
        );
    }

    #[test]
    fn app_setters_after_shutdown_change_no_snapshot_files_or_events() {
        use scriber_engine::AppTerm;
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(config(&dir));
        let _warm = until(&rx, |_| true).unwrap();
        let before_shutdown = engine.state();
        engine.set_terms(vec![AppTerm {
            term: "Before".into(),
            spoken: None,
        }]);
        engine.clear_terms();
        assert_eq!(engine.state(), before_shutdown);
        assert!(rx.try_recv().is_err());
        let _report = engine.shutdown();
        let before = engine.state();
        let files = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<std::collections::BTreeSet<_>>();
        engine.set_terms(vec![AppTerm {
            term: "Zed".into(),
            spoken: None,
        }]);
        assert_eq!(engine.state(), before);
        engine.clear_terms();
        assert_eq!(engine.state(), before);
        assert_eq!(
            std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect::<std::collections::BTreeSet<_>>(),
            files
        );
        assert!(rx.try_recv().is_err());
    }

    fn managed_config(dir: &TempDir) -> EngineConfig {
        EngineConfig {
            model_lifecycle: ModelLifecycle::Managed,
            ..config(dir)
        }
    }

    fn bounded<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let _sent = tx.send(f());
        });
        let value = rx
            .recv_timeout(PATIENCE)
            .expect("lifecycle operation did not hang");
        handle.join().unwrap();
        value
    }

    #[test]
    fn native_open_managed_local_stays_cold_for_missing_and_present_files() {
        let local_dir = TempDir::new().unwrap();
        let local_file = local_dir.path().join("local-model.bin");
        let engine_missing = Engine::open(
            EngineConfig {
                model: ModelSource::Local(local_file.clone()),
                ..managed_config(&local_dir)
            },
            Arc::new(|_| {}),
        );
        let st = engine_missing.model_status();
        assert_eq!(
            st,
            ModelStatus {
                missing_path: Some(local_file.display().to_string()),
                loaded: false,
                can_download: false,
            },
            "managed local missing reports raw path and cannot download"
        );
        assert!(!st.is_installed(), "not installed");
        assert_eq!(
            engine_missing.download_model(),
            Err(EngineError::Refused(DictationError::LocalModel)),
            "local source refuses download"
        );
        assert_eq!(
            engine_missing.load_model(),
            Err(EngineError::Refused(DictationError::ModelMissing(
                model_missing(&local_file.display().to_string())
            ))),
            "load_model refuses missing local file"
        );
        let _r1 = engine_missing.shutdown();

        std::fs::write(&local_file, b"not-a-real-ggml").unwrap();
        let engine_present = Engine::open(
            EngineConfig {
                model: ModelSource::Local(local_file.clone()),
                ..managed_config(&local_dir)
            },
            Arc::new(|_| {}),
        );
        let st_present = engine_present.model_status();
        assert_eq!(
            st_present,
            ModelStatus {
                missing_path: None,
                loaded: false,
                can_download: false,
            },
            "managed local present stays cold without trying to parse dummy file"
        );
        assert!(st_present.is_installed(), "installed");
        let _r2 = engine_present.shutdown();
    }

    fn spawn_http_model_probe() -> (
        u16,
        Arc<AtomicU32>,
        Arc<std::sync::atomic::AtomicBool>,
        thread::JoinHandle<()>,
    ) {
        use std::io::{BufRead as _, BufReader, Write as _};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let hits = Arc::new(AtomicU32::new(0));
        let stop_probe = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let probe = {
            let hits = Arc::clone(&hits);
            let stop_probe = Arc::clone(&stop_probe);
            thread::spawn(move || {
                while !stop_probe.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _prev = hits.fetch_add(1, Ordering::SeqCst);
                            let mut reader = BufReader::new(stream);
                            let mut line = String::new();
                            while reader.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                                line.clear();
                            }
                            let _w = reader.get_mut().write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd",
                            );
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        (port, hits, stop_probe, probe)
    }

    #[test]
    fn native_open_managed_download_stays_cold_and_downloads_explicitly_over_local_http() {
        let dl_dir = TempDir::new().unwrap();
        let (port, hits, stop_probe, probe) = spawn_http_model_probe();
        let src = Source {
            url: format!("http://127.0.0.1:{port}/model.bin"),
            bytes: 4,
            sha256: ABCD.into(),
        };
        let (tx, rx) = mpsc::channel();
        let engine_dl = Engine::open(
            EngineConfig {
                model: ModelSource::Download(src.clone()),
                ..managed_config(&dl_dir)
            },
            events(Mutex::new(tx)),
        );
        thread::sleep(Duration::from_millis(80));
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "managed download open never hits HTTP automatically"
        );
        let expected_path = dl_dir.path().join("models/ggml-large-v3-turbo.bin");
        assert_eq!(
            engine_dl.model_status(),
            ModelStatus {
                missing_path: Some(expected_path.display().to_string()),
                loaded: false,
                can_download: true,
            },
            "missing download-capable model reported before download"
        );
        assert_eq!(
            engine_dl.settings().model_folder,
            default_model(&dl_dir),
            "settings available immediately while cold"
        );

        let _started = engine_dl.download_model().unwrap();
        let _done = until(&rx, |s| s.download.is_none()).unwrap();
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "explicit download_model fetched once from local HTTP probe"
        );
        assert_eq!(
            std::fs::read(&expected_path).unwrap(),
            b"abcd",
            "model installed to disk"
        );
        let after_dl = engine_dl.model_status();
        assert_eq!(
            after_dl,
            ModelStatus {
                missing_path: None,
                loaded: false,
                can_download: true,
            },
            "explicit managed download stays cold and keeps can_download == true"
        );
        assert!(after_dl.is_installed(), "installed after download");
        assert_eq!(
            engine_dl.download_model(),
            Err(EngineError::Refused(DictationError::NoDownload)),
            "cannot re-download once installed"
        );
        let _r1 = engine_dl.shutdown();

        let engine_reopen = Engine::open(
            EngineConfig {
                model: ModelSource::Download(src),
                ..managed_config(&dl_dir)
            },
            Arc::new(|_| {}),
        );
        thread::sleep(Duration::from_millis(80));
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "reopening managed download with present file makes no HTTP request"
        );
        assert_eq!(
            engine_reopen.model_status(),
            ModelStatus {
                missing_path: None,
                loaded: false,
                can_download: true,
            },
            "present managed download stays cold with can_download == true"
        );
        let _r2 = engine_reopen.shutdown();
        stop_probe.store(true, Ordering::SeqCst);
        probe.join().unwrap();
    }

    #[test]
    fn managed_record_preserves_idle_and_finished_sessions_on_readiness_refusal() {
        let dir = TempDir::new().unwrap();
        let model_file = dir.path().join("models/ggml-large-v3-turbo.bin");
        let fakes = Fakes::with(FakeTranscriber {
            model: Some(model_file.clone()),
            ..FakeTranscriber::default()
        });
        let (engine, rx) = fakes.open(managed_config(&dir));
        let idle_before = engine.state();
        assert_eq!(idle_before.phase, Phase::Idle, "starts Idle");
        assert_eq!(
            engine.record(),
            Err(EngineError::Refused(DictationError::ModelMissing(
                model_missing(&model_file.display().to_string())
            ))),
            "missing file refuses record"
        );
        assert_eq!(
            engine.state(),
            idle_before,
            "Idle session preserved on missing refusal"
        );
        assert!(rx.try_recv().is_err(), "no event emitted on refusal");

        std::fs::create_dir_all(model_file.parent().unwrap()).unwrap();
        std::fs::write(&model_file, b"model").unwrap();
        let idle_cold = engine.state();
        assert_eq!(
            engine.record(),
            Err(EngineError::Refused(DictationError::ModelNotLoaded)),
            "cold installed model refuses record with ModelNotLoaded"
        );
        assert_eq!(engine.state(), idle_cold, "Idle preserved on cold record");
        assert_eq!(
            engine.toggle(),
            Err(EngineError::Refused(DictationError::ModelNotLoaded)),
            "toggle from Idle refuses before New"
        );
        assert_eq!(engine.state(), idle_cold, "Idle preserved on cold toggle");

        engine.load_model().unwrap();
        let _rec = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE),
            Ok("hello world".to_string()),
            "managed transcription succeeds when loaded"
        );
        assert_eq!(
            (
                fakes.transcriber.loaded_decodes.load(Ordering::SeqCst),
                fakes.transcriber.eager_decodes.load(Ordering::SeqCst),
            ),
            (1, 0),
            "managed segment used transcribe_loaded, not eager transcribe"
        );
        assert_eq!(engine.unload_model(), Ok(true), "unloaded while Finished");
        let finished_before = engine.state();
        assert_eq!(finished_before.phase, Phase::Finished, "Finished");
        assert_eq!(
            engine.record(),
            Err(EngineError::Refused(DictationError::ModelNotLoaded)),
            "refused from Finished while cold"
        );
        assert_eq!(
            engine.state(),
            finished_before,
            "Finished session preserved on cold refusal"
        );
        assert!(
            dir.path().join("segments/transcript.txt").is_file(),
            "transcript file on disk was not wiped by Action::New"
        );
        assert_eq!(
            engine.toggle(),
            Err(EngineError::Refused(DictationError::ModelNotLoaded)),
            "toggle from Finished preserves session on cold refusal"
        );
        assert_eq!(
            engine.state(),
            finished_before,
            "Finished still preserved after refused toggle"
        );

        engine.load_model().unwrap();
        assert_eq!(
            fakes.transcriber.loads.load(Ordering::SeqCst),
            2,
            "reloaded after release"
        );
        let _rec2 = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE),
            Ok("hello world".to_string()),
            "second session succeeds after load-release-load"
        );
        let _r1 = engine.shutdown();
    }

    #[test]
    fn model_status_returns_from_event_state_while_gated_decode_holds_context_mutex() {
        let dir = TempDir::new().unwrap();
        let (transcriber, entered) = FakeTranscriber::default().entering();
        let (transcriber, decode_gate) = transcriber.gated();
        let fakes = Fakes::with(transcriber);

        let engine_slot: Arc<std::sync::OnceLock<Engine>> = Arc::new(std::sync::OnceLock::new());
        let observed: Arc<Mutex<Vec<(Phase, ModelStatus)>>> = Arc::default();
        let events_cb: Arc<dyn Fn(Event) + Send + Sync> = {
            let engine_slot = Arc::clone(&engine_slot);
            let observed = Arc::clone(&observed);
            Arc::new(move |event| {
                if let Event::State(snapshot) = event
                    && let Some(engine) = engine_slot.get()
                {
                    let status = engine.model_status();
                    observed.lock().unwrap().push((snapshot.phase, status));
                }
            })
        };

        let recorder = fakes.recorder.clone();
        let transcriber_box = fakes.transcriber.clone();
        let downloader = fakes.downloader.clone();
        let encoder = fakes.encoder.clone();
        let summarizer = fakes.summarizer.clone();
        let cleaner = fakes.cleaner.clone();
        let warmer = fakes.warmer.clone();
        let engine = Engine::with_adapters(
            managed_config(&dir),
            move |_level| scriber_engine::Adapters {
                recorder: Box::new(recorder),
                transcriber: Box::new(transcriber_box),
                downloader: Box::new(downloader),
                clock: Box::new(crate::common::FakeClock),
                encoder: Box::new(encoder),
                summarizer: Box::new(summarizer),
                cleaner: Box::new(cleaner),
                warmer: Arc::new(warmer),
                trash: crate::common::test_trash,
                paster: Arc::new(scriber_engine::NoPaster),
                claude: Arc::new(scriber_engine::NoLauncher),
                system_audio: None,
            },
            events_cb,
        );
        assert!(engine_slot.set(engine.clone()).is_ok(), "engine stored");

        engine.load_model().unwrap();
        let _rec = engine.record().unwrap();
        let _paused = engine.pause().unwrap();
        entered.recv_timeout(PATIENCE).unwrap();

        let _done = engine.stop().unwrap();
        let seen = observed.lock().unwrap().clone();
        assert!(
            seen.iter().any(|(phase, st)| *phase == Phase::Transcribing
                && st.loaded
                && st.is_installed()
                && st.can_download),
            "model_status returned from Event::State during gated decode: {seen:?}"
        );

        decode_gate.send(()).unwrap();
        assert_eq!(
            engine.wait(PATIENCE),
            Ok("hello world".to_string()),
            "decode finishes after unblocking"
        );
        let _r1 = engine.shutdown();
    }

    #[test]
    fn overlapping_load_model_shares_one_context_initialization() {
        let dir = TempDir::new().unwrap();
        let model_file = dir.path().join("models/ggml-large-v3-turbo.bin");
        std::fs::create_dir_all(model_file.parent().unwrap()).unwrap();
        std::fs::write(&model_file, b"model").unwrap();
        let (transcriber, load_entered, load_gate) = FakeTranscriber {
            model: Some(model_file),
            ..FakeTranscriber::default()
        }
        .gated_load();
        let fakes = Fakes::with(transcriber);
        let (engine, _rx) = fakes.open(managed_config(&dir));

        let t1 = {
            let engine = engine.clone();
            thread::spawn(move || engine.load_model())
        };
        load_entered.recv_timeout(PATIENCE).unwrap();
        let t2 = {
            let engine = engine.clone();
            thread::spawn(move || engine.load_model())
        };
        thread::sleep(Duration::from_millis(60));
        assert!(
            !engine.model_status().loaded,
            "not yet resident while initializer is gated"
        );
        load_gate.send(()).unwrap();
        assert_eq!(t1.join().unwrap(), Ok(()), "first load succeeds");
        assert_eq!(t2.join().unwrap(), Ok(()), "overlapping load succeeds");
        assert_eq!(
            fakes.transcriber.loads.load(Ordering::SeqCst),
            1,
            "overlapping load_model calls share a single context initialization"
        );
        assert!(engine.model_status().loaded, "resident after shared load");
        let _r1 = engine.shutdown();
    }

    #[test]
    fn load_model_retries_backend_failure_and_detects_file_disappearing_during_warm() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("models/ggml-large-v3-turbo.bin");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"model").unwrap();
        let transcriber = FakeTranscriber {
            model: Some(file),
            ..FakeTranscriber::default()
        };
        transcriber
            .load_results
            .lock()
            .unwrap()
            .push_back(Err("metal init failed".to_string()));
        let fakes = Fakes::with(transcriber);
        let (engine, _rx) = fakes.open(managed_config(&dir));
        assert_eq!(
            engine.load_model(),
            Err(EngineError::Failed("metal init failed".to_string())),
            "present-file backend error surfaces as EngineError::Failed"
        );
        assert!(!engine.model_status().loaded, "stays unloaded after fail");
        assert_eq!(engine.load_model(), Ok(()), "retry succeeds");
        assert_eq!(
            fakes.transcriber.loads.load(Ordering::SeqCst),
            2,
            "initializer ran again on retry"
        );
        assert!(engine.model_status().loaded, "loaded after retry");
        let _r1 = engine.shutdown();

        let dir2 = TempDir::new().unwrap();
        let file2 = dir2.path().join("models/ggml-large-v3-turbo.bin");
        std::fs::create_dir_all(file2.parent().unwrap()).unwrap();
        std::fs::write(&file2, b"model").unwrap();
        let (transcriber2, entered2, gate2) = FakeTranscriber {
            model: Some(file2.clone()),
            ..FakeTranscriber::default()
        }
        .gated_load();
        transcriber2
            .load_results
            .lock()
            .unwrap()
            .push_back(Err("cannot open deleted file".to_string()));
        let fakes2 = Fakes::with(transcriber2);
        let (engine2, _rx2) = fakes2.open(managed_config(&dir2));
        let loader = {
            let engine2 = engine2.clone();
            thread::spawn(move || engine2.load_model())
        };
        entered2.recv_timeout(PATIENCE).unwrap();
        std::fs::remove_file(&file2).unwrap();
        gate2.send(()).unwrap();
        assert_eq!(
            loader.join().unwrap(),
            Err(EngineError::Refused(DictationError::ModelMissing(
                model_missing(&file2.display().to_string())
            ))),
            "file disappearing during warm returns Refused(ModelMissing)"
        );
        let _r2 = engine2.shutdown();
    }

    #[test]
    fn load_model_refuses_active_download_even_when_destination_file_is_visible() {
        let dir = TempDir::new().unwrap();
        let (mut fakes, mut c) = downloading(&dir);
        c.model_lifecycle = ModelLifecycle::Managed;
        let (downloader, dl_gate) = fakes.downloader.clone().gated();
        fakes.downloader = downloader;
        let (engine, rx) = fakes.open(c);
        let model_file = dir.path().join("models/ggml-large-v3-turbo.bin");

        let _started = engine.download_model().unwrap();
        reaches(&fakes.downloader.opens, 1);
        std::fs::create_dir_all(model_file.parent().unwrap()).unwrap();
        std::fs::write(&model_file, b"abcd").unwrap();
        assert!(
            engine.model_status().is_installed(),
            "destination file is visible on disk"
        );
        assert_eq!(
            engine.load_model(),
            Err(EngineError::Refused(DictationError::ModelMissing(
                DOWNLOADING.to_string()
            ))),
            "load_model refuses while fetch is running even when destination file exists"
        );
        assert_eq!(
            engine.unload_model(),
            Err(EngineError::ModelBusy),
            "unload_model refuses while fetch is running"
        );
        dl_gate.send(()).unwrap();
        let _done = until(&rx, |s| s.download.is_none()).unwrap();
        assert_eq!(
            engine.load_model(),
            Ok(()),
            "load_model succeeds after fetch completes"
        );
        let _r1 = engine.shutdown();
    }

    #[test]
    fn active_load_blocks_eligible_download_while_preserving_local_and_no_download() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("models/ggml-large-v3-turbo.bin");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"abcd").unwrap();
        let (transcriber, entered, gate) = FakeTranscriber {
            model: Some(file.clone()),
            ..FakeTranscriber::default()
        }
        .gated_load();
        let fakes = Fakes {
            transcriber,
            downloader: FakeDownloader {
                body: b"abcd".to_vec(),
                ..FakeDownloader::default()
            },
            ..Fakes::default()
        };
        let mut c = managed_config(&dir);
        c.model = ModelSource::Download(Source {
            url: "fake://model".into(),
            bytes: 4,
            sha256: ABCD.into(),
        });
        let (engine, _rx) = fakes.open(c);
        let loader = {
            let engine = engine.clone();
            thread::spawn(move || engine.load_model())
        };
        entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            engine.download_model(),
            Err(EngineError::Refused(DictationError::NoDownload)),
            "installed model during active load still returns NoDownload"
        );
        assert_eq!(
            engine.unload_model(),
            Err(EngineError::ModelBusy),
            "unload_model refuses during active load"
        );
        std::fs::remove_file(&file).unwrap();
        assert_eq!(
            engine.download_model(),
            Err(EngineError::ModelBusy),
            "eligible download during active load is blocked with ModelBusy"
        );
        assert_eq!(
            fakes.downloader.opens.load(Ordering::SeqCst),
            0,
            "no download request started"
        );
        gate.send(()).unwrap();
        assert_eq!(loader.join().unwrap(), Ok(()), "in-flight load finishes");
        let _r1 = engine.shutdown();

        let dir2 = TempDir::new().unwrap();
        let file2 = dir2.path().join("local.bin");
        std::fs::write(&file2, b"abcd").unwrap();
        let (transcriber2, entered2, gate2) = FakeTranscriber {
            model: Some(file2.clone()),
            ..FakeTranscriber::default()
        }
        .gated_load();
        let fakes2 = Fakes::with(transcriber2);
        let mut c2 = managed_config(&dir2);
        c2.model = ModelSource::Local(file2);
        let (engine2, _rx2) = fakes2.open(c2);
        let loader2 = {
            let engine2 = engine2.clone();
            thread::spawn(move || engine2.load_model())
        };
        entered2.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            engine2.download_model(),
            Err(EngineError::Refused(DictationError::LocalModel)),
            "local source during active load preserves LocalModel"
        );
        gate2.send(()).unwrap();
        assert_eq!(loader2.join().unwrap(), Ok(()), "local load finishes");
        let _r2 = engine2.shutdown();
    }

    #[test]
    fn unload_model_refuses_recording_pause_transcribing_and_allows_non_speech_summary() {
        let dir = TempDir::new().unwrap();
        let (transcriber, entered) = FakeTranscriber::default().entering();
        let (transcriber, decode_gate) = transcriber.gated();
        let (summarizer, summary_gate) = FakeSummarizer::gated();
        let fakes = Fakes {
            transcriber,
            summarizer,
            ..Fakes::default()
        };
        let (engine, rx) = fakes.open(EngineConfig {
            library: true,
            ..managed_config(&dir)
        });
        assert_eq!(
            engine.unload_model(),
            Ok(false),
            "unload on idle cold engine returns Ok(false)"
        );
        {
            let e = engine.clone();
            bounded(move || e.load_model()).unwrap();
        }

        let _rec = engine.record().unwrap();
        assert_eq!(
            engine.unload_model(),
            Err(EngineError::ModelBusy),
            "refused while Recording"
        );
        assert_eq!(
            engine.state().phase,
            Phase::Recording,
            "recording preserved"
        );
        assert!(engine.model_status().loaded, "model stayed loaded");

        let _paused = engine.pause().unwrap();
        entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            engine.unload_model(),
            Err(EngineError::ModelBusy),
            "refused while Paused with pending segment"
        );
        decode_gate.send(()).unwrap();
        let _settled_part = until(&rx, |s| s.phase == Phase::Paused && s.pending == 0).unwrap();
        assert_eq!(
            engine.unload_model(),
            Err(EngineError::ModelBusy),
            "refused while Paused even after all segments finished"
        );

        let _resumed = engine.resume().unwrap();
        let _stopping = engine.stop().unwrap();
        entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            engine.unload_model(),
            Err(EngineError::ModelBusy),
            "refused while Transcribing"
        );
        decode_gate.send(()).unwrap();
        assert_eq!(
            engine.wait(PATIENCE),
            Ok("hello world\n\nhello world".to_string()),
            "preserved recording finished with both segments"
        );

        assert_eq!(
            engine.unload_model(),
            Ok(true),
            "unload succeeds while non-speech library Summary job is running"
        );
        assert!(!engine.model_status().loaded, "model released");
        {
            let e = engine.clone();
            assert_eq!(
                bounded(move || e.unload_model()),
                Ok(false),
                "second unload returns Ok(false)"
            );
        }
        drop(summary_gate);
        let _r1 = engine.shutdown();
    }

    #[test]
    fn unload_model_refuses_outstanding_obsolete_segment_after_discard_and_startup_warm() {
        let dir = TempDir::new().unwrap();
        let (transcriber, entered) = FakeTranscriber::default().entering();
        let (transcriber, decode_gate) = transcriber.gated();
        let fakes = Fakes::with(transcriber);
        let (engine, rx) = fakes.open(managed_config(&dir));
        engine.load_model().unwrap();
        let _rec = engine.record().unwrap();
        let _paused = engine.pause().unwrap();
        entered.recv_timeout(PATIENCE).unwrap();
        let discarded = engine.discard().unwrap();
        assert_eq!(discarded.phase, Phase::Ready, "discarded to Ready");
        while rx.try_recv().is_ok() {}
        assert_eq!(
            engine.unload_model(),
            Err(EngineError::ModelBusy),
            "refused while obsolete Segment job from before Discard is still in flight"
        );
        decode_gate.send(()).unwrap();
        let _late = until(&rx, |s| s.phase == Phase::Ready).unwrap();
        assert_eq!(
            engine.unload_model(),
            Ok(true),
            "unload succeeds once obsolete Segment job finishes"
        );
        let _r1 = engine.shutdown();

        let dir2 = TempDir::new().unwrap();
        let (transcriber2, warm_entered, warm_gate) = FakeTranscriber::default().gated_load();
        let fakes2 = Fakes::with(transcriber2);
        let (engine2, rx2) = fakes2.open(config(&dir2));
        warm_entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            engine2.unload_model(),
            Err(EngineError::ModelBusy),
            "refused while startup Warm job is running"
        );
        warm_gate.send(()).unwrap();
        let _warm_done = until(&rx2, |_| true).unwrap();
        assert_eq!(
            engine2.unload_model(),
            Ok(true),
            "unload succeeds once Warm job completes"
        );
        let _r2 = engine2.shutdown();
    }

    #[test]
    fn release_reservation_gates_speech_routes_before_residency_changes() {
        let dir = TempDir::new().unwrap();
        let model_file = dir.path().join("models/ggml-large-v3-turbo.bin");
        std::fs::create_dir_all(model_file.parent().unwrap()).unwrap();
        std::fs::write(&model_file, b"abcd").unwrap();
        let (transcriber, rel_entered, rel_gate) = FakeTranscriber {
            model: Some(model_file.clone()),
            ..FakeTranscriber::default()
        }
        .gated_release();
        let fakes = Fakes::with(transcriber);
        let (engine, _rx) = fakes.open(managed_config(&dir));
        engine.load_model().unwrap();

        let unloader = {
            let engine = engine.clone();
            thread::spawn(move || engine.unload_model())
        };
        rel_entered.recv_timeout(PATIENCE).unwrap();
        assert!(
            engine.model_status().loaded,
            "residency has not changed yet at the release gate"
        );

        let before_idle = engine.state();
        assert_eq!(
            engine.record(),
            Err(EngineError::ModelBusy),
            "record() gated during release before New"
        );
        assert_eq!(engine.state(), before_idle, "Idle preserved");
        assert_eq!(
            engine.toggle(),
            Err(EngineError::ModelBusy),
            "toggle() from Idle gated during release before New"
        );
        assert_eq!(engine.state(), before_idle, "Idle still preserved");
        assert_eq!(
            engine.act(Action::Resume, ""),
            Err(EngineError::ModelBusy),
            "act(Resume) gated during release"
        );

        let ready = engine.act(Action::New, "").unwrap();
        assert_eq!(ready.phase, Phase::Ready, "Ready");
        assert_eq!(
            engine.act(Action::Record, ""),
            Err(EngineError::ModelBusy),
            "act(Record) gated during release before recorder start"
        );
        assert_eq!(engine.state(), ready, "Ready preserved");
        assert_eq!(
            fakes.recorder.starts.load(Ordering::SeqCst),
            0,
            "microphone never started during release"
        );

        assert_eq!(
            engine.act(Action::DownloadModel, ""),
            Err(EngineError::Refused(DictationError::NoDownload)),
            "installed DownloadModel preserves NoDownload during release"
        );
        std::fs::remove_file(&model_file).unwrap();
        assert_eq!(
            engine.act(Action::DownloadModel, ""),
            Err(EngineError::ModelBusy),
            "eligible DownloadModel gated with ModelBusy during release"
        );
        assert_eq!(
            fakes.downloader.opens.load(Ordering::SeqCst),
            0,
            "no download started during release"
        );

        rel_gate.send(()).unwrap();
        assert_eq!(unloader.join().unwrap(), Ok(true), "release completed");
        let _r1 = engine.shutdown();
    }

    #[test]
    fn release_reservation_gates_retry_excludes_paused_and_queues_load_and_unload_waiters() {
        let dir_fail = TempDir::new().unwrap();
        write(&dir_fail, "segments/segment-0000.wav", b"RIFF");
        let (tr_fail, fail_entered, fail_gate) = FakeTranscriber::default().gated_release();
        let (eng_fail, _rx_fail) = Fakes::with(tr_fail).open(managed_config(&dir_fail));
        assert_eq!(eng_fail.state().phase, Phase::Failed, "recovered Failed");
        eng_fail.load_model().unwrap();
        let fail_unloader = {
            let eng_fail = eng_fail.clone();
            thread::spawn(move || eng_fail.unload_model())
        };
        fail_entered.recv_timeout(PATIENCE).unwrap();
        let before_fail = eng_fail.state();
        assert_eq!(
            eng_fail.act(Action::Retry, ""),
            Err(EngineError::ModelBusy),
            "act(Retry) gated during release"
        );
        assert_eq!(eng_fail.state(), before_fail, "Failed preserved");
        fail_gate.send(()).unwrap();
        assert_eq!(fail_unloader.join().unwrap(), Ok(true), "release finished");
        let _r1 = eng_fail.shutdown();

        let dir = TempDir::new().unwrap();
        let (tr, rel_entered, rel_gate) = FakeTranscriber::default().gated_release();
        let fakes = Fakes::with(tr);
        let (engine, _rx) = fakes.open(managed_config(&dir));
        engine.load_model().unwrap();
        let _r = engine.record().unwrap();
        let _p = engine.pause().unwrap();
        assert_eq!(
            engine.unload_model(),
            Err(EngineError::ModelBusy),
            "Paused state cannot reserve release"
        );
        assert_eq!(
            engine.press_pause().unwrap().phase,
            Phase::Recording,
            "press_pause resumes normally"
        );
        let _text = engine.stop_and_wait(PATIENCE).unwrap();

        // Waiting load_model warms ONLY AFTER release finishes.
        let (load_res_tx, load_res_rx) = mpsc::channel();
        let rel2 = {
            let engine = engine.clone();
            thread::spawn(move || engine.unload_model())
        };
        rel_entered.recv_timeout(PATIENCE).unwrap();
        let loads_before = fakes.transcriber.loads.load(Ordering::SeqCst);
        let waiter_load = {
            let engine = engine.clone();
            thread::spawn(move || load_res_tx.send(engine.load_model()).unwrap())
        };
        assert!(
            load_res_rx.recv_timeout(Duration::from_millis(80)).is_err(),
            "waiting load_model blocks during reserved release"
        );
        assert_eq!(
            fakes.transcriber.loads.load(Ordering::SeqCst),
            loads_before,
            "waiting load_model does not warm before release completes"
        );
        rel_gate.send(()).unwrap();
        assert_eq!(rel2.join().unwrap(), Ok(true), "release finished");
        assert_eq!(
            load_res_rx.recv_timeout(PATIENCE),
            Ok(Ok(())),
            "waiting load_model warmed and succeeded after release"
        );
        waiter_load.join().unwrap();
        assert_eq!(
            fakes.transcriber.loads.load(Ordering::SeqCst),
            loads_before + 1,
            "warmed once after release"
        );
        assert!(engine.model_status().loaded, "loaded after waiting load");

        // Waiting second unload_model returns Ok(false) absent an intervening load.
        let (u2_tx, u2_rx) = mpsc::channel();
        let rel3 = {
            let engine = engine.clone();
            thread::spawn(move || engine.unload_model())
        };
        rel_entered.recv_timeout(PATIENCE).unwrap();
        let waiter_unload = {
            let engine = engine.clone();
            thread::spawn(move || u2_tx.send(engine.unload_model()).unwrap())
        };
        assert!(
            u2_rx.recv_timeout(Duration::from_millis(80)).is_err(),
            "second unload_model waits through reserved release"
        );
        rel_gate.send(()).unwrap();
        assert_eq!(rel3.join().unwrap(), Ok(true), "first unload freed model");
        // The waiting second unload now enters release() after the first finished.
        rel_entered.recv_timeout(PATIENCE).unwrap();
        rel_gate.send(()).unwrap();
        assert_eq!(
            u2_rx.recv_timeout(PATIENCE),
            Ok(Ok(false)),
            "waiting second unload returns Ok(false) once first release freed it"
        );
        waiter_unload.join().unwrap();
        let _r2 = engine.shutdown();
    }

    #[test]
    fn shutdown_wakes_lifecycle_waiters_without_warm_and_waits_for_destruction() {
        let dir = TempDir::new().unwrap();
        let (tr, rel_entered, rel_gate) = FakeTranscriber::default().gated_release();
        let (tr, drop_entered, drop_gate) = tr.gated_drop();
        let fakes = Fakes::with(tr);
        let (engine, _rx) = fakes.open(managed_config(&dir));
        engine.load_model().unwrap();
        let loads_before = fakes.transcriber.loads.load(Ordering::SeqCst);

        let releaser = {
            let engine = engine.clone();
            thread::spawn(move || engine.unload_model())
        };
        rel_entered.recv_timeout(PATIENCE).unwrap();

        let (load_tx, load_rx) = mpsc::channel();
        let load_waiter = {
            let engine = engine.clone();
            thread::spawn(move || load_tx.send(engine.load_model()).unwrap())
        };
        let (unload_tx, unload_rx) = mpsc::channel();
        let unload_waiter = {
            let engine = engine.clone();
            thread::spawn(move || unload_tx.send(engine.unload_model()).unwrap())
        };
        thread::sleep(Duration::from_millis(60));

        let (shut_tx, shut_rx) = mpsc::channel();
        let shutter = {
            let engine = engine.clone();
            thread::spawn(move || shut_tx.send(engine.shutdown()).unwrap())
        };

        assert_eq!(
            load_rx.recv_timeout(PATIENCE),
            Ok(Err(EngineError::ShutDown)),
            "waiting load_model woken with ShutDown"
        );
        assert_eq!(
            unload_rx.recv_timeout(PATIENCE),
            Ok(Err(EngineError::ShutDown)),
            "waiting unload_model woken with ShutDown"
        );
        load_waiter.join().unwrap();
        unload_waiter.join().unwrap();
        assert_eq!(
            fakes.transcriber.loads.load(Ordering::SeqCst),
            loads_before,
            "shutdown woke load_model without warming"
        );

        // Shutdown immediately runs terminal close and blocks in context Drop
        // while releaser is still paused at rel_gate.
        drop_entered.recv_timeout(PATIENCE).unwrap();
        assert!(
            shut_rx.recv_timeout(Duration::from_millis(80)).is_err(),
            "shutdown waits for resident context destruction"
        );
        assert_eq!(
            fakes.transcriber.destructions.load(Ordering::SeqCst),
            0,
            "destruction not yet complete"
        );

        drop_gate.send(()).unwrap();
        let report = shut_rx.recv_timeout(PATIENCE).unwrap();
        assert!(report.first, "first shutdown");
        assert!(report.freed_model, "shutdown freed the resident context");
        assert_eq!(
            fakes.transcriber.destructions.load(Ordering::SeqCst),
            1,
            "destruction completed before shutdown returned"
        );
        rel_gate.send(()).unwrap();
        assert_eq!(
            releaser.join().unwrap(),
            Ok(false),
            "in-flight release observes empty cell after shutdown freed it"
        );
        shutter.join().unwrap();
        assert_eq!(
            engine.load_model(),
            Err(EngineError::ShutDown),
            "load_model refused after shutdown"
        );
        assert_eq!(
            engine.unload_model(),
            Err(EngineError::ShutDown),
            "unload_model refused after shutdown"
        );
        assert!(
            !engine.model_status().loaded,
            "status still readable after shutdown"
        );
    }

    #[test]
    fn admitted_load_overtaken_by_shutdown_returns_shut_down_and_destruction_precedes_return() {
        let dir = TempDir::new().unwrap();
        let (tr, load_entered, load_gate) = FakeTranscriber::default().gated_load();
        let (tr, drop_entered, drop_gate) = tr.gated_drop();
        let fakes = Fakes::with(tr);
        let (engine, _rx) = fakes.open(managed_config(&dir));

        let first_load = {
            let engine = engine.clone();
            thread::spawn(move || engine.load_model())
        };
        load_entered.recv_timeout(PATIENCE).unwrap();
        let overtaken = {
            let engine = engine.clone();
            thread::spawn(move || engine.load_model())
        };
        thread::sleep(Duration::from_millis(60));
        let (shut_tx, shut_rx) = mpsc::channel();
        let shutter = {
            let engine = engine.clone();
            thread::spawn(move || shut_tx.send(engine.shutdown()).unwrap())
        };
        thread::sleep(Duration::from_millis(60));
        load_gate.send(()).unwrap();
        assert_eq!(first_load.join().unwrap(), Ok(()), "first load completed");
        assert_eq!(
            overtaken.join().unwrap(),
            Err(EngineError::ShutDown),
            "admitted load overtaken by shutdown returns ShutDown"
        );
        drop_entered.recv_timeout(PATIENCE).unwrap();
        assert!(
            shut_rx.recv_timeout(Duration::from_millis(80)).is_err(),
            "shutdown waits for context Drop"
        );
        drop_gate.send(()).unwrap();
        let report = shut_rx.recv_timeout(PATIENCE).unwrap();
        assert!(report.freed_model, "shutdown freed the loaded context");
        assert_eq!(
            fakes.transcriber.destructions.load(Ordering::SeqCst),
            1,
            "context destroyed before shutdown returned"
        );
        shutter.join().unwrap();
    }

    #[test]
    fn unwind_in_speech_worker_load_and_release_leaves_no_stranded_busy_state() {
        let dir = TempDir::new().unwrap();
        let (tr, entered) = FakeTranscriber::default().entering();
        let (tr, decode_gate) = tr.gated();
        let fakes = Fakes::with(tr);
        let (engine, _rx) = fakes.open(managed_config(&dir));
        engine.load_model().unwrap();
        let _rec = engine.record().unwrap();
        let _paused = engine.pause().unwrap();
        entered.recv_timeout(PATIENCE).unwrap();
        let _discarded = engine.discard().unwrap();
        assert_eq!(
            engine.unload_model(),
            Err(EngineError::ModelBusy),
            "busy while obsolete Segment worker is gated"
        );
        fakes
            .transcriber
            .panic_on_decode
            .store(true, Ordering::SeqCst);
        decode_gate.send(()).unwrap();

        let started = Instant::now();
        loop {
            match engine.unload_model() {
                Ok(true) => break,
                Err(EngineError::ModelBusy) if started.elapsed() < PATIENCE => {
                    thread::sleep(Duration::from_millis(10));
                }
                other => {
                    assert_eq!(
                        other,
                        Ok(true),
                        "expected Ok(true) after worker unwind, got {other:?}"
                    );
                }
            }
        }
        assert!(
            !engine.model_status().loaded,
            "model unloaded cleanly after speech worker unwind"
        );

        fakes
            .transcriber
            .panic_on_load
            .store(true, Ordering::SeqCst);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let e = engine.clone();
            let _res = bounded(move || e.load_model());
        }));
        assert!(panicked.is_err(), "load panic caught");
        {
            let e = engine.clone();
            assert_eq!(
                bounded(move || e.unload_model()),
                Ok(false),
                "active_loads cleared on load unwind (not stranded in ModelBusy)"
            );
        }
        {
            let e = engine.clone();
            assert_eq!(
                bounded(move || e.load_model()),
                Ok(()),
                "load_model works again after load unwind"
            );
        }

        fakes
            .transcriber
            .panic_on_release
            .store(true, Ordering::SeqCst);
        let panicked_rel = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _res = engine.unload_model();
        }));
        assert!(panicked_rel.is_err(), "release panic caught");
        {
            let e = engine.clone();
            assert_eq!(
                bounded(move || e.unload_model()),
                Ok(true),
                "releasing reservation cleared on release unwind"
            );
        }
        {
            let e = engine.clone();
            assert_eq!(
                bounded(move || e.load_model()),
                Ok(()),
                "load_model works again after release unwind"
            );
        }
        let _r1 = engine.shutdown();
    }

    #[test]
    fn engine_config_defaults_to_learned_first_and_applies_vocabulary_order_for_fresh_sessions() {
        assert_eq!(
            EngineConfig::new("/data").vocabulary_order,
            VocabularyOrder::LearnedFirst,
            "EngineConfig::new defaults to LearnedFirst"
        );
        assert_eq!(
            VocabularyOrder::default(),
            VocabularyOrder::LearnedFirst,
            "VocabularyOrder::default is LearnedFirst"
        );

        let paths = [
            (
                ModelLifecycle::Eager,
                ModelSource::Local(PathBuf::from("/model.bin")),
            ),
            (
                ModelLifecycle::Eager,
                ModelSource::Download(Source::default()),
            ),
            (
                ModelLifecycle::Managed,
                ModelSource::Local(PathBuf::from("/model.bin")),
            ),
            (
                ModelLifecycle::Managed,
                ModelSource::Download(Source::default()),
            ),
        ];

        for (lifecycle, model) in paths {
            let dir = TempDir::new().unwrap();
            write(&dir, "learned.txt", b"tightbeam\nonlylearned\n");
            write(&dir, "vocabulary.txt", b"First\nTightBeam\n");
            let fakes = Fakes::default();
            let (engine, _events) = fakes.open(EngineConfig {
                model_lifecycle: lifecycle,
                model,
                vocabulary_order: VocabularyOrder::VocabularyFirst,
                ..config(&dir)
            });
            if lifecycle == ModelLifecycle::Managed {
                engine.load_model().unwrap();
            }
            let _rec = engine.record().unwrap();
            let _text = engine.stop_and_wait(PATIENCE).unwrap();
            let prompt = fakes
                .transcriber
                .prompts
                .lock()
                .unwrap()
                .last()
                .cloned()
                .flatten()
                .unwrap();
            assert!(
                prompt.ends_with("Glossary: First, TightBeam, onlylearned."),
                "fresh {lifecycle:?} prompt: {prompt}"
            );
            let _report = engine.shutdown();
        }

        let default_dir = TempDir::new().unwrap();
        write(&default_dir, "learned.txt", b"tightbeam\nonlylearned\n");
        write(&default_dir, "vocabulary.txt", b"First\nTightBeam\n");
        let default_fakes = Fakes::default();
        let (default_engine, _default_events) = default_fakes.open(config(&default_dir));
        let _default_rec = default_engine.record().unwrap();
        let _default_text = default_engine.stop_and_wait(PATIENCE).unwrap();
        let default_prompt = default_fakes
            .transcriber
            .prompts
            .lock()
            .unwrap()
            .last()
            .cloned()
            .flatten()
            .unwrap();
        assert!(
            default_prompt.ends_with("Glossary: tightbeam, onlylearned, First."),
            "default LearnedFirst prompt: {default_prompt}"
        );
        let _default_report = default_engine.shutdown();
    }

    #[test]
    fn engine_with_adapters_applies_vocabulary_order_to_recovered_sessions_on_every_launch_path() {
        let wav = scriber_core::audio::encode_wav(&vec![0.5_f32; 16_000]);
        let paths = [
            (
                ModelLifecycle::Eager,
                ModelSource::Local(PathBuf::from("/model.bin")),
            ),
            (
                ModelLifecycle::Eager,
                ModelSource::Download(Source::default()),
            ),
            (
                ModelLifecycle::Managed,
                ModelSource::Local(PathBuf::from("/model.bin")),
            ),
            (
                ModelLifecycle::Managed,
                ModelSource::Download(Source::default()),
            ),
        ];

        for (lifecycle, model) in paths {
            let dir = TempDir::new().unwrap();
            write(&dir, "learned.txt", b"tightbeam\nonlylearned\n");
            write(&dir, "vocabulary.txt", b"First\nTightBeam\n");
            write(&dir, "segments/segment-0000.wav", &wav);
            let fakes = Fakes::default();
            let (engine, _events) = fakes.open(EngineConfig {
                model_lifecycle: lifecycle,
                model,
                vocabulary_order: VocabularyOrder::VocabularyFirst,
                ..config(&dir)
            });
            assert_eq!(
                engine.state().phase,
                Phase::Failed,
                "recovered interrupted session starts Failed"
            );
            if lifecycle == ModelLifecycle::Managed {
                engine.load_model().unwrap();
            }
            let _retrying = engine.retry().unwrap();
            let _text = engine.wait(PATIENCE).unwrap();
            let prompt = fakes
                .transcriber
                .prompts
                .lock()
                .unwrap()
                .last()
                .cloned()
                .flatten()
                .unwrap();
            assert!(
                prompt.ends_with("Glossary: First, TightBeam, onlylearned."),
                "recovered {lifecycle:?} prompt: {prompt}"
            );
            let _report = engine.shutdown();
        }
    }

    /// A shell script at `dir/afconvert` that copies `wav` to its last
    /// argument, like a decode to WAV.
    #[cfg(unix)]
    fn decoding_afconvert(dir: &TempDir, wav: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.path().join("afconvert");
        let body = format!(
            "#!/bin/sh\nfor last in \"$@\"; do :; done\ncp '{}' \"$last\"\n",
            wav.display()
        );
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn a_saved_recording_is_transcribed_again_edited_and_cleaned_up_again() {
        use scriber_core::audio::encode_wav;
        use scriber_core::model::EntryState;
        let dir = TempDir::new().unwrap();
        let tools = TempDir::new().unwrap();
        let id = "20261026-090000";
        let entry = json!({"id": id, "title": "2026-10-26 09:00:00", "summary": "the old...", "summary_source": "excerpt", "cleanup": "off", "duration_ms": 1000});
        write(
            &dir,
            &format!("library/{id}/entry.json"),
            entry.to_string().as_bytes(),
        );
        write(
            &dir,
            &format!("library/{id}/transcript.txt"),
            b"the old text",
        );
        write(&dir, &format!("library/{id}/audio.m4a"), b"aac");
        let loud: Vec<f32> = (0..16_000)
            .map(|i| if i % 2 == 0 { 0.5 } else { -0.5 })
            .collect();
        let wav = tools.path().join("decoded.wav");
        std::fs::write(&wav, encode_wav(&loud)).unwrap();
        let fakes = Fakes {
            afconvert: Some(decoding_afconvert(&tools, &wav)),
            ..Fakes::with(FakeTranscriber::answering(&[Ok("the new words")]))
        };
        *fakes.cleaner.reply.lock().unwrap() = Ok("the new words, cleaned".to_string());
        let (engine, rx) = fakes.open(library_config(&dir));
        let working = engine.act(Action::TranscribeEntry, id).unwrap();
        assert_eq!(
            working.entry_status.map(|s| s.state),
            Some(EntryState::Working),
            "working"
        );
        let done = until(&rx, |s| {
            s.entry_status
                .as_ref()
                .is_some_and(|e| e.state == EntryState::Done)
        })
        .unwrap();
        assert_eq!(
            done.entry_status.unwrap().text,
            "Transcribed again.",
            "done: {:?}",
            engine.state().entry_status
        );
        assert_eq!(
            engine.library_transcript(id).unwrap(),
            "the new words",
            "replaced"
        );
        let folder = dir.path().join("library").join(id);
        assert_eq!(
            std::fs::read_to_string(folder.join("transcript.raw.txt")).unwrap(),
            "the new words",
            "Whisper's latest text"
        );
        assert!(
            !folder.join("audio.decoded.wav").exists(),
            "the decoded audio is removed"
        );
        assert!(folder.join("audio.m4a").exists(), "the kept audio stays");
        assert!(engine.library()[0].raw, "listed with raw text");

        let edit = json!({"id": id, "text": "the new words here"}).to_string();
        let saved = engine.act(Action::EditEntry, &edit).unwrap();
        assert_eq!(saved.entry_status.unwrap().text, "Saved.", "saved");
        let shown = engine.act(Action::ShowChanges, id).unwrap();
        assert_eq!(
            shown.changes.map(|c| c.parts.len()),
            Some(2),
            "kept, then inserted"
        );

        let _cleaning = engine.act(Action::CleanEntry, id).unwrap();
        let cleaned = until(&rx, |s| {
            s.entry_status
                .as_ref()
                .is_some_and(|e| e.state != EntryState::Working && e.text != "Saved.")
        })
        .unwrap();
        assert_eq!(
            cleaned.entry_status.unwrap().text,
            "Cleaned up again.",
            "cleaned from Whisper's text"
        );
        assert_eq!(
            engine.library_transcript(id).unwrap(),
            "the new words, cleaned",
            "the cleaned text"
        );
        let _report = engine.shutdown();
    }

    #[test]
    fn the_vocabulary_editor_edits_the_files_on_disk_in_place() {
        let dir = TempDir::new().unwrap();
        write(&dir, "vocabulary.txt", b"# Mine\r\n\nTauri\n# Zed\n");
        write(&dir, "learned.txt", b"tightbeam\nScriber\n");
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(config(&dir));
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        let opened = engine.act(Action::OpenVocabulary, "").unwrap();
        let view = opened.vocabulary_view.unwrap();
        assert_eq!(view.vocabulary.len(), 1, "Tauri");
        assert_eq!(view.learned, ["tightbeam", "Scriber"], "learned");
        let add = json!({"list": "vocabulary", "term": "SQL", "spoken": "sequel"}).to_string();
        let added = engine.act(Action::AddTerm, &add).unwrap();
        assert_eq!(
            read("vocabulary.txt"),
            "# Mine\r\n\nTauri\n# Zed\nSQL (spoken: sequel)\n",
            "only the new line"
        );
        assert!(
            !dir.path().join("vocabulary.txt.partial").exists(),
            "renamed into place"
        );
        assert_eq!(
            added.vocabulary_view.unwrap().vocabulary[1]
                .spoken
                .as_deref(),
            Some("sequel"),
            "listed"
        );
        let _promoted = engine.act(Action::PromoteTerm, "Scriber").unwrap();
        let remove = json!({"list": "learned", "term": "tightbeam"}).to_string();
        let _removed = engine.act(Action::RemoveTerm, &remove).unwrap();
        assert_eq!(read("learned.txt"), "", "both left the learned list");
        assert!(
            read("vocabulary.txt").ends_with("sequel)\nScriber\n"),
            "promoted"
        );
        let taken = engine.act(Action::AddTerm, &add).unwrap_err();
        assert_eq!(
            taken.to_string(),
            "That term is already in the vocabulary.",
            "the core's sentence"
        );
        let closed = engine.act(Action::CloseVocabulary, "").unwrap();
        assert_eq!(closed.vocabulary_view, None, "closed");
        let _report = engine.shutdown();
    }

    /// Pasting into the app the user was using, over a stand-in paster.
    mod paste {
        use super::{
            Action, Arc, Clipboard, Duration, EngineConfig, EngineError, Fakes, Instant, Ordering,
            PATIENCE, Phase, PortError, Settings, TempDir, Value, config, editor, json,
            menubar_log, saved, thread, until, write,
        };
        use crate::common::{FakeCleaner, FakePaster, FakeTranscriber};
        use scriber_engine::{DictationError, NoPaster, Paster as _};

        /// The setting on in `dir`'s settings.json, with `more` keys.
        fn paste_on(dir: &TempDir, more: &str) {
            write(
                dir,
                "settings.json",
                format!(r#"{{"paste_into_app":true{more}}}"#).as_bytes(),
            );
        }

        /// No wait after the copy.
        fn quick(dir: &TempDir) -> EngineConfig {
            EngineConfig {
                paste_delay: Duration::ZERO,
                ..config(dir)
            }
        }

        /// The `paste` lines of the menu bar log.
        fn lines(dir: &TempDir) -> Vec<Value> {
            menubar_log(dir)
                .into_iter()
                .filter(|line| line["event"] == "paste")
                .collect()
        }

        /// The first `paste` line, once there is one.
        fn line(dir: &TempDir) -> Value {
            let started = Instant::now();
            while started.elapsed() < PATIENCE {
                if let Some(line) = lines(dir).into_iter().next() {
                    return line;
                }
                thread::sleep(Duration::from_millis(5));
            }
            panic!("no paste line");
        }

        /// The line a decision writes.
        fn want(from: &str, previous: &str, on: bool, reason: &str, outcome: &str) -> Value {
            json!({
                "event": "paste",
                "from": from,
                "phase": "finished",
                "previous": previous,
                "paste_into_app": on,
                "reason": reason,
                "outcome": outcome,
                "error": null,
            })
        }

        /// Records and finishes with two presses of the global shortcut.
        fn shortcut_session(
            fakes: &Fakes,
            config: EngineConfig,
        ) -> (scriber_engine::Engine, Value) {
            let (engine, rx) = fakes.open(config);
            let _recording = engine.toggle().unwrap();
            let _done = engine.toggle().unwrap();
            let finished = until(&rx, |s| s.phase == Phase::Finished).unwrap();
            assert_eq!(
                finished.notice.as_deref(),
                Some("Copied to the clipboard."),
                "copied"
            );
            (engine, json!(finished.text))
        }

        #[test]
        fn a_shortcut_done_pastes_once_and_logs_no_text() {
            let dir = TempDir::new().unwrap();
            paste_on(&dir, "");
            let fakes = Fakes {
                paster: FakePaster::allowed(),
                ..Fakes::default()
            };
            let (engine, text) = shortcut_session(&fakes, quick(&dir));
            assert_eq!(
                line(&dir),
                want("shortcut", "transcribing", true, "paste", "pasted"),
                "pasted"
            );
            assert_eq!(fakes.paster.pasted().len(), 1, "one ⌘V");
            let log = std::fs::read_to_string(dir.path().join("menubar-log.jsonl")).unwrap();
            assert!(
                !log.contains(text.as_str().unwrap()),
                "no transcript: {log}"
            );
            // A Copy in finished is no new finish: nothing more is judged.
            let _copied = engine.act(Action::Copy, "edited").unwrap();
            thread::sleep(Duration::from_millis(50));
            assert_eq!(lines(&dir).len(), 1, "one line");
            assert_eq!(fakes.paster.pasted().len(), 1, "still one ⌘V");
        }

        #[test]
        fn the_menu_bar_done_pastes_and_is_refused_like_done() {
            let dir = TempDir::new().unwrap();
            paste_on(&dir, "");
            let fakes = Fakes {
                paster: FakePaster::allowed(),
                ..Fakes::default()
            };
            let (engine, rx) = fakes.open(quick(&dir));
            assert!(
                matches!(engine.menu_done(), Err(EngineError::Refused(_))),
                "nothing to finish"
            );
            let _recording = engine.record().unwrap();
            let done = engine.menu_done().unwrap();
            assert_eq!(done.phase, Phase::Transcribing, "done");
            let _finished = until(&rx, |s| s.phase == Phase::Finished).unwrap();
            assert_eq!(
                line(&dir),
                want("menu", "transcribing", true, "paste", "pasted"),
                "pasted"
            );
            assert_eq!(fakes.paster.pasted().len(), 1, "one ⌘V");
        }

        #[test]
        fn the_window_done_and_the_setting_off_never_paste() {
            for (on, from, reason) in [(true, "window", "window"), (false, "shortcut", "off")] {
                let dir = TempDir::new().unwrap();
                if on {
                    paste_on(&dir, "");
                }
                let fakes = Fakes {
                    paster: FakePaster::allowed(),
                    ..Fakes::default()
                };
                let (engine, rx) = fakes.open(quick(&dir));
                let _recording = engine.record().unwrap();
                let _done = if on {
                    engine.act(Action::Done, "").unwrap()
                } else {
                    engine.toggle().unwrap()
                };
                let _finished = until(&rx, |s| s.phase == Phase::Finished).unwrap();
                assert_eq!(
                    line(&dir),
                    want(from, "transcribing", on, reason, "skipped"),
                    "{reason}"
                );
                thread::sleep(Duration::from_millis(50));
                assert!(fakes.paster.pasted().is_empty(), "{reason}: no ⌘V");
            }
        }

        #[test]
        fn no_permission_scriber_in_front_and_a_failed_keystroke_post_nothing() {
            for (allowed, frontmost, fail, reason, outcome) in [
                (false, false, false, "permission", "skipped"),
                (true, true, false, "frontmost", "skipped"),
                (true, false, true, "paste", "failed"),
            ] {
                let dir = TempDir::new().unwrap();
                paste_on(&dir, "");
                let paster = FakePaster::default();
                paster.allowed.store(allowed, Ordering::SeqCst);
                paster.frontmost.store(frontmost, Ordering::SeqCst);
                paster.fail.store(fail, Ordering::SeqCst);
                let fakes = Fakes {
                    paster,
                    ..Fakes::default()
                };
                let _session = shortcut_session(&fakes, quick(&dir));
                let mut expected = want("shortcut", "transcribing", true, reason, outcome);
                if fail {
                    expected["error"] = json!("the keystroke was refused");
                }
                assert_eq!(line(&dir), expected, "{reason}");
                assert!(fakes.paster.pasted().is_empty(), "{reason}: no ⌘V");
            }
        }

        #[test]
        fn the_keystroke_waits_for_the_delay_after_the_copy() {
            assert_eq!(
                EngineConfig::new("/data").paste_delay,
                Duration::from_millis(150),
                "the default"
            );
            let dir = TempDir::new().unwrap();
            paste_on(&dir, "");
            let fakes = Fakes {
                paster: FakePaster::allowed(),
                ..Fakes::default()
            };
            let delay = Duration::from_millis(300);
            let (engine, rx) = fakes.open(EngineConfig {
                paste_delay: delay,
                ..config(&dir)
            });
            let _recording = engine.toggle().unwrap();
            let asked = Instant::now();
            let _done = engine.toggle().unwrap();
            let _finished = until(&rx, |s| s.phase == Phase::Finished).unwrap();
            let _line = line(&dir);
            let pasted = fakes.paster.pasted();
            assert_eq!(pasted.len(), 1, "one ⌘V");
            assert!(
                pasted.first().unwrap().duration_since(asked) >= delay,
                "not before the delay"
            );
        }

        /// A clipboard that refuses every write.
        struct BrokenClipboard;

        impl Clipboard for BrokenClipboard {
            fn write(&self, _text: &str) -> Result<(), PortError> {
                Err(PortError("the pasteboard is locked".to_string()))
            }
        }

        #[test]
        fn nothing_heard_or_a_failed_copy_is_not_pasted() {
            for heard in [true, false] {
                let dir = TempDir::new().unwrap();
                paste_on(&dir, "");
                let fakes = Fakes {
                    paster: FakePaster::allowed(),
                    ..Fakes::with(FakeTranscriber::answering(&[Ok(if heard {
                        "Hello there."
                    } else {
                        ""
                    })]))
                };
                let (engine, rx) = fakes.open(EngineConfig {
                    clipboard: Some(Arc::new(BrokenClipboard)),
                    ..quick(&dir)
                });
                let _recording = engine.toggle().unwrap();
                let _done = engine.toggle().unwrap();
                let finished = until(&rx, |s| s.phase == Phase::Finished).unwrap();
                assert_ne!(
                    finished.notice.as_deref(),
                    Some("Copied to the clipboard."),
                    "not copied"
                );
                assert_eq!(
                    line(&dir),
                    want("shortcut", "transcribing", true, "notice", "skipped"),
                    "heard {heard}"
                );
                assert!(fakes.paster.pasted().is_empty(), "no ⌘V");
            }
        }

        #[test]
        fn a_cleanup_that_fails_or_is_refused_is_not_pasted_and_an_accepted_one_is() {
            for (reply, reason, outcome) in [
                (Err("down".to_string()), "cleanup", "skipped"),
                (Ok(String::new()), "cleanup", "skipped"),
                (Ok("hello world".to_string()), "paste", "pasted"),
            ] {
                let dir = TempDir::new().unwrap();
                paste_on(&dir, r#","cleanup":true"#);
                let cleaner = FakeCleaner::default();
                *cleaner.reply.lock().unwrap() = reply.clone();
                let fakes = Fakes {
                    paster: FakePaster::allowed(),
                    cleaner,
                    ..Fakes::default()
                };
                let _session = shortcut_session(&fakes, quick(&dir));
                assert_eq!(
                    line(&dir),
                    want("shortcut", "transcribing", true, reason, outcome),
                    "{reply:?}"
                );
                assert_eq!(fakes.cleaner.calls.load(Ordering::SeqCst), 1, "cleaned");
            }
        }

        #[test]
        fn a_window_retry_after_a_shortcut_done_does_not_paste() {
            let dir = TempDir::new().unwrap();
            paste_on(&dir, "");
            let fakes = Fakes {
                paster: FakePaster::allowed(),
                ..Fakes::with(FakeTranscriber::answering(&[
                    Err("boom"),
                    Ok("Hello again."),
                ]))
            };
            let (engine, rx) = fakes.open(quick(&dir));
            let _recording = engine.toggle().unwrap();
            let _done = engine.toggle().unwrap();
            let _failed = until(&rx, |s| s.phase == Phase::Failed).unwrap();
            assert!(lines(&dir).is_empty(), "a failure is no finish");
            let _retried = engine.act(Action::Retry, "").unwrap();
            let _finished = until(&rx, |s| s.phase == Phase::Finished).unwrap();
            assert_eq!(
                line(&dir),
                want("window", "transcribing", true, "window", "skipped"),
                "the window's Retry"
            );
            assert!(fakes.paster.pasted().is_empty(), "no ⌘V");
        }

        #[test]
        fn another_window_action_keeps_the_shortcut_finish() {
            let dir = TempDir::new().unwrap();
            paste_on(&dir, "");
            let (transcriber, gate) = FakeTranscriber::default().gated();
            let fakes = Fakes {
                paster: FakePaster::allowed(),
                ..Fakes::with(transcriber)
            };
            let (engine, rx) = fakes.open(quick(&dir));
            let _recording = engine.toggle().unwrap();
            let done = engine.toggle().unwrap();
            assert_eq!(done.phase, Phase::Transcribing, "waiting");
            let _shown = engine.act(Action::ShowEntry, "").unwrap();
            gate.send(()).unwrap();
            let _finished = until(&rx, |s| s.phase == Phase::Finished).unwrap();
            assert_eq!(
                line(&dir),
                want("shortcut", "transcribing", true, "paste", "pasted"),
                "still the shortcut's"
            );
        }

        #[test]
        fn the_settings_answer_the_permission_and_turning_on_asks_once() {
            let dir = TempDir::new().unwrap();
            let fakes = Fakes::default();
            let (engine, _rx) = fakes.open(quick(&dir));
            let paster = &fakes.paster;
            let off = engine.settings();
            assert!(
                !off.paste_into_app && !off.paste_permission,
                "off, not allowed"
            );
            let on = engine
                .set_settings(Settings {
                    paste_into_app: true,
                    paste_permission: true,
                    cleanup_backend: scriber_engine::CleanupBackend::Ollama,
                    meeting_consent: false,
                    ..off.clone()
                })
                .unwrap();
            assert_eq!(paster.requests.load(Ordering::SeqCst), 1, "asked");
            assert!(
                on.paste_into_app && !on.paste_permission,
                "on, still not allowed"
            );
            assert!(
                saved(&dir).ends_with(r#""paste_into_app":true}"#),
                "{}",
                saved(&dir)
            );
            assert!(!saved(&dir).contains("paste_permission"), "never saved");
            let _again = engine.set_settings(on.clone()).unwrap();
            let _off = engine.set_settings(off.clone()).unwrap();
            assert_eq!(paster.requests.load(Ordering::SeqCst), 1, "only off -> on");
            paster.grant.store(true, Ordering::SeqCst);
            let granted = engine.set_settings(on.clone()).unwrap();
            assert_eq!(paster.requests.load(Ordering::SeqCst), 2, "asked again");
            assert!(granted.paste_permission, "allowed now");
            assert!(engine.settings().paste_permission, "and read so");
            let _off_again = engine.set_settings(off).unwrap();
            let _on = engine.set_settings(on).unwrap();
            assert_eq!(
                paster.requests.load(Ordering::SeqCst),
                2,
                "allowed: not asked"
            );
        }

        #[test]
        fn open_accessibility_runs_the_opener_with_the_pane() {
            let dir = TempDir::new().unwrap();
            let bin = TempDir::new().unwrap();
            let (stub, log) = editor(&bin, 0);
            let (engine, _rx) = Fakes::default().open(EngineConfig {
                editor: stub,
                ..quick(&dir)
            });
            let _opened = engine.act(Action::OpenAccessibility, "").unwrap();
            assert_eq!(
                std::fs::read_to_string(&log).unwrap(),
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility\n",
                "open <pane>"
            );
            let (bad, _log) = editor(&bin, 1);
            let (failing, _events) = Fakes::default().open(EngineConfig {
                editor: bad,
                ..quick(&TempDir::new().unwrap())
            });
            let err = failing.act(Action::OpenAccessibility, "").unwrap_err();
            assert!(
                matches!(err, EngineError::Refused(DictationError::OpenSettings(_))),
                "{err:?}"
            );
            assert!(
                err.to_string()
                    .starts_with("Could not open System Settings: open failed"),
                "{err}"
            );
        }

        #[test]
        fn no_paster_never_pastes() {
            assert!(!NoPaster.allowed(), "never allowed");
            assert!(!NoPaster.request(), "never granted");
            assert!(!NoPaster.scriber_frontmost(), "never in front");
            assert_eq!(
                NoPaster.paste(),
                Err(PortError("this app does not paste".to_string())),
                "refused"
            );
        }
    }

    /// The Claude cleanup backend over the stand-in CLI.
    mod claude {
        use std::path::PathBuf;
        use std::sync::atomic::Ordering;
        use std::thread;
        use std::time::{Duration, Instant};

        use scriber_engine::{
            CLAUDE_MISSING, ClaudeSource, CleanupBackend, EngineConfig, Settings, claude_args,
        };
        use serde_json::{Value, json};
        use tempfile::TempDir;

        use super::{entry_json, library_config, write};
        use crate::common::{FakeClaude, Fakes, PATIENCE};

        /// A file standing in for the `claude` CLI.
        fn installed(dir: &TempDir) -> PathBuf {
            let program = dir.path().join("bin/claude");
            write(dir, "bin/claude", b"#!/bin/sh\n");
            program
        }

        /// Polls until `want` holds of the stand-in, within [`PATIENCE`].
        fn eventually(claude: &FakeClaude, want: impl Fn(&FakeClaude) -> bool) {
            let started = Instant::now();
            while !want(claude) {
                assert!(started.elapsed() < PATIENCE, "never happened");
                thread::sleep(Duration::from_millis(5));
            }
        }

        #[test]
        fn a_claude_cleanup_is_the_transcript_and_ollama_is_never_asked() {
            let dir = TempDir::new().unwrap();
            write(
                &dir,
                "settings.json",
                br#"{"cleanup":true,"cleanup_backend":"claude"}"#,
            );
            write(&dir, "vocabulary.txt", b"Zed\n");
            let fakes = Fakes::default();
            let program = installed(&dir);
            let (engine, _rx) = fakes.open(EngineConfig {
                claude: ClaudeSource::Path(program.clone()),
                ..library_config(&dir)
            });
            let _recording = engine.record().unwrap();
            assert_eq!(
                engine.stop_and_wait(PATIENCE).unwrap(),
                "Zed world",
                "cleaned by Claude"
            );
            assert_eq!(fakes.cleaner.calls.load(Ordering::SeqCst), 0, "not Ollama");
            assert!(fakes.warmer.seen().is_empty(), "Ollama is not warmed");
            assert_eq!(entry_json(&dir).get("cleanup"), Some(&json!("cleaned")));
            let spawns = fakes.claude.spawns();
            let last = spawns.last().unwrap();
            assert_eq!(last.program, program, "the configured CLI");
            assert_eq!(
                last.args,
                claude_args(&format!(
                    "{}\n\n{}\n\nGlossary:\nZed",
                    scriber_core::cleanup::PROMPT,
                    scriber_engine::CLAUDE_REPLY_FORMAT
                )),
                "the glossary is in the system prompt"
            );
            let turns = fakes.claude.turns.lock().unwrap().clone();
            let sent: Value = serde_json::from_str(turns.last().unwrap()).unwrap();
            assert_eq!(
                sent.pointer("/message/content"),
                Some(&json!("Transcript:\nhello world")),
                "only the transcript is sent"
            );
            let kills = fakes.claude.kills();
            let _report = engine.shutdown();
            assert_eq!(
                fakes.claude.kills(),
                kills + 1,
                "shutdown kills the session"
            );
        }

        #[test]
        fn a_missing_claude_cli_keeps_the_raw_transcript_and_says_why() {
            let dir = TempDir::new().unwrap();
            write(
                &dir,
                "settings.json",
                br#"{"cleanup":true,"cleanup_backend":"claude"}"#,
            );
            let fakes = Fakes::default();
            let (engine, _rx) = fakes.open(EngineConfig {
                claude: ClaudeSource::Path(dir.path().join("nowhere/claude")),
                ..library_config(&dir)
            });
            let _recording = engine.record().unwrap();
            assert_eq!(
                engine.stop_and_wait(PATIENCE).unwrap(),
                "hello world",
                "raw"
            );
            let entry = entry_json(&dir);
            assert_eq!(entry.get("cleanup"), Some(&json!("failed")));
            assert_eq!(entry.get("cleanup_error"), Some(&json!(CLAUDE_MISSING)));
            assert!(fakes.claude.spawns().is_empty(), "nothing started");
            let _report = engine.shutdown();
        }

        #[test]
        fn the_session_is_warmed_and_switching_back_to_ollama_kills_it() {
            let dir = TempDir::new().unwrap();
            write(
                &dir,
                "settings.json",
                br#"{"cleanup":true,"cleanup_backend":"claude"}"#,
            );
            let fakes = Fakes::default();
            let (engine, _rx) = fakes.open(EngineConfig {
                claude: ClaudeSource::Path(installed(&dir)),
                ..library_config(&dir)
            });
            eventually(&fakes.claude, |c| c.spawns().len() == 1);
            assert_eq!(fakes.claude.kills(), 0, "kept running");
            assert!(fakes.warmer.seen().is_empty(), "Ollama is not warmed");
            let local = Settings {
                cleanup_backend: CleanupBackend::Ollama,
                meeting_consent: false,
                ..engine.settings()
            };
            let answered = engine.set_settings(local).unwrap();
            assert_eq!(answered.cleanup_backend, CleanupBackend::Ollama, "saved");
            assert_eq!(fakes.claude.kills(), 1, "killed at once");
            let _report = engine.shutdown();
            assert_eq!(fakes.claude.spawns().len(), 1, "never started again");
        }

        #[test]
        fn turning_cleanup_off_releases_the_session_and_on_again_starts_one() {
            let dir = TempDir::new().unwrap();
            write(
                &dir,
                "settings.json",
                br#"{"cleanup":true,"cleanup_backend":"claude"}"#,
            );
            let fakes = Fakes::default();
            let (engine, _rx) = fakes.open(EngineConfig {
                claude: ClaudeSource::Path(installed(&dir)),
                ..library_config(&dir)
            });
            eventually(&fakes.claude, |c| c.spawns().len() == 1);
            let off = Settings {
                cleanup: false,
                ..engine.settings()
            };
            let _off = engine.set_settings(off).unwrap();
            eventually(&fakes.claude, |c| c.kills() == 1);
            let on = Settings {
                cleanup: true,
                ..engine.settings()
            };
            let _on = engine.set_settings(on).unwrap();
            eventually(&fakes.claude, |c| c.spawns().len() == 2);
            let _report = engine.shutdown();
            assert_eq!(fakes.claude.kills(), 2, "killed at shutdown");
        }

        #[test]
        fn with_the_local_backend_claude_is_never_started() {
            let dir = TempDir::new().unwrap();
            write(
                &dir,
                "settings.json",
                br#"{"cleanup":true,"cleanup_model":"a:1"}"#,
            );
            let fakes = Fakes::default();
            let (engine, _rx) = fakes.open(EngineConfig {
                claude: ClaudeSource::Path(installed(&dir)),
                ..library_config(&dir)
            });
            let _recording = engine.record().unwrap();
            let _text = engine.stop_and_wait(PATIENCE).unwrap();
            assert_eq!(
                fakes.cleaner.calls.load(Ordering::SeqCst),
                1,
                "Ollama asked"
            );
            let _report = engine.shutdown();
            assert!(fakes.claude.spawns().is_empty(), "never started");
            assert_eq!(engine.settings().cleanup_backend, CleanupBackend::Ollama);
        }
    }

    /// Meetings: the system audio as a second track, and the notes from
    /// whichever cleanup backend the settings choose.
    mod meeting {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;

        use scriber_core::meeting::{NOTES_FILE, NOTES_WRITTEN, PROMPT};
        use scriber_core::model::EntryState;
        use scriber_engine::{
            Action, ClaudeSource, DictationError, Engine, EngineConfig, EngineError, EntryKind,
            Event, OTHERS_LEVEL_EVENT, OllamaCloudConfig, Snapshot, others_level_sink,
        };
        use serde_json::{Value, json};
        use tempfile::TempDir;

        use super::{CloudStub, chat_reply, library_config, write};
        use crate::common::{FakeCleaner, FakeRecorder, Fakes, until};

        fn fakes(reply: Result<&str, &str>) -> Fakes {
            let cleaner = FakeCleaner::default();
            *cleaner.reply.lock().unwrap() = reply.map(str::to_string).map_err(str::to_string);
            Fakes {
                cleaner,
                system: Some(FakeRecorder::default()),
                ..Fakes::default()
            }
        }

        /// Records a meeting through to its notes' outcome.
        fn meet(engine: &Engine, rx: &std::sync::mpsc::Receiver<Event>) -> Snapshot {
            let _ready = engine.act(Action::New, "").unwrap();
            let started = engine.act(Action::RecordMeeting, "").unwrap();
            assert!(started.meeting, "a meeting");
            let _done = engine.act(Action::Done, "").unwrap();
            until(rx, |s| {
                s.entry_status
                    .as_ref()
                    .is_some_and(|e| e.state != EntryState::Working)
            })
            .unwrap()
        }

        fn notes(dir: &TempDir, id: &str) -> String {
            std::fs::read_to_string(dir.path().join("library").join(id).join(NOTES_FILE)).unwrap()
        }

        #[test]
        fn a_meeting_hears_both_tracks_and_writes_notes_with_ollama() {
            let dir = TempDir::new().unwrap();
            let fakes = fakes(Ok("## Summary\nWe met."));
            let system = fakes.system.clone().unwrap();
            let (engine, rx) = fakes.open(library_config(&dir));
            let _ready = engine.act(Action::New, "").unwrap();
            let _started = engine.act(Action::RecordMeeting, "").unwrap();
            assert_eq!(system.starts.load(Ordering::SeqCst), 1, "system audio on");
            system.close_at_silence(scriber_engine::Captured {
                samples: vec![0.5; 16_000],
                channels: 1,
                sample_rate: 16_000,
            });
            let _split = until(&rx, |s| s.segments == 1).unwrap();
            let _done = engine.act(Action::Done, "").unwrap();
            let s = until(&rx, |s| {
                s.entry_status
                    .as_ref()
                    .is_some_and(|e| e.state != EntryState::Working)
            })
            .unwrap();
            assert_eq!(system.stops.load(Ordering::SeqCst), 1, "system audio off");
            let entry = s.entry_status.unwrap();
            assert_eq!(
                (entry.state, entry.text.as_str()),
                (EntryState::Done, NOTES_WRITTEN),
                "written"
            );
            let id = s.archived.unwrap();
            assert_eq!(notes(&dir, &id), "## Summary\nWe met.\n", "notes.md");
            assert_eq!(
                s.text, "You: hello world\n\nOthers: hello world hello world",
                "labelled turns"
            );
            let listed = engine.library();
            assert_eq!(listed[0].kind, EntryKind::Meeting, "a meeting");
            let requests = fakes.cleaner.requests.lock().unwrap().clone();
            assert_eq!(
                requests,
                std::slice::from_ref(&s.text),
                "the transcript asked about"
            );
            let _report = engine.shutdown();
        }

        #[test]
        fn notes_from_claude() {
            let dir = TempDir::new().unwrap();
            write(&dir, "settings.json", br#"{"cleanup_backend":"claude"}"#);
            write(&dir, "bin/claude", b"#!/bin/sh\n");
            let fakes = fakes(Ok("not used"));
            *fakes.claude.reply.lock().unwrap() = "## Summary\nFrom Claude.".to_string();
            let (engine, rx) = fakes.open(EngineConfig {
                claude: ClaudeSource::Path(dir.path().join("bin/claude")),
                ..library_config(&dir)
            });
            let s = meet(&engine, &rx);
            assert_eq!(
                notes(&dir, &s.archived.unwrap()),
                "## Summary\nFrom Claude.\n",
                "Claude's"
            );
            assert_eq!(fakes.cleaner.calls.load(Ordering::SeqCst), 0, "not Ollama");
            let spawns = fakes.claude.spawns();
            assert_eq!(
                spawns.last().unwrap().args.last().map(String::as_str),
                Some(PROMPT),
                "the notes prompt"
            );
            let _report = engine.shutdown();
        }

        #[test]
        fn notes_from_ollama_cloud() {
            let dir = TempDir::new().unwrap();
            write(
                &dir,
                "settings.json",
                br#"{"cleanup_model":"ollama-cloud:gemma4:31b"}"#,
            );
            let stub = CloudStub::start(vec![chat_reply("## Summary\nFrom the cloud.")], None);
            let fakes = fakes(Ok("not used"));
            let (engine, rx) = fakes.open(EngineConfig {
                ollama_cloud: Some(OllamaCloudConfig {
                    url: stub.url.clone(),
                    api_key: Some("synthetic-notes-key".to_string()),
                }),
                ..library_config(&dir)
            });
            let s = meet(&engine, &rx);
            assert_eq!(
                notes(&dir, &s.archived.unwrap()),
                "## Summary\nFrom the cloud.\n",
                "the cloud's"
            );
            assert_eq!(fakes.cleaner.calls.load(Ordering::SeqCst), 0, "not local");
            let body: &Value = &stub.captured.lock().unwrap()[0].body;
            assert_eq!(
                body.get("model"),
                Some(&json!("gemma4:31b")),
                "the bare tag"
            );
            assert_eq!(
                body.pointer("/options/num_ctx"),
                Some(&json!(32_768)),
                "a long context"
            );
            let _report = engine.shutdown();
        }

        #[test]
        fn an_engine_without_system_audio_refuses_meetings() {
            let dir = TempDir::new().unwrap();
            let (engine, _rx) = Fakes::default().open(library_config(&dir));
            let _ready = engine.act(Action::New, "").unwrap();
            assert_eq!(
                engine.act(Action::RecordMeeting, ""),
                Err(EngineError::Refused(DictationError::NoMeetings)),
                "refused"
            );
            let _report = engine.shutdown();
        }

        #[test]
        fn the_others_level_has_its_own_event() {
            assert_eq!(OTHERS_LEVEL_EVENT, "dictation-others-level", "pinned");
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            let into = Arc::clone(&seen);
            let sink = others_level_sink(Arc::new(move |e| into.lock().unwrap().push(e)));
            sink(0.5);
            assert_eq!(*seen.lock().unwrap(), [Event::OthersLevel(0.5)], "reported");
        }
    }

    #[test]
    fn a_panicking_cleaner_falls_back_to_raw_transcript_and_allows_another_recording() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"cleanup":true}"#);
        write(&dir, "vocabulary.txt", b"Zed\n");
        let fakes = cleaning(Ok("Zed world"));
        fakes.cleaner.panic_on_clean.store(true, Ordering::SeqCst);
        let (engine, _rx) = fakes.open(library_config(&dir));

        let _rec1 = engine.record().unwrap();
        let first = engine.stop_and_wait(PATIENCE).unwrap();
        assert_eq!(first, "hello world", "panicking cleaner falls back to raw");
        assert_eq!(
            engine.state().phase,
            Phase::Finished,
            "session finishes instead of wedging in Transcribing"
        );
        assert!(
            !engine.state().post_processing,
            "post_processing cleared after cleaner panic"
        );
        let entry_text =
            std::fs::read_to_string(dir.path().join("library/20261026-140309/entry.json")).unwrap();
        let entry: serde_json::Value = serde_json::from_str(&entry_text).unwrap();
        assert_eq!(entry["cleanup"], "failed", "library records cleanup failed");
        assert_eq!(
            entry["cleanup_error"], "the worker panicked",
            "fixed panic reason without leaking panic payload"
        );

        // Same engine finishes another recording normally after fallback.
        let _rec2 = engine.record().unwrap();
        let second = engine.stop_and_wait(PATIENCE).unwrap();
        assert_eq!(
            second, "Zed world",
            "second recording completes normally on the same engine"
        );
        assert_eq!(
            fakes.cleaner.calls.load(Ordering::SeqCst),
            2,
            "cleaner invoked for both recordings"
        );
        let _report = engine.shutdown();
    }

    #[test]
    fn a_panicking_segment_transcriber_fails_wait_and_allows_unload_model() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(managed_config(&dir));
        engine.load_model().unwrap();
        assert!(engine.model_status().loaded, "model loaded before decode");

        fakes
            .transcriber
            .panic_on_decode
            .store(true, Ordering::SeqCst);
        let _rec = engine.record().unwrap();
        let _stopped = engine.stop().unwrap();
        let err = engine.wait(PATIENCE).unwrap_err();
        assert_eq!(
            err,
            EngineError::Failed(
                "Part 1 of 1 could not be transcribed: the worker panicked. Retry to try again."
                    .to_string()
            ),
            "wait returns EngineError::Failed with fixed panic reason"
        );
        assert_eq!(
            engine.state().phase,
            Phase::Failed,
            "session transitions to Phase::Failed"
        );
        assert_eq!(
            engine.unload_model(),
            Ok(true),
            "unload_model succeeds once panicking segment fails the session"
        );
        assert!(
            !engine.model_status().loaded,
            "model unloaded after segment panic"
        );
        let _report = engine.shutdown();
    }

    #[test]
    fn a_panicking_model_downloader_clears_download_and_reports_fixed_model_error() {
        let dir = TempDir::new().unwrap();
        let (fakes, c) = downloading(&dir);
        fakes.downloader.panic_on_open.store(true, Ordering::SeqCst);
        let (engine, rx) = fakes.open(c);

        let failed = until(&rx, |s| s.download.is_none() && s.model_error.is_some()).unwrap();
        assert_eq!(failed.download, None, "download cleared on panic");
        assert_eq!(
            failed.model_error.as_deref(),
            Some("Could not download the speech model: the worker panicked."),
            "model_error carries fixed panic reason without leaking panic payload"
        );
        let state = engine.state();
        assert_eq!(state.download, None, "state download cleared");
        assert_eq!(
            state.model_error, failed.model_error,
            "state matches emitted failure event"
        );
        let _report = engine.shutdown();
    }
}
