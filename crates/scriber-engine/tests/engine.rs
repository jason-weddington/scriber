//! The engine over fake adapters: sessions, waiting, the model's download,
//! recovery and the threading around them. No microphone, model or network.

mod common;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    use scriber_core::dictation::{DOWNLOADING, download_failed, model_missing};
    use scriber_core::ports::Lexicon as _;
    use scriber_engine::menubar;
    use scriber_engine::{
        Action, Catalog, CatalogTestEnv, Clipboard, ComputeDevice, ComputeDeviceType,
        DEFAULT_OLLAMA_URL, DeviceSelection, DictationError, Download, Engine, EngineConfig,
        EngineError, Event, InputDevices, LexiconSource, LibraryEntry, ModelInstallState,
        ModelLifecycle, ModelSource, ModelStatus, OLLAMA_CLOUD_PREFIX, OLLAMA_CLOUD_URL,
        OllamaCloudConfig, Phase, PortError, Recorder, Settings, ShutdownReport, Source,
        SpeechModel, SpeechModelsInfo, StreamRecorder, UpdateBlocker, UpdateInstallError,
        VocabularyOrder, WordList, catalog_install_state, download_catalog_model,
        download_catalog_model_with, level_sink,
    };
    use sha2::{Digest as _, Sha256};
    use tempfile::TempDir;

    use serde_json::{Value, json};

    use crate::common::{
        FakeCleaner, FakeDownloader, FakeEncoder, FakeSummarizer, FakeTranscriber, FakeWarmer,
        Fakes, PATIENCE, RecordingClipboard, closed_url, events, serve_once, until,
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

    fn unchecked_install_map() -> BTreeMap<SpeechModel, ModelInstallState> {
        SpeechModel::ALL
            .into_iter()
            .map(|m| (m, ModelInstallState::Unchecked))
            .collect()
    }

    #[test]
    fn the_default_model_is_the_pinned_catalog() {
        assert_eq!(
            ModelSource::default(),
            ModelSource::Catalog,
            "default model source is Catalog"
        );
        let c = EngineConfig::new("/data");
        assert_eq!(
            (
                c.data_dir,
                c.model,
                c.catalog_mirrors.is_empty(),
                c.device_selection,
                c.clipboard.is_none(),
            ),
            (
                Path::new("/data").to_path_buf(),
                ModelSource::Catalog,
                true,
                None,
                true,
            ),
            "default config uses Catalog, empty mirrors, default device and no clipboard"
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
                EngineError::UpdateInstallReserved.to_string(),
                EngineError::ModelBusy.to_string(),
                UpdateInstallError::Busy(vec![UpdateBlocker::ActiveRecording]).to_string(),
                UpdateInstallError::FlushFailed.to_string(),
                UpdateInstallError::AlreadyReserved.to_string(),
                UpdateInstallError::ShutDown.to_string(),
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
                "An update install is reserved.",
                "The speech model is busy.",
                "Cannot install an update while work is active.",
                "Could not flush pending saves before installing an update.",
                "An update install is already reserved.",
                "The engine has shut down.",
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
        let (engine, rx) = fakes.open(config(&dir));
        assert_eq!(engine.record().unwrap().phase, Phase::Recording, "record");
        assert_eq!(engine.pause().unwrap().phase, Phase::Paused, "pause");
        // The fake answers in call order, so the first part must be heard
        // before the second can ask.
        let _heard = until(&rx, |s| s.segments == 1 && s.pending == 0).unwrap();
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
                model: Some(dir.path().join("models/whisper-large-v3-turbo-Q8_0.gguf")),
                ..FakeTranscriber::default()
            },
            downloader: FakeDownloader {
                body: b"abcd".to_vec(),
                ..FakeDownloader::default()
            },
            source: Some(Source {
                url: "fake://model".into(),
                bytes: 4,
                sha256: ABCD.into(),
            }),
            ..Fakes::default()
        };
        let c = config(dir);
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
                requested_model: None,
                effective_model: SpeechModel::WhisperLargeV3Turbo,
                catalog_install_state: unchecked_install_map(),
                missing_path: None,
                loaded: true,
                can_download: true,
            },
            "eager download leaves model installed, resident and download-capable"
        );
        assert!(status.is_installed(), "installed helper matches");
        assert_eq!(
            std::fs::read(dir.path().join("models/whisper-large-v3-turbo-Q8_0.gguf")).unwrap(),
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
        c.model = ModelSource::Local {
            model: SpeechModel::WhisperLargeV3Turbo,
            path: absent.clone(),
        };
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
        c.model = ModelSource::Local {
            model: SpeechModel::WhisperLargeV3Turbo,
            path: absent.clone(),
        };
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
        c.model = ModelSource::Catalog;
        for model in SpeechModel::ALL {
            let _prev = c
                .catalog_mirrors
                .insert(model, format!("http://127.0.0.1:{port}/m"));
        }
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
        assert_eq!(c.summary_model, "", "no built-in summary model default");
        assert_eq!(c.keep_warm_every, Duration::from_secs(240), "keep warm");
        assert_eq!(c.lexicon, LexiconSource::Bundled, "lexicon");
        assert_eq!(
            LexiconSource::default(),
            LexiconSource::Bundled,
            "default lexicon source"
        );
        assert_eq!(DEFAULT_OLLAMA_URL, "http://127.0.0.1:11434", "the constant");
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
        write(&dir, "settings.json", br#"{"summary_model":"gemma3:4b"}"#);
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
        let _summarized = until(&rx, |s| s.library_revision == 2).unwrap();
        assert_eq!(
            engine.library(),
            [LibraryEntry {
                id: "20261026-140309".to_string(),
                title: "2026-10-26 14:03:09".to_string(),
                summary: "A dictated note.".to_string(),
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
        let settings_bytes = br#"{"summaries":true,"summary_model":"gemma3:4b"}"#;
        write(&dir, "settings.json", settings_bytes);
        let fakes = Fakes::default();
        let (engine, _rx) = fakes.open(EngineConfig {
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
        assert_eq!(
            engine.library(),
            [LibraryEntry {
                id: id.to_string(),
                title: "2026-10-26 14:03:09".to_string(),
                summary: "hello world".to_string(),
            }],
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
        assert_eq!(
            engine.state().library_revision,
            1,
            "only the archive bumped the library revision"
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
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"gemma3:4b"}"#,
        );
        write(&dir, "vocabulary.txt", b"Hello\n");
        let fakes = cleaning(Ok("Hello world"));
        let clipboard = RecordingClipboard::default();
        let (engine, _rx) = fakes.open(EngineConfig {
            clipboard: Some(Arc::new(clipboard.clone())),
            ..library_config(&dir)
        });
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "Hello world",
            "cleaned"
        );
        assert_eq!(*clipboard.writes.lock().unwrap(), ["Hello world"], "copied");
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
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"gemma3:4b"}"#,
        );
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
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"gemma3:4b"}"#,
        );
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
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"gemma3:4b"}"#,
        );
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
            write(&dir, "vocabulary.txt", b"Hello\n");
            let fakes = cleaning(Ok("Hello world"));
            let (engine, _rx) = fakes.open(EngineConfig {
                summary_model: "local-fallback:1".to_string(),
                ollama_cloud: Some(OllamaCloudConfig {
                    url: stub.url.clone(),
                    api_key: Some("synthetic-unused-key".to_string()),
                }),
                ..library_config(&dir)
            });
            let _recording = engine.record().unwrap();
            assert_eq!(
                engine.stop_and_wait(PATIENCE).unwrap(),
                "Hello world",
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
            let stub = CloudStub::start(vec![chat_reply(r#"{"transcript":"Hello world"}"#)], None);
            let dir = TempDir::new().unwrap();
            write(&dir, "settings.json", br#"{"cleanup":true}"#);
            write(&dir, "vocabulary.txt", b"Hello\n");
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
                "Hello world",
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
        let stub = CloudStub::start(vec![chat_reply(r#"{"transcript":"Hello world"}"#)], None);
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"local:1"}"#,
        );
        write(&dir, "vocabulary.txt", b"Hello\n");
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
            "Hello world",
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
                chat_reply(r#"{"transcript":"Hello first"}"#),
                chat_reply(r#"{"transcript":"Hello second"}"#),
            ],
            Some((entered_tx, release_rx)),
        );
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"ollama-cloud:gemma4:31b"}"#,
        );
        write(&dir, "vocabulary.txt", b"Hello\n");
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
            "Hello first",
            "first request finishes"
        );

        let _rec2 = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "Hello second",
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
        let stub = CloudStub::start(vec![chat_reply(r#"{"transcript":"Hello callback"}"#)], None);
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"ollama-cloud:gemma4:31b"}"#,
        );
        write(&dir, "vocabulary.txt", b"Hello\n");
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
            "Hello callback",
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
        write(&dir, "settings.json", br#"{"summary_model":"gemma3:4b"}"#);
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
    fn with_the_library_off_existing_recordings_are_inaccessible() {
        let dir = TempDir::new().unwrap();
        let id = "20261026-090000";
        let transcript = "kept words";
        write(
            &dir,
            &format!("library/{id}/entry.json"),
            br#"{"title":"A recording","summary":"kept words"}"#,
        );
        write(
            &dir,
            &format!("library/{id}/transcript.txt"),
            transcript.as_bytes(),
        );
        let fakes = Fakes::default();
        {
            let (engine, _rx) = fakes.open(library_config(&dir));
            let listed = engine.library();
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].id, id);
            assert_eq!(engine.library_transcript(id).unwrap(), transcript);
        }
        {
            let (engine, _rx) = fakes.open(config(&dir));
            assert_eq!(engine.library(), [], "existing recordings are hidden");
            assert_eq!(
                engine.library_transcript(id),
                Err(EngineError::NotInLibrary)
            );
            assert_eq!(engine.library_copy(id), Err(EngineError::NotInLibrary));
        }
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
    fn toggle_hook_runs_once_before_the_accepted_done_state() {
        const UNEXPECTED_HOOK: fn() = || panic!("shortcut did not accept Done");
        let dir = TempDir::new().unwrap();
        let (transcriber, gate) = FakeTranscriber::default().gated();
        let (engine, rx) = Fakes::with(transcriber).open(config(&dir));

        let mut settings = engine.settings();
        assert!(!settings.auto_paste);
        settings.auto_paste = true;
        assert!(engine.set_settings(settings).unwrap().auto_paste);
        assert!(engine.settings().auto_paste);

        assert_eq!(
            engine.toggle_with_done(UNEXPECTED_HOOK).unwrap().phase,
            Phase::Recording
        );
        assert_eq!(engine.act(Action::Pause, "").unwrap().phase, Phase::Paused);
        assert_eq!(
            engine.toggle_with_done(UNEXPECTED_HOOK).unwrap().phase,
            Phase::Recording
        );
        let _prior = rx.try_iter().count();
        let mut calls = 0;
        let done = engine
            .toggle_with_done(|| {
                assert!(
                    rx.try_iter().all(|event| !matches!(
                        event,
                        Event::State(s) if s.phase == Phase::Transcribing
                    )),
                    "Done state must follow its attribution"
                );
                calls += 1;
            })
            .unwrap();
        assert_eq!(done.phase, Phase::Transcribing);
        assert_eq!(calls, 1);
        assert_eq!(
            until(&rx, |s| s.phase == Phase::Transcribing).unwrap(),
            done
        );
        assert_eq!(engine.toggle_with_done(UNEXPECTED_HOOK).unwrap(), done);
        drop(gate);
        let _finished = until(&rx, |s| s.phase == Phase::Finished).unwrap();

        assert_eq!(engine.record().unwrap().phase, Phase::Recording);
        let _shutdown = engine.shutdown();
        assert!(matches!(
            engine.toggle_with_done(UNEXPECTED_HOOK),
            Err(EngineError::ShutDown)
        ));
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
            summary_model: String::new(),
            cleanup_model: String::new(),
            library_width: 220,
            input_device: String::new(),
            silence_split_ms: 0,
            keep_segments: false,
            learned_vocabulary: default_learned(&dir),
            model_folder: default_model(&dir),
            toggle_shortcut: "Opt+Cmd+D".to_string(),
            pause_shortcut: "Opt+Cmd+P".to_string(),
            copy_sound: true,
            copy_notification: true,
            speech_model: String::new(),
            auto_check_updates: false,
            auto_paste: false,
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
            r#"{"summaries":false,"library_open":true,"vocabulary":"","cleanup":false,"summary_model":"","cleanup_model":"","library_width":220,"input_device":"","silence_split_ms":0,"keep_segments":false,"learned_vocabulary":"","model_folder":"","toggle_shortcut":"Opt+Cmd+D","pause_shortcut":"Opt+Cmd+P","copy_sound":true,"copy_notification":true,"speech_model":"","auto_check_updates":false,"auto_paste":false}"#,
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
                .ends_with(r#""keep_segments":true,"learned_vocabulary":"","model_folder":"","toggle_shortcut":"Opt+Cmd+D","pause_shortcut":"Opt+Cmd+P","copy_sound":true,"copy_notification":true,"speech_model":"","auto_check_updates":false,"auto_paste":false}"#),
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
                .ends_with(r#""keep_segments":false,"learned_vocabulary":"","model_folder":"","toggle_shortcut":"Opt+Cmd+D","pause_shortcut":"Opt+Cmd+P","copy_sound":true,"copy_notification":true,"speech_model":"","auto_check_updates":false,"auto_paste":false}"#),
            "on disk, before the learned list's default"
        );
    }

    #[test]
    fn copy_sound_is_replaced_like_summaries() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let off = Settings {
            copy_sound: false,
            copy_notification: true,
            ..engine.settings()
        };
        let _saved = engine.set_settings(off).unwrap();
        assert!(!engine.settings().copy_sound, "read back");
        assert!(
            saved(&dir).ends_with(
                ",\"copy_sound\":false,\"copy_notification\":true,\"speech_model\":\"\",\"auto_check_updates\":false,\"auto_paste\":false}"
            ),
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
        let (engine, rx) = fakes.open(config(&dir));
        reaches(&fakes.transcriber.warms, 1);
        let _warmed = until(&rx, |_| true).unwrap();
        let before = engine.state();
        std::fs::create_dir_all(dir.path().join("settings.json")).unwrap();
        let saved = engine.set_settings(Settings {
            summaries: false,
            library_open: false,
            vocabulary: String::new(),
            cleanup: false,
            summary_model: String::new(),
            cleanup_model: String::new(),
            library_width: 220,
            input_device: String::new(),
            silence_split_ms: 0,
            keep_segments: false,
            learned_vocabulary: String::new(),
            model_folder: String::new(),
            toggle_shortcut: "Opt+Cmd+D".to_string(),
            pause_shortcut: "Opt+Cmd+P".to_string(),
            copy_sound: true,
            copy_notification: true,
            speech_model: "parakeet-tdt-0.6b-v3".to_string(),
            auto_check_updates: false,
            auto_paste: false,
        });
        assert!(
            matches!(&saved, Err(EngineError::Settings(_))),
            "an error: {saved:?}"
        );
        assert_eq!(
            engine.state(),
            before,
            "failed write leaves published state and revision unchanged"
        );
        // Any Event::State emitted after open in Eager mode can only be the
        // unchanged revision-0 startup warm completion, never a settings change.
        while let Ok(Event::State(snap)) = rx.try_recv() {
            assert_eq!(snap, before, "failed write emits no changed Event::State");
        }
    }

    /// A `settings.json` in which every field differs from its default.
    fn all_changed(dir: &TempDir) -> String {
        let root = dir.path().display();
        format!(
            r#"{{"summaries":false,"library_open":false,"vocabulary":"{root}/mine/terms.txt","cleanup":true,"summary_model":"summary:1","cleanup_model":"cleanup:1","library_width":300,"input_device":"USB mic","silence_split_ms":2000,"keep_segments":true,"learned_vocabulary":"{root}/mine/learned.txt","model_folder":"{root}/mine/models","toggle_shortcut":"Opt+Cmd+K","pause_shortcut":"Opt+Cmd+J","copy_sound":false,"copy_notification":false,"speech_model":"parakeet-tdt-0.6b-v3","auto_check_updates":true,"auto_paste":true}}"#
        )
    }

    #[test]
    fn a_reset_saves_the_defaults_and_keeps_what_is_set_elsewhere() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", all_changed(&dir).as_bytes());
        let (engine, _rx) = Fakes::default().open(managed_config(&dir));
        let before = engine.state().revision;
        let want = Settings {
            summaries: true,
            library_open: false,
            vocabulary: default_vocabulary(&dir),
            cleanup: false,
            summary_model: String::new(),
            cleanup_model: String::new(),
            library_width: 300,
            input_device: "USB mic".to_string(),
            silence_split_ms: 0,
            keep_segments: true,
            learned_vocabulary: default_learned(&dir),
            model_folder: default_model(&dir),
            toggle_shortcut: "Opt+Cmd+D".to_string(),
            pause_shortcut: "Opt+Cmd+P".to_string(),
            copy_sound: true,
            copy_notification: true,
            speech_model: String::new(),
            auto_check_updates: false,
            auto_paste: false,
        };
        assert_eq!(engine.reset_settings(), Ok(want.clone()), "answered");
        assert_eq!(engine.settings(), want, "read back");
        assert_eq!(
            saved(&dir),
            r#"{"summaries":true,"library_open":false,"vocabulary":"","cleanup":false,"summary_model":"","cleanup_model":"","library_width":300,"input_device":"USB mic","silence_split_ms":0,"keep_segments":true,"learned_vocabulary":"","model_folder":"","toggle_shortcut":"Opt+Cmd+D","pause_shortcut":"Opt+Cmd+P","copy_sound":true,"copy_notification":true,"speech_model":"","auto_check_updates":false,"auto_paste":false}"#,
            "on disk"
        );
        assert_eq!(
            (engine.state().requested_model, engine.state().revision),
            (None, before + 1),
            "the speech model choice is published as Automatic"
        );
        assert_eq!(
            model_log(&dir)
                .iter()
                .rfind(|v| v.get("event") == Some(&json!("settings")))
                .cloned(),
            Some(json!({
                "event": "settings",
                "requested": "",
                "stored": "",
                "answered": default_model(&dir),
                "dropped": false
            })),
            "logged like any other save"
        );
        let _report = engine.shutdown();
        assert_eq!(
            engine.reset_settings(),
            Err(EngineError::ShutDown),
            "refused after shutdown"
        );
    }

    #[test]
    fn a_reset_that_would_change_a_busy_speech_model_changes_nothing() {
        let dir = TempDir::new().unwrap();
        let file = all_changed(&dir);
        write(&dir, "settings.json", file.as_bytes());
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let _recording = engine.record().unwrap();
        let before = engine.state();
        assert_eq!(
            engine.reset_settings(),
            Err(EngineError::ModelBusy),
            "refused"
        );
        assert_eq!(saved(&dir), file, "settings.json is untouched");
        assert_eq!(engine.state(), before, "published state is untouched");
    }

    #[test]
    fn a_reset_that_cannot_be_saved_changes_nothing() {
        let dir = TempDir::new().unwrap();
        let file = all_changed(&dir);
        write(&dir, "settings.json", file.as_bytes());
        let (engine, _rx) = Fakes::default().open(managed_config(&dir));
        let before = engine.state();
        std::fs::create_dir_all(dir.path().join("settings.json.partial")).unwrap();
        let reset = engine.reset_settings();
        assert!(
            matches!(&reset, Err(EngineError::Settings(_))),
            "an error: {reset:?}"
        );
        assert_eq!(saved(&dir), file, "settings.json is untouched");
        assert_eq!(engine.state(), before, "published state is untouched");
    }

    #[test]
    fn a_reset_deletes_no_file() {
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", all_changed(&dir).as_bytes());
        let files = [
            "library/20261026-140309/transcript.txt",
            "library/20261026-140309/audio.m4a",
            "vocabulary.txt",
            "learned.txt",
            "mine/terms.txt",
            "mine/learned.txt",
            "mine/models/parakeet-tdt-0.6b-v3-Q8_0.gguf",
            "models/whisper-large-v3-turbo-Q8_0.gguf",
        ];
        for path in files {
            write(&dir, path, path.as_bytes());
        }
        let (engine, _rx) = Fakes::default().open(EngineConfig {
            library: true,
            ..managed_config(&dir)
        });
        let _reset = engine.reset_settings().unwrap();
        let _report = engine.shutdown();
        for path in files {
            assert_eq!(
                std::fs::read(dir.path().join(path)).ok(),
                Some(path.as_bytes().to_vec()),
                "{path}"
            );
        }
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
            summary_model: String::new(),
            cleanup_model: String::new(),
            library_width: 220,
            input_device: String::new(),
            silence_split_ms: 0,
            keep_segments: false,
            learned_vocabulary: default_learned(&dir),
            model_folder: default_model(&dir),
            toggle_shortcut: "Opt+Cmd+D".to_string(),
            pause_shortcut: "Opt+Cmd+P".to_string(),
            copy_sound: true,
            copy_notification: true,
            speech_model: String::new(),
            auto_check_updates: false,
            auto_paste: false,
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
            summary_model: String::new(),
            cleanup_model: String::new(),
            library_width: 220,
            input_device: String::new(),
            silence_split_ms: 0,
            keep_segments: false,
            learned_vocabulary: String::new(),
            model_folder: String::new(),
            toggle_shortcut: "Opt+Cmd+D".to_string(),
            pause_shortcut: "Opt+Cmd+P".to_string(),
            copy_sound: true,
            copy_notification: true,
            speech_model: String::new(),
            auto_check_updates: false,
            auto_paste: false,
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
                summary_model: String::new(),
                cleanup_model: String::new(),
                library_width: 220,
                input_device: String::new(),
                silence_split_ms: 0,
                keep_segments: false,
                learned_vocabulary: String::new(),
                model_folder: String::new(),
                toggle_shortcut: "Opt+Cmd+D".to_string(),
                pause_shortcut: "Opt+Cmd+P".to_string(),
                copy_sound: true,
                copy_notification: true,
                speech_model: String::new(),
                auto_check_updates: false,
                auto_paste: false,
            })
            .unwrap();
        let back = engine
            .set_settings(Settings {
                summaries: true,
                library_open: true,
                vocabulary: default_vocabulary(&dir),
                cleanup: false,
                summary_model: String::new(),
                cleanup_model: String::new(),
                library_width: 220,
                input_device: String::new(),
                silence_split_ms: 0,
                keep_segments: false,
                learned_vocabulary: String::new(),
                model_folder: String::new(),
                toggle_shortcut: "Opt+Cmd+D".to_string(),
                pause_shortcut: "Opt+Cmd+P".to_string(),
                copy_sound: true,
                copy_notification: true,
                speech_model: String::new(),
                auto_check_updates: false,
                auto_paste: false,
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
                summary_model: String::new(),
                cleanup_model: String::new(),
                library_width: 220,
                input_device: String::new(),
                silence_split_ms: 0,
                keep_segments: false,
                learned_vocabulary: String::new(),
                model_folder: String::new(),
                toggle_shortcut: "Opt+Cmd+D".to_string(),
                pause_shortcut: "Opt+Cmd+P".to_string(),
                copy_sound: true,
                copy_notification: true,
                speech_model: String::new(),
                auto_check_updates: false,
                auto_paste: false,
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
                summary_model: String::new(),
                cleanup_model: String::new(),
                library_width: 220,
                input_device: String::new(),
                silence_split_ms: 0,
                keep_segments: false,
                learned_vocabulary: String::new(),
                model_folder: String::new(),
                toggle_shortcut: "Opt+Cmd+D".to_string(),
                pause_shortcut: "Opt+Cmd+P".to_string(),
                copy_sound: true,
                copy_notification: true,
                speech_model: String::new(),
                auto_check_updates: false,
                auto_paste: false,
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
            copy_notification: true,
            speech_model: String::new(),
            auto_check_updates: false,
            auto_paste: false,
        }
    }

    #[test]
    fn with_no_model_saved_both_are_answered_as_empty_unless_fallback_configured() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx0) = Fakes::default().open(config(&dir));
        assert_eq!(engine.settings(), with_models(&dir, "", ""), "no file");
        write(
            &dir,
            "settings.json",
            br#"{"summaries":true,"library_open":true,"vocabulary":"","cleanup":false,"summary_model":"","cleanup_model":""}"#,
        );
        assert_eq!(engine.settings(), with_models(&dir, "", ""), "saved empty");
        write(&dir, "settings.json", br#"{"summary_model":42}"#);
        assert_eq!(engine.settings().summary_model, "", "not a string");
        let _report0 = engine.shutdown();

        // Explicit configured fallback fills unset fields and acts as the empty-on-disk sentinel.
        let fallback_dir = TempDir::new().unwrap();
        let fallback_cfg = |d: &TempDir| EngineConfig {
            summary_model: "fallback:1".to_string(),
            ..config(d)
        };
        let (fb_engine, _rx1) = Fakes::default().open(fallback_cfg(&fallback_dir));
        assert_eq!(
            fb_engine.settings(),
            with_models(&fallback_dir, "fallback:1", "fallback:1"),
            "explicit configured fallback answers unset fields"
        );
        let chosen = with_models(&fallback_dir, "gemma3:4b", "llama3:8b");
        assert_eq!(fb_engine.set_settings(chosen.clone()), Ok(chosen));
        let back = fb_engine
            .set_settings(with_models(&fallback_dir, "fallback:1", "llama3:8b"))
            .unwrap();
        assert_eq!(
            back,
            with_models(&fallback_dir, "fallback:1", "llama3:8b"),
            "fallback answered"
        );
        assert!(
            saved(&fallback_dir).contains(r#""summary_model":"","cleanup_model":"llama3:8b""#),
            "explicit fallback stored empty: {}",
            saved(&fallback_dir)
        );
        let _report1 = fb_engine.shutdown();

        let (reopened, _rx2) = Fakes::default().open(fallback_cfg(&fallback_dir));
        assert_eq!(
            reopened.settings(),
            with_models(&fallback_dir, "fallback:1", "llama3:8b"),
            "explicit fallback and saved model survive reopen"
        );
        let _report2 = reopened.shutdown();
    }

    #[test]
    fn the_models_are_saved_kept_when_empty_and_persist_across_reopen() {
        let dir = TempDir::new().unwrap();
        // Legacy settings.json without model fields or with empty strings stays empty across unrelated saves and reopen.
        write(&dir, "settings.json", br#"{"summaries":true}"#);
        let (engine, _rx0) = Fakes::default().open(config(&dir));
        assert_eq!(
            engine.settings(),
            with_models(&dir, "", ""),
            "legacy absent fields answer empty"
        );
        let unrelated = Settings {
            summaries: false,
            ..engine.settings()
        };
        assert_eq!(
            engine.set_settings(unrelated.clone()),
            Ok(unrelated.clone()),
            "unrelated save preserves unset models"
        );
        assert!(
            saved(&dir).contains(r#""summary_model":"","cleanup_model":"""#),
            "unset models stored empty: {}",
            saved(&dir)
        );
        let _report0 = engine.shutdown();

        let (reopened, _rx1) = Fakes::default().open(config(&dir));
        assert_eq!(reopened.settings(), unrelated, "unset survives reopen");

        // Saving explicit names — including the old default tag — persists verbatim (never cleared to "").
        let chosen = with_models(&dir, "gemma3:4b", "qwen3.8:27b-mlx");
        assert_eq!(
            reopened.set_settings(chosen.clone()),
            Ok(chosen.clone()),
            "saved"
        );
        assert_eq!(reopened.settings(), chosen, "read back");
        assert!(
            saved(&dir)
                .contains(r#""summary_model":"gemma3:4b","cleanup_model":"qwen3.8:27b-mlx""#),
            "old tag stored verbatim on disk: {}",
            saved(&dir)
        );
        assert_eq!(
            reopened.set_settings(with_models(&dir, "", "")),
            Ok(chosen.clone()),
            "empty keeps both saved models"
        );
        let _report1 = reopened.shutdown();

        let (reopened2, _rx2) = Fakes::default().open(config(&dir));
        assert_eq!(
            reopened2.settings(),
            chosen,
            "explicit saved names survive reopen"
        );
        let _report2 = reopened2.shutdown();
    }

    #[test]
    fn the_summary_asks_the_model_saved_after_the_engine_opened() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(library_config(&dir));
        let _: Settings = engine
            .set_settings(with_models(&dir, "gemma3:4b", ""))
            .unwrap();
        let _recording = engine.record().unwrap();
        let _text = engine.stop_and_wait(PATIENCE).unwrap();
        let _summarized = until(&rx, |s| s.library_revision == 2).unwrap();
        assert_eq!(
            *fakes.summarizer.models.lock().unwrap(),
            ["gemma3:4b"],
            "chosen"
        );
    }

    #[test]
    fn with_no_model_saved_the_summary_uses_an_explicit_configured_fallback() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(EngineConfig {
            summary_model: "fallback:1".to_string(),
            ..library_config(&dir)
        });
        let _recording = engine.record().unwrap();
        let _text = engine.stop_and_wait(PATIENCE).unwrap();
        let _summarized = until(&rx, |s| s.library_revision == 2).unwrap();
        assert_eq!(
            *fakes.summarizer.models.lock().unwrap(),
            [""],
            "passes empty so adapter uses its explicit configured fallback"
        );
    }

    fn assert_act_finish_matrix_case(
        settings_json: &[u8],
        pause_first: bool,
        want_text: &str,
        want_cleaner_models: &[&str],
        want_summarizer_models: &[&str],
        want_summary_source: &str,
        want_cleanup_label: &str,
    ) {
        const ENTRY_ID: &str = "20261026-140309";
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", settings_json);
        write(&dir, "vocabulary.txt", b"Hello\n");
        let clipboard = RecordingClipboard::default();
        let fakes = cleaning(Ok("Hello world"));
        let (engine, rx) = fakes.open(EngineConfig {
            clipboard: Some(Arc::new(clipboard.clone())),
            ..library_config(&dir)
        });
        let _new = engine.act(Action::New, "").unwrap();
        let _rec = engine.act(Action::Record, "").unwrap();
        let finished = if pause_first {
            let _paused = engine.act(Action::Pause, "").unwrap();
            let _settled = until(&rx, |s| s.phase == Phase::Paused && s.pending == 0).unwrap();
            engine.act(Action::Done, "").unwrap()
        } else {
            let _done = engine.act(Action::Done, "").unwrap();
            until(&rx, |s| s.phase == Phase::Finished).unwrap()
        };
        assert_eq!(finished.phase, Phase::Finished, "finished");
        assert_eq!(finished.text, want_text, "transcript");
        assert!(!finished.post_processing, "no pending cleanup");
        assert_eq!(*clipboard.writes.lock().unwrap(), [want_text], "copied");
        reaches(&fakes.encoder.calls, 1);
        if want_summarizer_models.is_empty() {
            thread::sleep(QUIET);
            assert_eq!(engine.state().library_revision, 1, "archive only");
        } else {
            let _summarized = until(&rx, |s| s.library_revision == 2).unwrap();
        }
        assert_eq!(
            *fakes.cleaner.models.lock().unwrap(),
            want_cleaner_models,
            "cleaner calls"
        );
        assert_eq!(
            *fakes.summarizer.models.lock().unwrap(),
            want_summarizer_models,
            "summarizer calls"
        );
        let entry_text =
            std::fs::read_to_string(dir.path().join(format!("library/{ENTRY_ID}/entry.json")))
                .unwrap();
        let entry: Value = serde_json::from_str(&entry_text).unwrap();
        assert_eq!(entry["summary_source"], want_summary_source);
        assert_eq!(entry["cleanup"], want_cleanup_label);
        assert!(entry.get("cleanup_error").is_none(), "no cleanup_error");
        let _report = engine.shutdown();
    }

    #[test]
    fn unset_models_independently_suppress_only_their_own_job_through_act_finish() {
        // 1. Named cleanup + unset summary: cleanup runs, summary skipped, excerpt kept.
        assert_act_finish_matrix_case(
            br#"{"summaries":true,"cleanup":true,"cleanup_model":"clean:1","summary_model":""}"#,
            false,
            "Hello world",
            &["clean:1"],
            &[],
            "excerpt",
            "cleaned",
        );
        // 2. Unset cleanup + named summary: cleanup skipped, summary runs, raw text copied.
        assert_act_finish_matrix_case(
            br#"{"summaries":true,"cleanup":true,"cleanup_model":"","summary_model":"title:1"}"#,
            false,
            "hello world",
            &[],
            &["title:1"],
            "ollama",
            "off",
        );
        // 3. Positive control: both named -> both cleanup and summary run.
        assert_act_finish_matrix_case(
            br#"{"summaries":true,"cleanup":true,"cleanup_model":"clean:1","summary_model":"title:1"}"#,
            false,
            "Hello world",
            &["clean:1"],
            &["title:1"],
            "ollama",
            "cleaned",
        );
        // 4. Both unset -> Pause -> Done via Engine::act skips both synchronously.
        assert_act_finish_matrix_case(
            br#"{"summaries":true,"cleanup":true,"cleanup_model":"","summary_model":""}"#,
            true,
            "hello world",
            &[],
            &[],
            "excerpt",
            "off",
        );
    }

    #[test]
    fn named_cleanup_saved_during_held_segment_runs_at_settle() {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"summaries":false,"cleanup":true,"cleanup_model":""}"#,
        );
        write(&dir, "vocabulary.txt", b"Hello\n");
        let (transcriber, decode_gate) = FakeTranscriber::default().gated();
        let (transcriber, decode_entered) = transcriber.entering();
        let fakes = Fakes {
            transcriber,
            ..cleaning(Ok("Hello world"))
        };
        let (engine, _rx) = fakes.open(library_config(&dir));
        let _rec = engine.record().unwrap();
        let _done = engine.stop().unwrap();
        decode_entered.recv_timeout(PATIENCE).unwrap();

        // Save a named cleanup model while the segment worker holds transcription.
        let mut s = engine.settings();
        s.cleanup_model = "saved-mid-seg:1".to_string();
        let _saved = engine.set_settings(s).unwrap();
        decode_gate.send(()).unwrap();

        assert_eq!(
            engine.wait(PATIENCE).unwrap(),
            "Hello world",
            "settle refreshes eligibility under lock and runs saved cleanup model"
        );
        assert_eq!(
            *fakes.cleaner.models.lock().unwrap(),
            ["saved-mid-seg:1"],
            "newly saved cleanup model used"
        );
        let _report = engine.shutdown();
    }

    #[test]
    fn named_summary_saved_during_held_cleanup_runs_at_archive() {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"summaries":true,"summary_model":"","cleanup":true,"cleanup_model":"clean:1"}"#,
        );
        write(&dir, "vocabulary.txt", b"Hello\n");
        let (cleaner, clean_entered, clean_gate) = FakeCleaner::default().gated();
        *cleaner.reply.lock().unwrap() = Ok("Hello world".to_string());
        let fakes = Fakes {
            cleaner,
            ..Fakes::default()
        };
        let (engine, rx) = fakes.open(library_config(&dir));
        let _rec = engine.record().unwrap();
        let _done = engine.stop().unwrap();
        clean_entered.recv_timeout(PATIENCE).unwrap();

        // Save a named title model while cleanup is held.
        let mut s = engine.settings();
        s.summary_model = "saved-mid-clean:1".to_string();
        let _saved = engine.set_settings(s).unwrap();
        clean_gate.send(()).unwrap();

        assert_eq!(engine.wait(PATIENCE).unwrap(), "Hello world");
        let _summarized = until(&rx, |snap| snap.library_revision == 2).unwrap();
        assert_eq!(
            *fakes.summarizer.models.lock().unwrap(),
            ["saved-mid-clean:1"],
            "archive refreshes eligibility under lock and runs newly saved summary model"
        );
        let _report = engine.shutdown();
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
    fn an_unset_cleanup_model_warms_only_an_explicit_fallback_and_otherwise_skips_warming() {
        // Default EngineConfig::new has no fallback: enabled cleanup with unset model warms nothing.
        let unset_dir = TempDir::new().unwrap();
        write(&unset_dir, "settings.json", br#"{"cleanup":true}"#);
        let unset_fakes = Fakes::default();
        let (unset_engine, _rx0) = unset_fakes.open(warm_config(&unset_dir, TICK));
        thread::sleep(QUIET);
        let _report0 = unset_engine.shutdown();
        assert!(
            unset_fakes.warmer.seen().is_empty(),
            "enabled cleanup with unset effective model schedules no warm calls: {:?}",
            unset_fakes.warmer.seen()
        );

        // Explicit embedder fallback in EngineConfig::summary_model warms that fallback.
        let dir = TempDir::new().unwrap();
        write(&dir, "settings.json", br#"{"cleanup":true}"#);
        let fakes = Fakes::default();
        let (engine, _rx1) = fakes.open(EngineConfig {
            summary_model: "fallback:1".to_string(),
            ..warm_config(&dir, TICK)
        });
        let warm = call("warm", "fallback:1");
        let seen = calls_until(&fakes.warmer, |c| count(c, &warm) >= 2);
        assert_eq!(seen.first(), Some(&warm), "the configured fallback");
        let _report1 = engine.shutdown();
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
        write(&dir, "vocabulary.txt", b"Hello\n");
        let (warmer, _gate) = FakeWarmer::default().gated_warm();
        let fakes = Fakes {
            warmer,
            ..cleaning(Ok("Hello world"))
        };
        let (engine, _rx) = fakes.open(EngineConfig {
            keep_warm_every: TICK,
            ..library_config(&dir)
        });
        let _warming = calls_until(&fakes.warmer, |c| !c.is_empty());
        let _recording = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE),
            Ok("Hello world".to_string()),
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
        c.model = ModelSource::Local {
            model: SpeechModel::WhisperLargeV3Turbo,
            path: dir.path().join("absent.gguf"),
        };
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
        // The fake answers in call order, so the first part must be heard
        // before the second can ask.
        let _heard = until(&rx, |s| s.segments == 1 && s.pending == 0).unwrap();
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
        // The fake answers in call order, so the first part must be heard
        // before the second can ask.
        let _heard = until(&rx, |s| s.segments == 1 && s.pending == 0).unwrap();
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
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"gemma3:4b"}"#,
        );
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
        const CLEANUP_SETTINGS: &[u8] = br#"{"cleanup":true,"cleanup_model":"gemma3:4b"}"#;
        let no_list = TempDir::new().unwrap();
        write(&no_list, "settings.json", CLEANUP_SETTINGS);
        assert_eq!(
            context_glossary(EngineConfig {
                lexicon: LexiconSource::None,
                ..library_config(&no_list)
            }),
            "StreamRecorder",
            "rule (e) is off without a word list"
        );

        let listed = TempDir::new().unwrap();
        write(&listed, "settings.json", CLEANUP_SETTINGS);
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
        write(&absent, "settings.json", CLEANUP_SETTINGS);
        assert_eq!(
            context_glossary(EngineConfig {
                lexicon: LexiconSource::File(absent.path().join("absent.txt")),
                ..library_config(&absent)
            }),
            "StreamRecorder",
            "an unreadable list leaves rule (e) off"
        );

        let not_text = TempDir::new().unwrap();
        write(&not_text, "settings.json", CLEANUP_SETTINGS);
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
        write(&empty, "settings.json", CLEANUP_SETTINGS);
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
        write(&bundled_dir, "settings.json", CLEANUP_SETTINGS);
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
        write(&override_dir, "settings.json", CLEANUP_SETTINGS);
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
    fn ranked_terms_survive_new_and_discard_and_distinguish_set_empty_from_clear() {
        use scriber_engine::{AppTerm, RankedTerm};
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"gemma3:4b"}"#,
        );
        write(&dir, "vocabulary.txt", b"UserVocab\n");
        let fakes = cleaning(Ok("hello world"));
        let (engine, _rx) = fakes.open(library_config(&dir));
        let ranked = || {
            vec![
                RankedTerm::Term(AppTerm {
                    term: "tightbeam-lead".into(),
                    spoken: Some("tightbeam lead".into()),
                }),
                RankedTerm::UserVocabulary,
            ]
        };
        engine.set_ranked_terms(ranked());
        let _new = engine.act(Action::New, "").unwrap();
        let _discarded = engine.discard().unwrap();
        let _recording1 = engine.record().unwrap();
        assert_eq!(engine.stop_and_wait(PATIENCE).unwrap(), "hello world");
        assert!(fakes.cleaner.requests.lock().unwrap()[0].starts_with(
            "Glossary:\ntightbeam-lead (spoken: tightbeam lead)\nUserVocab\n\nTranscript:\n"
        ));
        // set_ranked_terms(vec![]) is an active empty override that omits the user glossary.
        engine.set_ranked_terms(vec![]);
        let _recording2 = engine.record().unwrap();
        let _text1 = engine.stop_and_wait(PATIENCE).unwrap();
        assert!(
            fakes.cleaner.requests.lock().unwrap()[1]
                .starts_with("Glossary: none\n\nTranscript:\n")
        );
        // clear_ranked_terms() restores standalone Scriber's default glossary policy.
        engine.set_ranked_terms(ranked());
        engine.clear_ranked_terms();
        let _recording3 = engine.record().unwrap();
        let _text2 = engine.stop_and_wait(PATIENCE).unwrap();
        assert!(
            fakes.cleaner.requests.lock().unwrap()[2]
                .starts_with("Glossary:\nUserVocab\n\nTranscript:\n")
        );
    }

    #[test]
    fn app_setters_after_shutdown_change_no_snapshot_files_or_events() {
        use scriber_engine::{AppTerm, RankedTerm};
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(config(&dir));
        let _warm = until(&rx, |_| true).unwrap();
        let before_shutdown = engine.state();
        engine.set_ranked_terms(vec![
            RankedTerm::Term(AppTerm {
                term: "Before".into(),
                spoken: None,
            }),
            RankedTerm::UserVocabulary,
        ]);
        engine.set_ranked_terms(vec![]);
        engine.clear_ranked_terms();
        assert_eq!(engine.state(), before_shutdown);
        assert!(rx.try_recv().is_err());
        let _report = engine.shutdown();
        let before = engine.state();
        let files = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<std::collections::BTreeSet<_>>();
        engine.set_ranked_terms(vec![RankedTerm::Term(AppTerm {
            term: "Zed".into(),
            spoken: None,
        })]);
        assert_eq!(engine.state(), before);
        engine.set_ranked_terms(vec![]);
        assert_eq!(engine.state(), before);
        engine.clear_ranked_terms();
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

    #[test]
    fn extract_terms_matches_reexported_context_terms_for_configured_and_absent_lexicons() {
        use scriber_core::ports::Lexicon as _;
        use scriber_engine::{LexiconSource, WordList, context};

        assert_eq!(context::MAX_TERMS, 30, "re-exported context::MAX_TERMS");
        assert_eq!(
            context::spoken_forms("--release"),
            vec![
                "dash dash release".to_string(),
                "double dash release".to_string()
            ],
            "re-exported context::spoken_forms"
        );

        let turns = vec![
            "please inspect yukara and StreamRecorder and vortacbox and --release".to_string(),
        ];

        // Bundled SCOWL lexicon: ordinary words filtered out; unknown words & shapes kept; max respected.
        let bundled_dir = TempDir::new().unwrap();
        let bundled_fakes = Fakes::default();
        let (bundled_engine, _bundled_rx) = bundled_fakes.open(EngineConfig {
            lexicon: LexiconSource::Bundled,
            ..config(&bundled_dir)
        });
        let bundled_words = WordList::bundled();
        let bundled_is_word = |w: &str| bundled_words.is_word(w);
        for max in [0, 2, 10] {
            assert_eq!(
                bundled_engine.extract_terms(&turns, max),
                context::terms(&turns, Some(&bundled_is_word), max),
                "Bundled lexicon extract_terms matches context::terms for max={max}"
            );
        }
        assert!(
            bundled_engine
                .extract_terms(&turns, 10)
                .contains(&"yukara".to_string())
                && !bundled_engine
                    .extract_terms(&turns, 10)
                    .contains(&"please".to_string()),
            "Bundled lexicon keeps unknown jargon and excludes ordinary English words"
        );
        let _bundled_report = bundled_engine.shutdown();
        assert_eq!(
            bundled_engine.extract_terms(&turns, 10),
            context::terms(&turns, Some(&bundled_is_word), 10),
            "extract_terms keeps working after shutdown"
        );

        // File lexicon: resolved once at open; later edits or deletion do not change extraction.
        let file_dir = TempDir::new().unwrap();
        let dict_path = file_dir.path().join("custom.dict");
        std::fs::write(&dict_path, b"yukara\nplease\n").unwrap();
        let initial_words = WordList::load(&dict_path).unwrap();
        let initial_is_word = |w: &str| initial_words.is_word(w);
        let file_fakes = Fakes::default();
        let (file_engine, _file_rx) = file_fakes.open(EngineConfig {
            lexicon: LexiconSource::File(dict_path.clone()),
            ..config(&file_dir)
        });
        // Overwrite and remove the dictionary file after open.
        std::fs::write(&dict_path, b"vortacbox\ninspect\n").unwrap();
        assert_eq!(
            file_engine.extract_terms(&turns, 10),
            context::terms(&turns, Some(&initial_is_word), 10),
            "file mutation after open does not alter resolved lexicon"
        );
        std::fs::remove_file(&dict_path).unwrap();
        for max in [0, 1, 3, 10] {
            assert_eq!(
                file_engine.extract_terms(&turns, max),
                context::terms(&turns, Some(&initial_is_word), max),
                "file removal after open does not alter resolved lexicon for max={max}"
            );
        }
        let _file_report = file_engine.shutdown();

        // Absent lexicons (LexiconSource::None and missing file): matches context::terms(..., None, max).
        for source in [
            LexiconSource::None,
            LexiconSource::File(file_dir.path().join("does-not-exist.dict")),
        ] {
            let none_dir = TempDir::new().unwrap();
            let none_fakes = Fakes::default();
            let (none_engine, _none_rx) = none_fakes.open(EngineConfig {
                lexicon: source.clone(),
                ..config(&none_dir)
            });
            for max in [0, 1, 10] {
                assert_eq!(
                    none_engine.extract_terms(&turns, max),
                    context::terms(&turns, None, max),
                    "{source:?}: absent lexicon extract_terms matches context::terms(_, None, {max})"
                );
            }
            assert!(
                !none_engine
                    .extract_terms(&turns, 10)
                    .contains(&"yukara".to_string())
                    && none_engine
                        .extract_terms(&turns, 10)
                        .contains(&"StreamRecorder".to_string()),
                "{source:?}: ordinary-word rule is off while shape rules still extract"
            );
            let _none_report = none_engine.shutdown();
        }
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
        let local_file = local_dir.path().join("local-model.gguf");
        let engine_missing = Engine::open(
            EngineConfig {
                model: ModelSource::Local {
                    model: SpeechModel::ParakeetTdt06bV3,
                    path: local_file.clone(),
                },
                ..managed_config(&local_dir)
            },
            Arc::new(|_| {}),
        );
        let st = engine_missing.model_status();
        assert_eq!(
            st,
            ModelStatus {
                requested_model: None,
                effective_model: SpeechModel::ParakeetTdt06bV3,
                catalog_install_state: unchecked_install_map(),
                missing_path: Some(local_file.display().to_string()),
                loaded: false,
                can_download: false,
            },
            "managed local missing reports authoritative model and raw path and cannot download"
        );
        assert!(!st.is_installed(), "not installed");
        assert_eq!(
            st.speech_models_info(),
            SpeechModelsInfo::new([]),
            "unchecked local state reports zero verified catalog installs"
        );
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

        std::fs::write(&local_file, b"not-a-real-gguf").unwrap();
        let engine_present = Engine::open(
            EngineConfig {
                model: ModelSource::Local {
                    model: SpeechModel::ParakeetTdt06bV3,
                    path: local_file.clone(),
                },
                ..managed_config(&local_dir)
            },
            Arc::new(|_| {}),
        );
        let st_present = engine_present.model_status();
        assert_eq!(
            st_present,
            ModelStatus {
                requested_model: None,
                effective_model: SpeechModel::ParakeetTdt06bV3,
                catalog_install_state: unchecked_install_map(),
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
    fn native_open_managed_download_stays_cold_and_enforces_catalog_mirror_verification() {
        let dl_dir = TempDir::new().unwrap();
        let (port, hits, stop_probe, probe) = spawn_http_model_probe();
        let mirrors: BTreeMap<SpeechModel, String> = SpeechModel::ALL
            .into_iter()
            .map(|model| {
                let spec = model.spec();
                (model, format!("http://127.0.0.1:{port}/{}", spec.filename))
            })
            .collect();
        let (tx, rx) = mpsc::channel();
        let engine_dl = Engine::open(
            EngineConfig {
                model: ModelSource::Catalog,
                catalog_mirrors: mirrors,
                ..managed_config(&dl_dir)
            },
            events(Mutex::new(tx)),
        );
        thread::sleep(Duration::from_millis(80));
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "managed catalog open never hits HTTP automatically"
        );
        let status = engine_dl.model_status();
        let effective_model = status.effective_model;
        assert!(
            matches!(
                effective_model,
                SpeechModel::ParakeetTdt06bV3 | SpeechModel::WhisperLargeV3Turbo
            ),
            "fresh-install catalog open auto-selects Parakeet on GPU or Whisper on CPU: {effective_model:?}"
        );
        let spec = effective_model.spec();
        let expected_path = dl_dir.path().join("models").join(&spec.filename);
        let mut missing_map = BTreeMap::new();
        for m in SpeechModel::ALL {
            let _prev_state = missing_map.insert(m, ModelInstallState::Missing);
        }
        assert_eq!(
            status,
            ModelStatus {
                requested_model: None,
                effective_model,
                catalog_install_state: missing_map,
                missing_path: Some(expected_path.display().to_string()),
                loaded: false,
                can_download: true,
            },
            "missing download-capable catalog model reported before download"
        );
        assert_eq!(
            engine_dl.settings().model_folder,
            default_model(&dl_dir),
            "settings available immediately while cold"
        );

        // Mirror overrides only URL and still enforces the selected model's pinned catalog size.
        let _started = engine_dl.download_model().unwrap();
        let failed = until(&rx, |s| s.download.is_none()).unwrap();
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "explicit download_model fetched once from mirror URL"
        );
        let expected_size_error = format!("4 of {} bytes", spec.bytes);
        assert!(
            failed
                .model_error
                .as_deref()
                .is_some_and(|e| e.contains(&expected_size_error)),
            "mirror preserved pinned catalog byte length ({expected_size_error}): {:?}",
            failed.model_error
        );
        assert!(
            !expected_path.exists(),
            "unverified mirror payload is never promoted"
        );
        let _r1 = engine_dl.shutdown();
        stop_probe.store(true, Ordering::SeqCst);
        probe.join().unwrap();
    }

    #[test]
    fn managed_record_preserves_idle_and_finished_sessions_on_readiness_refusal() {
        let dir = TempDir::new().unwrap();
        let model_file = dir.path().join("models/whisper-large-v3-turbo-Q8_0.gguf");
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
            },
            events_cb,
        );
        assert!(engine_slot.set(engine.clone()).is_ok(), "engine stored");

        engine.load_model().unwrap();
        let _rec = engine.record().unwrap();
        let _paused = engine.pause().unwrap();
        entered.recv_timeout(PATIENCE).unwrap();

        let _done = engine.stop().unwrap();
        let state_during_decode = engine.state();
        assert_eq!(
            (
                state_during_decode.requested_model,
                state_during_decode.effective_model
            ),
            (None, SpeechModel::WhisperLargeV3Turbo),
            "Engine::state returns speech identities without blocking on decode context lock"
        );
        let seen = observed.lock().unwrap().clone();
        assert!(
            seen.iter().any(|(phase, st)| *phase == Phase::Transcribing
                && st.loaded
                && st.is_installed()
                && st.can_download),
            "model_status returned from Event::State during gated decode: {seen:?}"
        );

        // Changing speech_model while decode holds the context lock is refused
        // with ModelBusy before saving, without changing requested_model.
        assert_eq!(
            engine.set_settings(Settings {
                speech_model: "parakeet-tdt-0.6b-v3".to_string(),
                ..engine.settings()
            }),
            Err(EngineError::ModelBusy),
            "changing speech_model while transcribing is refused with ModelBusy"
        );
        assert_eq!(
            (
                engine.state().requested_model,
                engine.state().effective_model
            ),
            (None, SpeechModel::WhisperLargeV3Turbo),
            "refused change leaves requested_model and effective_model unchanged"
        );

        decode_gate.send(()).unwrap();
        assert_eq!(
            engine.wait(PATIENCE),
            Ok("hello world".to_string()),
            "decode finishes after unblocking"
        );

        // Once idle, changing speech_model succeeds and its Event::State
        // callback can call model_status without deadlocking.
        let updated = engine
            .set_settings(Settings {
                speech_model: "parakeet-tdt-0.6b-v3".to_string(),
                ..engine.settings()
            })
            .unwrap();
        assert_eq!(
            updated.speech_model, "parakeet-tdt-0.6b-v3",
            "saved once idle"
        );
        assert_eq!(
            engine.state().requested_model,
            Some(SpeechModel::ParakeetTdt06bV3),
            "requested_model updated once idle"
        );
        let _r1 = engine.shutdown();
    }

    #[test]
    fn overlapping_load_model_shares_one_context_initialization() {
        let dir = TempDir::new().unwrap();
        let model_file = dir.path().join("models/whisper-large-v3-turbo-Q8_0.gguf");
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
        let file = dir.path().join("models/whisper-large-v3-turbo-Q8_0.gguf");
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
        let file2 = dir2.path().join("models/whisper-large-v3-turbo-Q8_0.gguf");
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
        let model_file = dir.path().join("models/whisper-large-v3-turbo-Q8_0.gguf");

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
        let file = dir.path().join("models/whisper-large-v3-turbo-Q8_0.gguf");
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
            source: Some(Source {
                url: "fake://model".into(),
                bytes: 4,
                sha256: ABCD.into(),
            }),
            ..Fakes::default()
        };
        let c = managed_config(&dir);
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
        c2.model = ModelSource::Local {
            model: SpeechModel::WhisperLargeV3Turbo,
            path: file2,
        };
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
            summary_model: "gemma3:4b".to_string(),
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
        let model_file = dir.path().join("models/whisper-large-v3-turbo-Q8_0.gguf");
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
                ModelSource::Local {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    path: PathBuf::from("/model.gguf"),
                },
            ),
            (ModelLifecycle::Eager, ModelSource::Catalog),
            (
                ModelLifecycle::Managed,
                ModelSource::Local {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    path: PathBuf::from("/model.gguf"),
                },
            ),
            (ModelLifecycle::Managed, ModelSource::Catalog),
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
                ModelSource::Local {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    path: PathBuf::from("/model.gguf"),
                },
            ),
            (ModelLifecycle::Eager, ModelSource::Catalog),
            (
                ModelLifecycle::Managed,
                ModelSource::Local {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    path: PathBuf::from("/model.gguf"),
                },
            ),
            (ModelLifecycle::Managed, ModelSource::Catalog),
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

    #[test]
    fn a_panicking_cleaner_falls_back_to_raw_transcript_and_allows_another_recording() {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"cleanup":true,"cleanup_model":"gemma3:4b"}"#,
        );
        write(&dir, "vocabulary.txt", b"Hello\n");
        let fakes = cleaning(Ok("Hello world"));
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
            second, "Hello world",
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

    #[test]
    fn dropped_speech_model_logs_exact_safe_record_on_startup_and_settings_without_raw_sentinel() {
        // Startup dropped diagnostic with default Whisper identity and no raw sentinel.
        let dir = TempDir::new().unwrap();
        let startup_sentinel = "SECRET-STARTUP-MODEL-TOKEN-98765";
        write(
            &dir,
            "settings.json",
            format!(r#"{{"speech_model":"{startup_sentinel}"}}"#).as_bytes(),
        );
        let (engine, _rx) = Fakes::default().open(config(&dir));
        assert_eq!(
            engine.settings().speech_model,
            "",
            "normalized to Automatic"
        );
        assert_eq!(
            engine.state().requested_model,
            None,
            "startup requested is None"
        );
        assert_eq!(
            engine.state().effective_model,
            SpeechModel::WhisperLargeV3Turbo,
            "startup effective is Whisper"
        );
        let raw_log = std::fs::read_to_string(dir.path().join("model-log.jsonl")).unwrap();
        assert!(
            !raw_log.contains(startup_sentinel),
            "startup raw invalid string never reaches model-log.jsonl: {raw_log}"
        );
        let startup_records: Vec<Value> = model_log(&dir)
            .into_iter()
            .filter(|v| v.get("event") == Some(&json!("speech_model")))
            .collect();
        assert_eq!(
            startup_records,
            vec![json!({
                "event": "speech_model",
                "origin": "startup",
                "requested": null,
                "effective": "whisper-large-v3-turbo",
                "outcome": "dropped"
            })],
            "exact startup dropped speech_model record"
        );
        let _r1 = engine.shutdown();

        // Startup with non-Whisper adapter identity reports that adapter identity in effective.
        let dir_alt = TempDir::new().unwrap();
        write(
            &dir_alt,
            "settings.json",
            br#"{"speech_model":"unknown-alt-sentinel"}"#,
        );
        let fakes_alt = Fakes::with(FakeTranscriber {
            active: Some(SpeechModel::ParakeetTdt06bV3),
            ..FakeTranscriber::default()
        });
        let (engine_alt, _rx_alt) = fakes_alt.open(config(&dir_alt));
        let alt_records: Vec<Value> = model_log(&dir_alt)
            .into_iter()
            .filter(|v| v.get("event") == Some(&json!("speech_model")))
            .collect();
        assert_eq!(
            alt_records,
            vec![json!({
                "event": "speech_model",
                "origin": "startup",
                "requested": null,
                "effective": "parakeet-tdt-0.6b-v3",
                "outcome": "dropped"
            })],
            "startup dropped record uses adapter active_model in effective"
        );
        let _r2 = engine_alt.shutdown();
    }

    #[test]
    fn startup_absent_empty_wrong_type_and_recognized_speech_models_log_no_drop() {
        for payload in [
            None,
            Some("{}"),
            Some(r#"{"speech_model":""}"#),
            Some(r#"{"speech_model":null}"#),
            Some(r#"{"speech_model":42}"#),
            Some(r#"{"speech_model":true}"#),
            Some(r#"{"speech_model":"parakeet-tdt-0.6b-v3"}"#),
            Some(r#"{"speech_model":"qwen3-asr-1.7b"}"#),
            Some(r#"{"speech_model":"whisper-large-v3-turbo"}"#),
        ] {
            let d = TempDir::new().unwrap();
            if let Some(body) = payload {
                write(&d, "settings.json", body.as_bytes());
            }
            let (e, _rx) = Fakes::default().open(config(&d));
            let dropped: Vec<Value> = model_log(&d)
                .into_iter()
                .filter(|v| v.get("event") == Some(&json!("speech_model")))
                .collect();
            assert!(
                dropped.is_empty(),
                "no dropped record on startup for {payload:?}: {dropped:?}"
            );
            let _rep = e.shutdown();
        }
    }

    #[test]
    fn dropped_speech_model_logs_exact_safe_record_on_settings_submission_without_raw_sentinel() {
        let dir_set = TempDir::new().unwrap();
        let fakes_set = Fakes::with(FakeTranscriber {
            active: Some(SpeechModel::Qwen3Asr17b),
            ..FakeTranscriber::default()
        });
        let (engine_set, _rx_set) = fakes_set.open(managed_config(&dir_set));
        let ok_set = engine_set
            .set_settings(Settings {
                speech_model: "parakeet-tdt-0.6b-v3".to_string(),
                ..engine_set.settings()
            })
            .unwrap();
        assert_eq!(ok_set.speech_model, "parakeet-tdt-0.6b-v3");
        assert!(
            model_log(&dir_set)
                .iter()
                .all(|v| v.get("event") != Some(&json!("speech_model"))),
            "recognized speech_model emits no speech_model log record"
        );

        let settings_sentinel = "SECRET-SETTINGS-MODEL-TOKEN-54321";
        let dropped_set = engine_set
            .set_settings(Settings {
                speech_model: settings_sentinel.to_string(),
                ..engine_set.settings()
            })
            .unwrap();
        assert_eq!(dropped_set.speech_model, "", "normalized to Automatic");
        assert!(
            !saved(&dir_set).contains(settings_sentinel),
            "settings.json never stores raw invalid string"
        );
        assert!(
            saved(&dir_set).contains(r#""speech_model":"""#),
            "settings.json stores normalized Automatic"
        );
        let raw_set_log = std::fs::read_to_string(dir_set.path().join("model-log.jsonl")).unwrap();
        assert!(
            !raw_set_log.contains(settings_sentinel),
            "settings raw invalid string never reaches model-log.jsonl"
        );
        let entries = model_log(&dir_set);
        let speech_entries: Vec<Value> = entries
            .iter()
            .filter(|v| v.get("event") == Some(&json!("speech_model")))
            .cloned()
            .collect();
        assert_eq!(
            speech_entries,
            vec![json!({
                "event": "speech_model",
                "origin": "settings",
                "requested": null,
                "effective": "qwen3-asr-1.7b",
                "outcome": "dropped"
            })],
            "exact settings dropped record using adapter active_model"
        );
        assert!(
            entries
                .iter()
                .any(|v| v.get("event") == Some(&json!("settings"))),
            "existing folder SettingsLine preserved"
        );
        let _r3 = engine_set.shutdown();

        // Reopening after normalized settings save emits no startup dropped record.
        let (reopened, _rx_re) = Fakes::default().open(config(&dir_set));
        let startup_after: Vec<Value> = model_log(&dir_set)
            .into_iter()
            .filter(|v| v.get("origin") == Some(&json!("startup")))
            .collect();
        assert!(
            startup_after.is_empty(),
            "relaunch after normalized settings write emits no startup drop: {startup_after:?}"
        );
        let _r4 = reopened.shutdown();
    }

    fn assert_startup_download_identities(lifecycle: ModelLifecycle, label: &str) {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"speech_model":"parakeet-tdt-0.6b-v3"}"#,
        );
        let model_path = dir.path().join("models/Qwen3-ASR-1.7B-Q8_0.gguf");
        let mut fakes = Fakes::with(FakeTranscriber {
            model: Some(model_path),
            active: Some(SpeechModel::Qwen3Asr17b),
            ..FakeTranscriber::default()
        });
        let (dl_gated, gate_tx) = FakeDownloader {
            body: b"abcd".to_vec(),
            ..FakeDownloader::default()
        }
        .gated();
        fakes.downloader = dl_gated;
        fakes.source = Some(Source {
            url: "https://example.test/qwen.gguf".to_string(),
            bytes: 4,
            sha256: ABCD.to_string(),
        });
        let cfg = EngineConfig {
            model: ModelSource::Catalog,
            model_lifecycle: lifecycle,
            ..config(&dir)
        };
        let (engine, rx) = fakes.open(cfg);
        let state = engine.state();
        assert_eq!(
            (state.requested_model, state.effective_model),
            (
                Some(SpeechModel::ParakeetTdt06bV3),
                SpeechModel::Qwen3Asr17b
            ),
            "{label}: saved requested_model and adapter active_model independent"
        );
        if lifecycle == ModelLifecycle::Eager {
            let dl_state = state.download.expect("eager download starts at launch");
            assert_eq!(
                dl_state.model,
                SpeechModel::Qwen3Asr17b,
                "{label}: Download.model matches the active model being fetched"
            );
            gate_tx.send(()).unwrap();
            let progress =
                until(&rx, |s| s.download.is_some_and(|d| d.received_bytes == 4)).unwrap();
            assert_eq!(
                (
                    progress.requested_model,
                    progress.effective_model,
                    progress.download.map(|d| d.model)
                ),
                (
                    Some(SpeechModel::ParakeetTdt06bV3),
                    SpeechModel::Qwen3Asr17b,
                    Some(SpeechModel::Qwen3Asr17b)
                ),
                "{label}: Event::State download progress keeps identities coherent"
            );
            let done = until(&rx, |s| s.download.is_none()).unwrap();
            assert_eq!(
                (done.requested_model, done.effective_model),
                (
                    Some(SpeechModel::ParakeetTdt06bV3),
                    SpeechModel::Qwen3Asr17b
                ),
                "{label}: Event::State download completion keeps requested and effective"
            );
        }
        let _rep = engine.shutdown();
    }

    #[test]
    fn startup_initializes_requested_model_across_all_four_combinations_separately_from_active_and_download()
     {
        for (label, lifecycle) in [
            ("eager_download", ModelLifecycle::Eager),
            ("managed_download", ModelLifecycle::Managed),
        ] {
            assert_startup_download_identities(lifecycle, label);
        }
        for (label, lifecycle) in [
            ("eager_local", ModelLifecycle::Eager),
            ("managed_local", ModelLifecycle::Managed),
        ] {
            let dir = TempDir::new().unwrap();
            write(
                &dir,
                "settings.json",
                br#"{"speech_model":"parakeet-tdt-0.6b-v3"}"#,
            );
            let model_path = dir.path().join("models/whisper-large-v3-turbo-Q8_0.gguf");
            let fakes = Fakes::with(FakeTranscriber {
                model: Some(model_path.clone()),
                active: Some(SpeechModel::Qwen3Asr17b),
                ..FakeTranscriber::default()
            });
            let cfg = EngineConfig {
                model: ModelSource::Local {
                    model: SpeechModel::Qwen3Asr17b,
                    path: model_path,
                },
                model_lifecycle: lifecycle,
                ..config(&dir)
            };
            let (engine, _rx) = fakes.open(cfg);
            let state = engine.state();
            assert_eq!(
                (state.requested_model, state.effective_model, state.download),
                (
                    Some(SpeechModel::ParakeetTdt06bV3),
                    SpeechModel::Qwen3Asr17b,
                    None
                ),
                "{label}: local launch initializes requested_model and reports active_model"
            );
            let _rep = engine.shutdown();
        }
    }

    type DeliveredState = (u64, Option<SpeechModel>, SpeechModel);
    type DeliveredLog = Arc<Mutex<Vec<DeliveredState>>>;

    fn open_callback_checking_engine(dir: &TempDir) -> (Engine, DeliveredLog, Arc<AtomicUsize>) {
        let fakes = Fakes::default();
        let engine_slot: Arc<std::sync::OnceLock<Engine>> = Arc::new(std::sync::OnceLock::new());
        let delivered: DeliveredLog = Arc::default();
        let callback_checks: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
        let events_cb: Arc<dyn Fn(Event) + Send + Sync> = {
            let engine_slot = Arc::clone(&engine_slot);
            let delivered = Arc::clone(&delivered);
            let callback_checks = Arc::clone(&callback_checks);
            Arc::new(move |ev| {
                if let Event::State(snap) = ev {
                    delivered.lock().unwrap().push((
                        snap.revision,
                        snap.requested_model,
                        snap.effective_model,
                    ));
                    if let Some(eng) = engine_slot.get() {
                        // Callback-safe methods must never deadlock when called from
                        // Event::State published by set_settings.
                        let _status = eng.model_status();
                        eng.set_ollama_cloud_key(Some("cb-safe-key".to_string()));
                        let _prev = callback_checks.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        };
        let recorder = fakes.recorder.clone();
        let transcriber = fakes.transcriber.clone();
        let downloader = fakes.downloader.clone();
        let encoder = fakes.encoder.clone();
        let summarizer = fakes.summarizer.clone();
        let cleaner = fakes.cleaner.clone();
        let warmer = fakes.warmer.clone();
        let engine = Engine::with_adapters(
            managed_config(dir),
            move |_level| scriber_engine::Adapters {
                recorder: Box::new(recorder),
                transcriber: Box::new(transcriber),
                downloader: Box::new(downloader),
                clock: Box::new(crate::common::FakeClock),
                encoder: Box::new(encoder),
                summarizer: Box::new(summarizer),
                cleaner: Box::new(cleaner),
                warmer: Arc::new(warmer),
            },
            events_cb,
        );
        assert!(engine_slot.set(engine.clone()).is_ok(), "engine slot set");
        (engine, delivered, callback_checks)
    }

    #[test]
    fn set_settings_serializes_concurrent_writes_with_ordered_revisions_and_no_op_and_failure_semantics()
     {
        let dir = TempDir::new().unwrap();
        let (engine, delivered, callback_checks) = open_callback_checking_engine(&dir);

        // 1. Unchanged Automatic (including invalid string normalized to Automatic) emits no event.
        let initial_rev = engine.state().revision;
        let _s0 = engine
            .set_settings(Settings {
                summaries: false,
                speech_model: String::new(),
                ..engine.settings()
            })
            .unwrap();
        let _s1 = engine
            .set_settings(Settings {
                speech_model: "invalid-while-already-automatic".to_string(),
                ..engine.settings()
            })
            .unwrap();
        assert_eq!(
            engine.state().revision,
            initial_rev,
            "unchanged normalized Automatic adds no revision"
        );
        assert!(
            delivered.lock().unwrap().is_empty(),
            "unchanged normalized Automatic publishes no Event::State"
        );

        // 2. Changed choice bumps revision once and publishes one ordered event; repeating is a no-op.
        let _s2 = engine
            .set_settings(Settings {
                speech_model: "parakeet-tdt-0.6b-v3".to_string(),
                ..engine.settings()
            })
            .unwrap();
        assert_eq!(
            engine.state().revision,
            initial_rev + 1,
            "changed choice bumps revision once"
        );
        assert_eq!(
            *delivered.lock().unwrap(),
            vec![(
                initial_rev + 1,
                Some(SpeechModel::ParakeetTdt06bV3),
                SpeechModel::WhisperLargeV3Turbo
            )],
            "single ordered Event::State on change"
        );
        assert_eq!(
            callback_checks.load(Ordering::SeqCst),
            1,
            "callback-safe methods ran from set_settings Event::State"
        );
        let _s3 = engine
            .set_settings(Settings {
                summaries: true,
                speech_model: "parakeet-tdt-0.6b-v3".to_string(),
                ..engine.settings()
            })
            .unwrap();
        assert_eq!(
            engine.state().revision,
            initial_rev + 1,
            "unchanged recognized choice adds no revision"
        );
        assert_eq!(
            delivered.lock().unwrap().len(),
            1,
            "unchanged recognized choice publishes no Event::State"
        );

        // 3. Failed write leaves prior disk setting, published state, revision, and model log unchanged.
        assert_failed_settings_write_leaves_state_unchanged(
            &dir,
            &engine,
            &delivered,
            initial_rev + 1,
        );

        // 4. Overlapping concurrent set_settings writes serialize coherently with strictly
        // increasing revisions and final disk/state/last-event agreement.
        assert_concurrent_set_settings_ordered(&engine, &delivered);
        let _rep = engine.shutdown();
    }

    fn assert_failed_settings_write_leaves_state_unchanged(
        dir: &TempDir,
        engine: &Engine,
        delivered: &Mutex<Vec<DeliveredState>>,
        expected_rev: u64,
    ) {
        let log_before_fail = model_log(dir);
        let disk_before_fail = saved(dir);
        std::fs::create_dir_all(dir.path().join("settings.json.partial")).unwrap();
        let err_valid = engine.set_settings(Settings {
            speech_model: "qwen3-asr-1.7b".to_string(),
            ..engine.settings()
        });
        assert!(
            matches!(err_valid, Err(EngineError::Settings(_))),
            "partial write failure returns Settings error: {err_valid:?}"
        );
        let err_invalid = engine.set_settings(Settings {
            speech_model: "FAIL-WRITE-SENTINEL".to_string(),
            ..engine.settings()
        });
        assert!(
            matches!(err_invalid, Err(EngineError::Settings(_))),
            "partial write failure with invalid speech_model returns Settings error: {err_invalid:?}"
        );
        assert_eq!(saved(dir), disk_before_fail, "prior disk setting intact");
        assert_eq!(
            engine.settings().speech_model,
            "parakeet-tdt-0.6b-v3",
            "readback still sees prior setting"
        );
        assert_eq!(
            (engine.state().revision, engine.state().requested_model),
            (expected_rev, Some(SpeechModel::ParakeetTdt06bV3)),
            "published state and revision unchanged on failed write"
        );
        assert_eq!(
            delivered.lock().unwrap().len(),
            1,
            "no Event::State published on failed write"
        );
        assert_eq!(
            model_log(dir),
            log_before_fail,
            "no model-log entry written on failed save"
        );
        std::fs::remove_dir(dir.path().join("settings.json.partial")).unwrap();
    }

    fn assert_concurrent_set_settings_ordered(
        engine: &Engine,
        delivered: &Mutex<Vec<DeliveredState>>,
    ) {
        let choices = [
            "parakeet-tdt-0.6b-v3",
            "qwen3-asr-1.7b",
            "whisper-large-v3-turbo",
            "",
        ];
        let base_settings = engine.settings();
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|tid| {
                let eng = engine.clone();
                let bar = Arc::clone(&barrier);
                let base = base_settings.clone();
                thread::spawn(move || {
                    let _wait = bar.wait();
                    for choice in choices.into_iter().cycle().skip(tid).take(8) {
                        let _ans = eng
                            .set_settings(Settings {
                                speech_model: choice.to_string(),
                                ..base.clone()
                            })
                            .unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }

        let all = delivered.lock().unwrap().clone();
        assert!(all.len() > 1, "concurrent updates published events");
        for pair in all.windows(2) {
            assert_eq!(
                pair[1].0,
                pair[0].0.wrapping_add(1),
                "Event::State revisions strictly increase by 1: {pair:?}"
            );
            assert_ne!(
                pair[1].1, pair[0].1,
                "no duplicate unchanged preference event emitted: {pair:?}"
            );
        }
        let final_state = engine.state();
        let final_disk = SpeechModel::from_id(&engine.settings().speech_model);
        let last_event = *all.last().unwrap();
        assert_eq!(
            final_state.requested_model, final_disk,
            "final published state matches persisted settings.json"
        );
        assert_eq!(
            (final_state.revision, final_state.requested_model),
            (last_event.0, last_event.1),
            "final state matches last delivered Event::State"
        );
    }

    // ---- transcribe-cpp catalog cutover tests (Criteria 8-12, 14-17) --------

    fn synthetic_digests(body: &[u8]) -> BTreeMap<SpeechModel, (u64, String)> {
        let len = u64::try_from(body.len()).unwrap();
        let sha = format!("{:x}", Sha256::digest(body));
        SpeechModel::ALL
            .into_iter()
            .map(|m| (m, (len, sha.clone())))
            .collect()
    }

    fn compute_dev(
        name: &str,
        description: &str,
        kind: &str,
        device_type: ComputeDeviceType,
        device_id: Option<&str>,
    ) -> ComputeDevice {
        ComputeDevice {
            name: name.to_string(),
            description: description.to_string(),
            kind: kind.to_string(),
            device_type,
            device_id: device_id.map(str::to_string),
            device_uuid: Some("11111111-2222-3333-4444-555555555555".to_string()),
            memory_total: 8_000_000_000,
            memory_free: 4_000_000_000,
            index: Some(0),
        }
    }

    type LoadedLog = Arc<Mutex<Vec<(PathBuf, Option<String>)>>>;
    type CallbackObservations = Arc<Mutex<Vec<(Option<SpeechModel>, SpeechModel, ModelStatus)>>>;

    fn catalog_env(
        devices: Vec<ComputeDevice>,
        body: &[u8],
        downloader: FakeDownloader,
        loaded_paths: LoadedLog,
        drops: Arc<AtomicUsize>,
    ) -> CatalogTestEnv {
        CatalogTestEnv {
            devices,
            artifact_digests: synthetic_digests(body),
            downloader: Box::new(downloader),
            on_load: Arc::new(move |path, dev| {
                loaded_paths
                    .lock()
                    .unwrap()
                    .push((path.to_path_buf(), dev.and_then(|d| d.device_id.clone())));
                Ok(dev.map_or_else(|| "cpu".to_string(), |d| d.kind.clone()))
            }),
            on_drop: Arc::new(move || {
                let _prev = drops.fetch_add(1, Ordering::SeqCst);
            }),
        }
    }

    #[test]
    fn engine_open_resolves_explicit_device_selection_and_software_default() {
        // Real Engine::open with a missing explicit PCI selector fails closed on load.
        let real_dir = TempDir::new().unwrap();
        let local_file = real_dir.path().join("dummy.gguf");
        std::fs::write(&local_file, b"dummy").unwrap();
        let real_engine = Engine::open(
            EngineConfig {
                model: ModelSource::Local {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    path: local_file,
                },
                device_selection: Some(DeviceSelection::parse("vulkan@0000:ff:1f.7").unwrap()),
                ..managed_config(&real_dir)
            },
            Arc::new(|_| {}),
        );
        let real_err = real_engine.load_model().unwrap_err();
        assert!(
            matches!(real_err, EngineError::Failed(ref msg) if msg.contains("no live vulkan compute device")),
            "real Engine::open fails closed for missing explicit PCI device: {real_err:?}"
        );
        let _r0 = real_engine.shutdown();

        let body = b"abcd";
        let llvmpipe = compute_dev(
            "Vulkan0",
            "llvmpipe (LLVM 18)",
            "vulkan",
            ComputeDeviceType::Gpu,
            Some("0000:00:00.0"),
        );
        let hw_vulkan = compute_dev(
            "Vulkan1",
            "AMD Radeon RX 7900",
            "vulkan",
            ComputeDeviceType::Gpu,
            Some("0000:01:00.0"),
        );
        let hw_igpu = compute_dev(
            "Vulkan2",
            "Intel UHD",
            "vulkan",
            ComputeDeviceType::Igpu,
            Some("0000:00:02.0"),
        );

        // 1. Default without explicit selection: llvmpipe is first GPU -> fails closed (Whisper).
        let dir1 = TempDir::new().unwrap();
        let e1 = Engine::open_catalog_for_test(
            managed_config(&dir1),
            catalog_env(
                vec![llvmpipe.clone(), hw_igpu],
                body,
                FakeDownloader::default(),
                Arc::default(),
                Arc::default(),
            ),
            Arc::new(|_| {}),
        );
        assert_eq!(
            e1.model_status().effective_model,
            SpeechModel::WhisperLargeV3Turbo,
            "llvmpipe default GPU fails closed"
        );
        let _r1 = e1.shutdown();

        // 2. Explicit unique Vulkan PCI match qualifies hardware GPU (selects Parakeet) and loads on it.
        let dir2 = TempDir::new().unwrap();
        write(&dir2, "models/parakeet-tdt-0.6b-v3-Q8_0.gguf", body);
        let loaded: LoadedLog = Arc::default();
        let e2 = Engine::open_catalog_for_test(
            EngineConfig {
                device_selection: Some(DeviceSelection::parse("vulkan@0000:01:00.0").unwrap()),
                ..managed_config(&dir2)
            },
            catalog_env(
                vec![llvmpipe, hw_vulkan],
                body,
                FakeDownloader::default(),
                Arc::clone(&loaded),
                Arc::default(),
            ),
            Arc::new(|_| {}),
        );
        assert_eq!(
            e2.model_status().effective_model,
            SpeechModel::ParakeetTdt06bV3,
            "explicit hardware Vulkan qualifies"
        );
        e2.load_model().unwrap();
        assert_eq!(
            loaded.lock().unwrap()[0].1.as_deref(),
            Some("0000:01:00.0"),
            "matched live device PCI id passed"
        );
        let _r2 = e2.shutdown();
    }

    #[test]
    fn engine_open_fails_closed_on_missing_or_ambiguous_pci_selection() {
        let body = b"abcd";
        let hw_vulkan = compute_dev(
            "Vulkan1",
            "AMD Radeon RX 7900",
            "vulkan",
            ComputeDeviceType::Gpu,
            Some("0000:01:00.0"),
        );

        // Missing PCI match fails closed in policy and on load_model.
        let dir3 = TempDir::new().unwrap();
        write(&dir3, "models/whisper-large-v3-turbo-Q8_0.gguf", body);
        let e3 = Engine::open_catalog_for_test(
            EngineConfig {
                device_selection: Some(DeviceSelection::parse("vulkan@0000:09:00.0").unwrap()),
                ..managed_config(&dir3)
            },
            catalog_env(
                vec![hw_vulkan.clone()],
                body,
                FakeDownloader::default(),
                Arc::default(),
                Arc::default(),
            ),
            Arc::new(|_| {}),
        );
        assert_eq!(
            e3.model_status().effective_model,
            SpeechModel::WhisperLargeV3Turbo,
            "missing PCI -> CPU policy"
        );
        let miss_err = e3.load_model().unwrap_err();
        assert!(
            matches!(miss_err, EngineError::Failed(ref m) if m.contains("no live vulkan compute device")),
            "missing PCI fails closed on load_model: {miss_err:?}"
        );
        let _r3 = e3.shutdown();

        // Ambiguous duplicate PCI match fails closed in policy and on load_model.
        let dir4 = TempDir::new().unwrap();
        write(&dir4, "models/whisper-large-v3-turbo-Q8_0.gguf", body);
        let e4 = Engine::open_catalog_for_test(
            EngineConfig {
                device_selection: Some(DeviceSelection::parse("vulkan@0000:01:00.0").unwrap()),
                ..managed_config(&dir4)
            },
            catalog_env(
                vec![hw_vulkan.clone(), hw_vulkan],
                body,
                FakeDownloader::default(),
                Arc::default(),
                Arc::default(),
            ),
            Arc::new(|_| {}),
        );
        assert_eq!(
            e4.model_status().effective_model,
            SpeechModel::WhisperLargeV3Turbo,
            "ambiguous PCI -> CPU policy"
        );
        let amb_err = e4.load_model().unwrap_err();
        assert!(
            matches!(amb_err, EngineError::Failed(ref m) if m.contains("ambiguous vulkan compute device")),
            "ambiguous PCI fails closed on load_model: {amb_err:?}"
        );
        let _r4 = e4.shutdown();
    }

    #[test]
    fn engine_open_catalog_selection_precedence_for_verified_invalid_and_missing_files() {
        let body = b"abcd";
        let cpu_only = vec![compute_dev(
            "CPU",
            "Host",
            "cpu",
            ComputeDeviceType::Cpu,
            None,
        )];
        let open_with = |dir: &TempDir| {
            Engine::open_catalog_for_test(
                managed_config(dir),
                catalog_env(
                    cpu_only.clone(),
                    body,
                    FakeDownloader::default(),
                    Arc::default(),
                    Arc::default(),
                ),
                Arc::new(|_| {}),
            )
        };

        // 1. Corrupt Parakeet + verified Whisper -> Parakeet Invalid, Whisper Verified -> selects Whisper.
        let d1 = TempDir::new().unwrap();
        write(&d1, "models/parakeet-tdt-0.6b-v3-Q8_0.gguf", b"corrupt");
        write(&d1, "models/whisper-large-v3-turbo-Q8_0.gguf", body);
        let e1 = open_with(&d1);
        let st1 = e1.model_status();
        assert_eq!(
            st1.effective_model,
            SpeechModel::WhisperLargeV3Turbo,
            "verified Whisper beats corrupt Parakeet"
        );
        assert_eq!(
            (
                st1.catalog_install_state
                    .get(&SpeechModel::ParakeetTdt06bV3),
                st1.catalog_install_state.get(&SpeechModel::Qwen3Asr17b),
                st1.catalog_install_state
                    .get(&SpeechModel::WhisperLargeV3Turbo),
            ),
            (
                Some(&ModelInstallState::Invalid),
                Some(&ModelInstallState::Missing),
                Some(&ModelInstallState::Verified),
            ),
            "install state map reports Invalid / Missing / Verified accurately"
        );
        assert_eq!(
            st1.speech_models_info().installed,
            vec![SpeechModel::WhisperLargeV3Turbo],
            "verified installs only"
        );
        assert!(st1.is_installed(), "selected verified Whisper is installed");
        let _r1 = e1.shutdown();

        // 2. Verified Qwen + verified Whisper -> Qwen wins in catalog order.
        let d2 = TempDir::new().unwrap();
        write(&d2, "models/Qwen3-ASR-1.7B-Q8_0.gguf", body);
        write(&d2, "models/whisper-large-v3-turbo-Q8_0.gguf", body);
        let e2 = open_with(&d2);
        assert_eq!(
            e2.model_status().effective_model,
            SpeechModel::Qwen3Asr17b,
            "verified Qwen beats Whisper"
        );
        let _r2 = e2.shutdown();
    }

    #[test]
    fn engine_open_catalog_selection_prefers_parakeet_when_all_verified_and_honors_explicit_invalid()
     {
        let body = b"abcd";
        let cpu_only = vec![compute_dev(
            "CPU",
            "Host",
            "cpu",
            ComputeDeviceType::Cpu,
            None,
        )];
        let open_with = |dir: &TempDir| {
            Engine::open_catalog_for_test(
                managed_config(dir),
                catalog_env(
                    cpu_only.clone(),
                    body,
                    FakeDownloader::default(),
                    Arc::default(),
                    Arc::default(),
                ),
                Arc::new(|_| {}),
            )
        };

        // 3. All three verified -> Parakeet wins in catalog order.
        let d3 = TempDir::new().unwrap();
        write(&d3, "models/parakeet-tdt-0.6b-v3-Q8_0.gguf", body);
        write(&d3, "models/Qwen3-ASR-1.7B-Q8_0.gguf", body);
        write(&d3, "models/whisper-large-v3-turbo-Q8_0.gguf", body);
        let e3 = open_with(&d3);
        let st3 = e3.model_status();
        assert_eq!(
            st3.effective_model,
            SpeechModel::ParakeetTdt06bV3,
            "Parakeet wins when all verified"
        );
        assert_eq!(
            st3.speech_models_info().installed,
            SpeechModel::ALL.to_vec(),
            "all three installed"
        );
        let _r3 = e3.shutdown();

        // 4. Explicit preference wins even when invalid/missing while another model is verified.
        let d4 = TempDir::new().unwrap();
        write(
            &d4,
            "settings.json",
            br#"{"speech_model":"qwen3-asr-1.7b"}"#,
        );
        write(&d4, "models/parakeet-tdt-0.6b-v3-Q8_0.gguf", body);
        write(&d4, "models/Qwen3-ASR-1.7B-Q8_0.gguf", b"bad-qwen");
        let e4 = open_with(&d4);
        let st4 = e4.model_status();
        assert_eq!(
            (st4.requested_model, st4.effective_model, st4.is_installed()),
            (
                Some(SpeechModel::Qwen3Asr17b),
                SpeechModel::Qwen3Asr17b,
                false
            ),
            "explicit Qwen wins over verified Parakeet even when Invalid"
        );
        assert_eq!(
            st4.missing_path,
            Some(
                d4.path()
                    .join("models/Qwen3-ASR-1.7B-Q8_0.gguf")
                    .display()
                    .to_string()
            ),
            "invalid selected catalog file reports missing_path"
        );
        let _r4 = e4.shutdown();
    }

    #[test]
    fn engine_config_catalog_mirrors_overrides_only_matching_model_url_and_preserves_digest() {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "settings.json",
            br#"{"speech_model":"parakeet-tdt-0.6b-v3"}"#,
        );
        let body = b"abcd";
        let downloader = FakeDownloader {
            body: body.to_vec(),
            ..FakeDownloader::default()
        };
        let mut mirrors = BTreeMap::new();
        let _prev = mirrors.insert(
            SpeechModel::ParakeetTdt06bV3,
            "https://mirror.example.test/parakeet-Q8_0.gguf".to_string(),
        );
        let (tx, rx) = mpsc::channel();
        let engine = Engine::open_catalog_for_test(
            EngineConfig {
                catalog_mirrors: mirrors,
                ..managed_config(&dir)
            },
            catalog_env(
                vec![compute_dev(
                    "CPU",
                    "Host",
                    "cpu",
                    ComputeDeviceType::Cpu,
                    None,
                )],
                body,
                downloader.clone(),
                Arc::new(Mutex::new(Vec::new())),
                Arc::new(AtomicUsize::new(0)),
            ),
            events(Mutex::new(tx)),
        );

        // Parakeet uses its mirror URL.
        let _s1 = engine.download_model().unwrap();
        let _d1 = until(&rx, |s| s.download.is_none()).unwrap();
        assert_eq!(
            downloader.urls.lock().unwrap().as_slice(),
            ["https://mirror.example.test/parakeet-Q8_0.gguf"],
            "matching model fetched from mirror URL"
        );

        // Switching to unmirrored Whisper uses its pinned Hugging Face catalog URL.
        let _saved = engine
            .set_settings(Settings {
                speech_model: "whisper-large-v3-turbo".to_string(),
                ..engine.settings()
            })
            .unwrap();
        let _sw = until(&rx, |s| {
            s.effective_model == SpeechModel::WhisperLargeV3Turbo
        })
        .unwrap();
        let _s2 = engine.download_model().unwrap();
        let _d2_start = until(&rx, |s| s.download.is_some()).unwrap();
        let _d2 = until(&rx, |s| s.download.is_none()).unwrap();
        assert_eq!(
            downloader.urls.lock().unwrap().as_slice(),
            [
                "https://mirror.example.test/parakeet-Q8_0.gguf",
                SpeechModel::WhisperLargeV3Turbo.spec().url.as_str(),
            ],
            "unmirrored model keeps canonical catalog URL"
        );
        let _rep = engine.shutdown();
    }

    #[test]
    fn set_settings_leaves_local_identity_and_path_authoritative_whether_present_or_missing() {
        for present in [false, true] {
            let dir = TempDir::new().unwrap();
            let local_path = dir.path().join("borrowed-qwen.gguf");
            if present {
                std::fs::write(&local_path, b"borrowed-bytes").unwrap();
            }
            let mut mirrors = BTreeMap::new();
            let _prev = mirrors.insert(
                SpeechModel::Qwen3Asr17b,
                "https://mirror.example.test/ignored.gguf".to_string(),
            );
            let engine = Engine::open(
                EngineConfig {
                    model: ModelSource::Local {
                        model: SpeechModel::Qwen3Asr17b,
                        path: local_path.clone(),
                    },
                    catalog_mirrors: mirrors,
                    ..managed_config(&dir)
                },
                Arc::new(|_| {}),
            );
            let updated = engine
                .set_settings(Settings {
                    speech_model: "parakeet-tdt-0.6b-v3".to_string(),
                    model_folder: dir.path().join("other-models").display().to_string(),
                    ..engine.settings()
                })
                .unwrap();
            assert_eq!(
                updated.speech_model, "parakeet-tdt-0.6b-v3",
                "present={present}: preference persisted"
            );
            let status = engine.model_status();
            let want_missing = (!present).then(|| local_path.display().to_string());
            assert_eq!(
                status,
                ModelStatus {
                    requested_model: Some(SpeechModel::ParakeetTdt06bV3),
                    effective_model: SpeechModel::Qwen3Asr17b,
                    catalog_install_state: unchecked_install_map(),
                    missing_path: want_missing,
                    loaded: false,
                    can_download: false,
                },
                "present={present}: Local stays authoritative for model and path"
            );
            assert_eq!(
                engine.download_model(),
                Err(EngineError::Refused(DictationError::LocalModel)),
                "present={present}: Local never downloads"
            );
            let _rep = engine.shutdown();
        }
    }

    #[test]
    fn model_status_returns_coherent_identity_install_and_residency_from_state_callback() {
        let dir = TempDir::new().unwrap();
        let body = b"abcd";
        write(&dir, "models/parakeet-tdt-0.6b-v3-Q8_0.gguf", body);

        let engine_slot: Arc<std::sync::OnceLock<Engine>> = Arc::new(std::sync::OnceLock::new());
        let seen: CallbackObservations = Arc::default();
        let cb = {
            let slot = Arc::clone(&engine_slot);
            let seen = Arc::clone(&seen);
            Arc::new(move |ev: Event| {
                if let Event::State(snap) = ev
                    && let Some(eng) = slot.get()
                {
                    let st = eng.model_status();
                    seen.lock()
                        .unwrap()
                        .push((snap.requested_model, snap.effective_model, st));
                }
            })
        };
        let downloader = FakeDownloader {
            body: body.to_vec(),
            ..FakeDownloader::default()
        };
        let engine = Engine::open_catalog_for_test(
            managed_config(&dir),
            catalog_env(
                vec![compute_dev(
                    "CPU",
                    "Host",
                    "cpu",
                    ComputeDeviceType::Cpu,
                    None,
                )],
                body,
                downloader,
                Arc::new(Mutex::new(Vec::new())),
                Arc::new(AtomicUsize::new(0)),
            ),
            cb,
        );
        let _set = engine_slot.set(engine.clone());

        // Retarget from verified Parakeet to missing Whisper; callback must see coherent status.
        let _s = engine
            .set_settings(Settings {
                speech_model: "whisper-large-v3-turbo".to_string(),
                ..engine.settings()
            })
            .unwrap();
        let _dl = engine.download_model().unwrap();
        let deadline = Instant::now() + PATIENCE;
        while !engine.model_status().is_installed() {
            assert!(Instant::now() < deadline, "download promoted");
            thread::sleep(Duration::from_millis(5));
        }

        let observed = seen.lock().unwrap().clone();
        assert!(!observed.is_empty(), "State callbacks fired");
        for (req, eff, st) in &observed {
            assert_eq!(
                st.requested_model, *req,
                "coherent requested_model in callback"
            );
            assert_eq!(
                st.effective_model, *eff,
                "coherent effective_model in callback"
            );
            assert!(st.can_download, "catalog can_download in callback");
        }
        let last = observed.last().unwrap();
        assert_eq!(
            last.2
                .catalog_install_state
                .get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&ModelInstallState::Verified),
            "completion callback observes Verified Whisper without I/O"
        );
        assert!(
            last.2.is_installed(),
            "completion callback observes installed"
        );
        let _rep = engine.shutdown();
    }

    fn assert_busy_refuses_switch_and_allows_noop(engine: &Engine, label: &str) {
        let before = engine.settings();
        assert_eq!(
            engine.set_settings(Settings {
                speech_model: "parakeet-tdt-0.6b-v3".to_string(),
                ..before.clone()
            }),
            Err(EngineError::ModelBusy),
            "{label}: changed speech_model refused with ModelBusy"
        );
        assert_eq!(
            engine.settings().speech_model,
            before.speech_model,
            "{label}: settings.json not written on refusal"
        );
        assert!(
            engine.set_settings(before).is_ok(),
            "{label}: unchanged speech_model still permitted"
        );
    }

    #[test]
    fn changed_speech_model_returns_model_busy_during_session_and_segment_work() {
        let d1 = TempDir::new().unwrap();
        let (tx, entered) = FakeTranscriber::default().entering();
        let (tx, decode_gate) = tx.gated();
        let fakes = Fakes::with(tx);
        let (e1, _rx1) = fakes.open(managed_config(&d1));
        e1.load_model().unwrap();
        let _rec = e1.record().unwrap();
        assert_busy_refuses_switch_and_allows_noop(&e1, "Recording");
        let _paused = e1.pause().unwrap();
        entered.recv_timeout(PATIENCE).unwrap();
        assert_busy_refuses_switch_and_allows_noop(&e1, "Paused with running Segment");
        // Discard while Segment is still running -> phase is Ready, obsolete Segment still running!
        let _disc = e1.discard().unwrap();
        assert_eq!(e1.state().phase, Phase::Ready, "discarded to Ready");
        assert_busy_refuses_switch_and_allows_noop(&e1, "obsolete Segment after Discard");
        decode_gate.send(()).unwrap();
        let deadline = Instant::now() + PATIENCE;
        while e1
            .set_settings(Settings {
                speech_model: "parakeet-tdt-0.6b-v3".to_string(),
                ..e1.settings()
            })
            .is_err()
        {
            assert!(Instant::now() < deadline, "obsolete Segment drained");
            thread::sleep(Duration::from_millis(5));
        }
        // Check Paused alone (no pending segment).
        let _rec2 = e1.record().unwrap();
        let _paused2 = e1.pause().unwrap();
        entered.recv_timeout(PATIENCE).unwrap();
        decode_gate.send(()).unwrap();
        let deadline2 = Instant::now() + PATIENCE;
        while e1.state().pending > 0 {
            assert!(Instant::now() < deadline2, "segment finished while paused");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(e1.state().phase, Phase::Paused, "settled in Paused");
        assert_eq!(
            e1.set_settings(Settings {
                speech_model: "qwen3-asr-1.7b".to_string(),
                ..e1.settings()
            }),
            Err(EngineError::ModelBusy),
            "Paused (no pending segment) still returns ModelBusy"
        );
        let _r1 = e1.shutdown();
    }

    #[test]
    fn changed_speech_model_returns_model_busy_during_download_load_warm_and_release() {
        // Active Download.
        let d2 = TempDir::new().unwrap();
        let (mut fakes2, mut c2) = downloading(&d2);
        c2.model_lifecycle = ModelLifecycle::Managed;
        let (dl_gated, dl_gate) = fakes2.downloader.clone().gated();
        fakes2.downloader = dl_gated;
        let (e2, _rx2) = fakes2.open(c2);
        let _dl = e2.download_model().unwrap();
        reaches(&fakes2.downloader.opens, 1);
        assert_busy_refuses_switch_and_allows_noop(&e2, "Download");
        dl_gate.send(()).unwrap();
        let _r2 = e2.shutdown();

        // Active load_model.
        let d3 = TempDir::new().unwrap();
        let (tx3, load_entered, load_gate) = FakeTranscriber::default().gated_load();
        let (e3, _rx3) = Fakes::with(tx3).open(managed_config(&d3));
        let loader = {
            let e = e3.clone();
            thread::spawn(move || e.load_model())
        };
        load_entered.recv_timeout(PATIENCE).unwrap();
        assert_busy_refuses_switch_and_allows_noop(&e3, "active load_model");
        load_gate.send(()).unwrap();
        loader.join().unwrap().unwrap();
        let _r3 = e3.shutdown();

        // Running Warm job in Eager mode.
        let d4 = TempDir::new().unwrap();
        let (tx4, warm_entered, warm_gate) = FakeTranscriber::default().gated_load();
        let (e4, _rx4) = Fakes::with(tx4).open(config(&d4));
        warm_entered.recv_timeout(PATIENCE).unwrap();
        assert_busy_refuses_switch_and_allows_noop(&e4, "running Warm job");
        warm_gate.send(()).unwrap();
        let _r4 = e4.shutdown();

        // Active unload_model release.
        let d5 = TempDir::new().unwrap();
        let (tx5, rel_entered, rel_gate) = FakeTranscriber::default().gated_release();
        let (e5, _rx5) = Fakes::with(tx5).open(managed_config(&d5));
        e5.load_model().unwrap();
        let releaser = {
            let e = e5.clone();
            thread::spawn(move || e.unload_model())
        };
        rel_entered.recv_timeout(PATIENCE).unwrap();
        assert_busy_refuses_switch_and_allows_noop(&e5, "active unload_model release");
        rel_gate.send(()).unwrap();
        assert_eq!(releaser.join().unwrap(), Ok(true), "release finished");
        let _r5 = e5.shutdown();
    }

    #[test]
    fn per_engine_switch_reservation_prevents_overlap_across_save_release_and_retarget() {
        let body = b"abcd";
        let cpu = vec![compute_dev(
            "CPU",
            "Host",
            "cpu",
            ComputeDeviceType::Cpu,
            None,
        )];
        let d1 = TempDir::new().unwrap();
        write(&d1, "models/parakeet-tdt-0.6b-v3-Q8_0.gguf", body);
        write(&d1, "models/whisper-large-v3-turbo-Q8_0.gguf", body);
        let trace: Arc<Mutex<Vec<String>>> = Arc::default();
        let (drop_entered_tx, drop_entered_rx) = mpsc::channel();
        let (drop_gate_tx, drop_gate_rx) = mpsc::channel::<()>();
        let drop_gate_rx = Arc::new(Mutex::new(drop_gate_rx));
        let drop_once = Arc::new(AtomicBool::new(false));
        let trace_load = Arc::clone(&trace);
        let trace_drop = Arc::clone(&trace);

        let env1 = CatalogTestEnv {
            devices: cpu,
            artifact_digests: synthetic_digests(body),
            downloader: Box::new(FakeDownloader::default()),
            on_load: Arc::new(move |path, _| {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                trace_load.lock().unwrap().push(format!("load:{name}"));
                Ok("cpu".to_string())
            }),
            on_drop: Arc::new(move || {
                trace_drop.lock().unwrap().push("drop:begin".to_string());
                if !drop_once.swap(true, Ordering::SeqCst) {
                    let _sent = drop_entered_tx.send(());
                    let _recv = drop_gate_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(2));
                }
                trace_drop.lock().unwrap().push("drop:end".to_string());
            }),
        };
        let e1 = Engine::open_catalog_for_test(managed_config(&d1), env1, Arc::new(|_| {}));
        assert_eq!(
            e1.model_status().effective_model,
            SpeechModel::ParakeetTdt06bV3,
            "starts on Parakeet"
        );
        e1.load_model().unwrap();

        let switcher = {
            let e = e1.clone();
            thread::spawn(move || {
                e.set_settings(Settings {
                    speech_model: "whisper-large-v3-turbo".to_string(),
                    ..e.settings()
                })
            })
        };
        drop_entered_rx.recv_timeout(PATIENCE).unwrap();
        assert!(
            saved(&d1).contains(r#""speech_model":"whisper-large-v3-turbo""#),
            "saved before release"
        );
        assert_eq!(
            e1.record(),
            Err(EngineError::ModelBusy),
            "Record refused during switch"
        );

        let waiter_load = {
            let e = e1.clone();
            thread::spawn(move || e.load_model())
        };
        thread::sleep(Duration::from_millis(30));
        assert_eq!(
            trace.lock().unwrap().as_slice(),
            ["load:parakeet-tdt-0.6b-v3-Q8_0.gguf", "drop:begin"],
            "load_model waited for release"
        );

        drop_gate_tx.send(()).unwrap();
        assert!(switcher.join().unwrap().is_ok(), "switch completed");
        assert_eq!(
            waiter_load.join().unwrap(),
            Ok(()),
            "waiting load completed"
        );
        assert_eq!(
            trace.lock().unwrap().as_slice(),
            [
                "load:parakeet-tdt-0.6b-v3-Q8_0.gguf",
                "drop:begin",
                "drop:end",
                "load:whisper-large-v3-turbo-Q8_0.gguf",
            ],
            "strict save -> release -> retarget -> new load ordering with zero overlap"
        );
        let _r1 = e1.shutdown();
    }

    #[test]
    fn shutdown_quiesces_in_flight_switch_reservation_without_late_replacement() {
        let body = b"abcd";
        let cpu = vec![compute_dev(
            "CPU",
            "Host",
            "cpu",
            ComputeDeviceType::Cpu,
            None,
        )];
        let d2 = TempDir::new().unwrap();
        write(&d2, "models/parakeet-tdt-0.6b-v3-Q8_0.gguf", body);
        write(&d2, "models/whisper-large-v3-turbo-Q8_0.gguf", body);
        let loads2 = Arc::new(AtomicUsize::new(0));
        let (d2_entered_tx, d2_entered_rx) = mpsc::channel();
        let (d2_gate_tx, d2_gate_rx) = mpsc::channel::<()>();
        let d2_gate_rx = Arc::new(Mutex::new(d2_gate_rx));
        let d2_once = Arc::new(AtomicBool::new(false));
        let env2 = CatalogTestEnv {
            devices: cpu,
            artifact_digests: synthetic_digests(body),
            downloader: Box::new(FakeDownloader::default()),
            on_load: {
                let loads2 = Arc::clone(&loads2);
                Arc::new(move |_, _| {
                    let _prev = loads2.fetch_add(1, Ordering::SeqCst);
                    Ok("cpu".to_string())
                })
            },
            on_drop: Arc::new(move || {
                if !d2_once.swap(true, Ordering::SeqCst) {
                    let _sent = d2_entered_tx.send(());
                    let _recv = d2_gate_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(2));
                }
            }),
        };
        let e2 = Engine::open_catalog_for_test(config(&d2), env2, Arc::new(|_| {}));
        let deadline = Instant::now() + PATIENCE;
        while !e2.model_status().loaded {
            assert!(Instant::now() < deadline, "initial Eager warm completed");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(loads2.load(Ordering::SeqCst), 1, "loaded Parakeet once");

        let sw2 = {
            let e = e2.clone();
            thread::spawn(move || {
                e.set_settings(Settings {
                    speech_model: "whisper-large-v3-turbo".to_string(),
                    ..e.settings()
                })
            })
        };
        d2_entered_rx.recv_timeout(PATIENCE).unwrap();
        let (shut_done_tx, shut_done_rx) = mpsc::channel();
        let sh = {
            let e = e2.clone();
            thread::spawn(move || {
                let rep = e.shutdown();
                let _sent = shut_done_tx.send(rep);
            })
        };
        assert!(
            shut_done_rx
                .recv_timeout(Duration::from_millis(50))
                .is_err(),
            "shutdown quiesces waiting for in-flight switch reservation"
        );
        d2_gate_tx.send(()).unwrap();
        let _sw_res = sw2.join().unwrap();
        let rep = shut_done_rx.recv_timeout(PATIENCE).unwrap();
        sh.join().unwrap();
        assert!(rep.first, "shutdown completed cleanly");
        assert!(
            !e2.model_status().loaded,
            "no model resident after shutdown"
        );
        assert_eq!(
            loads2.load(Ordering::SeqCst),
            1,
            "no late Whisper Warm/load after shutdown"
        );
    }

    #[test]
    fn set_settings_persistence_failure_preserves_selection_and_residency() {
        let dir = TempDir::new().unwrap();
        let body = b"abcd";
        write(&dir, "models/parakeet-tdt-0.6b-v3-Q8_0.gguf", body);
        write(&dir, "models/whisper-large-v3-turbo-Q8_0.gguf", body);
        let drops = Arc::new(AtomicUsize::new(0));
        let engine = Engine::open_catalog_for_test(
            managed_config(&dir),
            catalog_env(
                vec![compute_dev(
                    "CPU",
                    "Host",
                    "cpu",
                    ComputeDeviceType::Cpu,
                    None,
                )],
                body,
                FakeDownloader::default(),
                Arc::new(Mutex::new(Vec::new())),
                Arc::clone(&drops),
            ),
            Arc::new(|_| {}),
        );
        engine.load_model().unwrap();
        assert_eq!(
            engine.model_status().effective_model,
            SpeechModel::ParakeetTdt06bV3,
            "Parakeet loaded"
        );
        assert!(engine.model_status().loaded, "resident before failed save");

        std::fs::create_dir_all(dir.path().join("settings.json")).unwrap();
        let err = engine.set_settings(Settings {
            speech_model: "whisper-large-v3-turbo".to_string(),
            ..engine.settings()
        });
        assert!(
            matches!(err, Err(EngineError::Settings(_))),
            "write error returned: {err:?}"
        );
        assert_eq!(
            engine.model_status().effective_model,
            SpeechModel::ParakeetTdt06bV3,
            "selection preserved on write failure"
        );
        assert!(
            engine.model_status().loaded,
            "residency preserved on write failure"
        );
        assert_eq!(
            drops.load(Ordering::SeqCst),
            0,
            "old context never released when persistence failed"
        );
        let _rep = engine.shutdown();
    }

    #[test]
    fn current_target_completion_follows_eager_policy_with_retryable_failure() {
        let body = b"abcd";
        let cpu = vec![compute_dev(
            "CPU",
            "Host",
            "cpu",
            ComputeDeviceType::Cpu,
            None,
        )];
        let d1 = TempDir::new().unwrap();
        write(&d1, "models/parakeet-tdt-0.6b-v3-Q8_0.gguf", body);
        let dl1 = FakeDownloader {
            body: body.to_vec(),
            error: Arc::new(Mutex::new(Some("offline".to_string()))),
            ..FakeDownloader::default()
        };
        let loaded1: LoadedLog = Arc::default();
        let drops1 = Arc::new(AtomicUsize::new(0));
        let (tx1, rx1) = mpsc::channel();
        let e1 = Engine::open_catalog_for_test(
            config(&d1),
            catalog_env(
                cpu,
                body,
                dl1.clone(),
                Arc::clone(&loaded1),
                Arc::clone(&drops1),
            ),
            events(Mutex::new(tx1)),
        );
        let deadline = Instant::now() + PATIENCE;
        while !e1.model_status().loaded {
            assert!(Instant::now() < deadline, "Parakeet warmed at launch");
            thread::sleep(Duration::from_millis(5));
        }

        let _saved = e1
            .set_settings(Settings {
                speech_model: "whisper-large-v3-turbo".to_string(),
                ..e1.settings()
            })
            .unwrap();
        let failed = until(&rx1, |s| s.model_error.is_some()).unwrap();
        assert_eq!(
            (failed.requested_model, failed.effective_model),
            (
                Some(SpeechModel::WhisperLargeV3Turbo),
                SpeechModel::WhisperLargeV3Turbo
            ),
            "committed Whisper selection kept after download failure"
        );
        assert_eq!(drops1.load(Ordering::SeqCst), 1, "old Parakeet released");
        assert!(!e1.model_status().loaded, "new target cold after failure");

        *dl1.error.lock().unwrap() = None;
        let _retry = e1.download_model().unwrap();
        let _done = until(&rx1, |s| s.download.is_none() && s.model_error.is_none()).unwrap();
        let deadline2 = Instant::now() + PATIENCE;
        while !e1.model_status().loaded {
            assert!(Instant::now() < deadline2, "Whisper warmed after promotion");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            loaded1.lock().unwrap().len(),
            2,
            "Parakeet once + Whisper once"
        );
        assert!(
            loaded1.lock().unwrap()[1]
                .0
                .ends_with("whisper-large-v3-turbo-Q8_0.gguf"),
            "second load is Whisper"
        );
        let _r1 = e1.shutdown();
    }

    #[test]
    fn same_model_folder_change_invalidates_verification_and_allows_verified_redownload() {
        let body = b"abcd";
        let cpu = vec![compute_dev(
            "CPU",
            "Host",
            "cpu",
            ComputeDeviceType::Cpu,
            None,
        )];
        let d1 = TempDir::new().unwrap();
        write(&d1, "models/whisper-large-v3-turbo-Q8_0.gguf", body);
        let dl1 = FakeDownloader {
            body: body.to_vec(),
            ..FakeDownloader::default()
        };
        let drops1 = Arc::new(AtomicUsize::new(0));
        let e1 = Engine::open_catalog_for_test(
            config(&d1),
            catalog_env(cpu, body, dl1, Arc::default(), Arc::clone(&drops1)),
            Arc::new(|_| {}),
        );
        let deadline = Instant::now() + PATIENCE;
        while !e1.model_status().loaded {
            assert!(Instant::now() < deadline, "Whisper warmed at launch");
            thread::sleep(Duration::from_millis(5));
        }

        let folder_b = d1.path().join("folder-b");
        std::fs::create_dir_all(&folder_b).unwrap();
        let corrupt_b = folder_b.join("whisper-large-v3-turbo-Q8_0.gguf");
        std::fs::write(&corrupt_b, b"corrupt-bytes").unwrap();
        let _moved = e1
            .set_settings(Settings {
                model_folder: folder_b.display().to_string(),
                ..e1.settings()
            })
            .unwrap();
        assert_eq!(
            drops1.load(Ordering::SeqCst),
            1,
            "idle folder change released old context"
        );
        let st_b = e1.model_status();
        assert!(
            !st_b.loaded && !st_b.is_installed(),
            "cold and unverified in folder B"
        );
        assert_eq!(
            st_b.catalog_install_state
                .get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&ModelInstallState::Invalid),
            "corrupt file in folder B reported as Invalid"
        );
        assert_eq!(
            st_b.missing_path,
            Some(corrupt_b.display().to_string()),
            "missing_path points to folder B"
        );
        assert!(
            matches!(
                e1.load_model(),
                Err(EngineError::Refused(DictationError::ModelMissing(_)))
            ),
            "load_model refuses corrupt file in folder B"
        );
        let _redl = e1.download_model().unwrap();
        let deadline3 = Instant::now() + PATIENCE;
        while !e1.model_status().loaded {
            assert!(
                Instant::now() < deadline3,
                "re-download in folder B promoted and warmed"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            std::fs::read(&corrupt_b).unwrap(),
            body,
            "corrupt file replaced by verified download"
        );
        let _r1 = e1.shutdown();
    }

    #[test]
    fn current_target_completion_follows_managed_policy_staying_cold_until_explicit_load() {
        let body = b"abcd";
        let cpu = vec![compute_dev(
            "CPU",
            "Host",
            "cpu",
            ComputeDeviceType::Cpu,
            None,
        )];
        let d2 = TempDir::new().unwrap();
        write(&d2, "models/parakeet-tdt-0.6b-v3-Q8_0.gguf", body);
        let dl2 = FakeDownloader {
            body: body.to_vec(),
            ..FakeDownloader::default()
        };
        let loaded2: LoadedLog = Arc::default();
        let drops2 = Arc::new(AtomicUsize::new(0));
        let (tx2, rx2) = mpsc::channel();
        let e2 = Engine::open_catalog_for_test(
            managed_config(&d2),
            catalog_env(cpu, body, dl2, Arc::clone(&loaded2), Arc::clone(&drops2)),
            events(Mutex::new(tx2)),
        );
        e2.load_model().unwrap();
        let _sw2 = e2
            .set_settings(Settings {
                speech_model: "whisper-large-v3-turbo".to_string(),
                ..e2.settings()
            })
            .unwrap();
        let _sw2_ev = until(&rx2, |s| {
            s.effective_model == SpeechModel::WhisperLargeV3Turbo
        })
        .unwrap();
        assert_eq!(
            drops2.load(Ordering::SeqCst),
            1,
            "Managed switch released old Parakeet"
        );
        assert!(!e2.model_status().is_installed(), "Whisper missing");
        let _dl_start = e2.download_model().unwrap();
        let _dl_prog = until(&rx2, |s| s.download.is_some()).unwrap();
        let _dl_done = until(&rx2, |s| s.download.is_none()).unwrap();
        let st_cold = e2.model_status();
        assert!(
            st_cold.is_installed() && !st_cold.loaded,
            "Managed download verified and cold"
        );
        assert_eq!(
            loaded2.lock().unwrap().len(),
            1,
            "zero automatic load after Managed download"
        );
        e2.load_model().unwrap();
        assert!(e2.model_status().loaded, "loaded after explicit load_model");
        assert_eq!(loaded2.lock().unwrap().len(), 2, "explicit load ran once");
        let _r2 = e2.shutdown();
    }

    #[test]
    fn catalog_engine_transcribes_eager_and_managed_and_drains_deferred_stale_folder_release() {
        let body = b"abcd";
        let cpu = vec![compute_dev(
            "CPU",
            "Host",
            "cpu",
            ComputeDeviceType::Cpu,
            None,
        )];
        let loud = vec![0.25_f32; 4_000];

        // 1. Eager catalog engine with StreamRecorder: transcribe() + busy folder change drained on job completion.
        let d1 = TempDir::new().unwrap();
        write(&d1, "models/whisper-large-v3-turbo-Q8_0.gguf", body);
        let stream1 = StreamRecorder::new();
        let drops1 = Arc::new(AtomicUsize::new(0));
        let e1 = Engine::open_catalog_for_test(
            EngineConfig {
                recorder: Some(stream1.clone()),
                ..config(&d1)
            },
            catalog_env(
                cpu.clone(),
                body,
                FakeDownloader::default(),
                Arc::default(),
                Arc::clone(&drops1),
            ),
            Arc::new(|_| {}),
        );
        let dl1 = Instant::now() + PATIENCE;
        while !e1.model_status().loaded {
            assert!(Instant::now() < dl1, "eager catalog warmed");
            thread::sleep(Duration::from_millis(5));
        }
        let _rec0 = e1.record().unwrap();
        stream1.push(&loud);
        assert_eq!(
            e1.stop_and_wait(PATIENCE),
            Ok("ok".to_string()),
            "eager SharedRuntime::transcribe succeeded"
        );
        let _rec1 = e1.record().unwrap();
        stream1.push(&loud);
        // Folder change while recording defers stale release until work drains.
        let folder1 = d1.path().join("moved-1");
        std::fs::create_dir_all(&folder1).unwrap();
        let _s1 = e1
            .set_settings(Settings {
                model_folder: folder1.display().to_string(),
                ..e1.settings()
            })
            .unwrap();
        assert_eq!(
            drops1.load(Ordering::SeqCst),
            0,
            "busy folder change retains old context"
        );
        assert!(
            matches!(e1.stop_and_wait(PATIENCE), Err(EngineError::Failed(_))),
            "new unverified folder refuses eager reload and fails the segment"
        );
        let drain1 = Instant::now() + PATIENCE;
        while drops1.load(Ordering::SeqCst) == 0 {
            assert!(
                Instant::now() < drain1,
                "deferred stale release ran after segment drained"
            );
            thread::sleep(Duration::from_millis(5));
        }
        let r1 = e1.shutdown();
        assert!(
            !r1.freed_model,
            "cold catalog engine shutdown freed_model is false"
        );
    }

    #[test]
    fn catalog_engine_managed_transcribes_and_drains_deferred_stale_release_on_discard() {
        let body = b"abcd";
        let cpu = vec![compute_dev(
            "CPU",
            "Host",
            "cpu",
            ComputeDeviceType::Cpu,
            None,
        )];
        let loud = vec![0.25_f32; 4_000];
        let d2 = TempDir::new().unwrap();
        // Qwen is untimed so stop_and_wait exercises Transcript::text on TestLoadedSession::run.
        write(&d2, "models/Qwen3-ASR-1.7B-Q8_0.gguf", body);
        let stream2 = StreamRecorder::new();
        let drops2 = Arc::new(AtomicUsize::new(0));
        let e2 = Engine::open_catalog_for_test(
            EngineConfig {
                recorder: Some(stream2.clone()),
                ..managed_config(&d2)
            },
            catalog_env(
                cpu,
                body,
                FakeDownloader::default(),
                Arc::default(),
                Arc::clone(&drops2),
            ),
            Arc::new(|_| {}),
        );
        e2.load_model().unwrap();
        assert_eq!(
            e2.unload_model(),
            Ok(true),
            "catalog unload_model true when loaded"
        );
        assert_eq!(
            e2.unload_model(),
            Ok(false),
            "catalog unload_model false when cold"
        );
        assert_eq!(drops2.load(Ordering::SeqCst), 1, "unload dropped once");
        e2.load_model().unwrap();

        let _rec2 = e2.record().unwrap();
        stream2.push(&loud);
        assert_eq!(
            e2.stop_and_wait(PATIENCE),
            Ok("ok".to_string()),
            "managed Qwen SharedRuntime::transcribe_loaded returned untimed Transcript::text"
        );
        // Busy folder change while Recording, then Pause: BOTH act(Pause) and the
        // paused segment completion run take_ready_stale_release while still Paused (busy),
        // so the retained context MUST NOT be released until Discard becomes idle.
        let _rec3 = e2.record().unwrap();
        stream2.push(&loud);
        let folder2 = d2.path().join("moved-2");
        std::fs::create_dir_all(&folder2).unwrap();
        let _s2 = e2
            .set_settings(Settings {
                model_folder: folder2.display().to_string(),
                speech_model: "bogus-dropped-folder".to_string(),
                ..e2.settings()
            })
            .unwrap();
        let log_after_dropped = std::fs::read_to_string(d2.path().join("model-log.jsonl")).unwrap();
        assert!(
            log_after_dropped.contains(r#""event":"speech_model""#),
            "folder-change path logged dropped speech_model: {log_after_dropped}"
        );
        let _paused3 = e2.pause().unwrap();
        let wait_pending = Instant::now() + PATIENCE;
        while e2.state().pending > 0 {
            assert!(Instant::now() < wait_pending, "paused segment completed");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            drops2.load(Ordering::SeqCst),
            1,
            "retained old context stays alive while Paused even after act(Pause) and segment completion"
        );
        let _disc = e2.discard().unwrap();
        assert_eq!(
            drops2.load(Ordering::SeqCst),
            2,
            "deferred stale release ran when Discard became idle"
        );
        let r2 = e2.shutdown();
        assert!(!r2.freed_model, "cold after deferred release");
    }

    #[test]
    fn catalog_same_target_preference_dropped_logging_and_same_model_path_switch() {
        let body = b"abcd";
        let cpu = vec![compute_dev(
            "CPU",
            "Host",
            "cpu",
            ComputeDeviceType::Cpu,
            None,
        )];
        let dir = TempDir::new().unwrap();
        write(&dir, "models/whisper-large-v3-turbo-Q8_0.gguf", body);
        let drops = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        let e = Engine::open_catalog_for_test(
            managed_config(&dir),
            catalog_env(
                cpu.clone(),
                body,
                FakeDownloader::default(),
                Arc::default(),
                Arc::clone(&drops),
            ),
            events(Mutex::new(tx)),
        );
        e.load_model().unwrap();

        // Automatic (Whisper) -> explicit Whisper: preference_changed=true, target_changed=false (no unload, no dropped log).
        let _s1 = e
            .set_settings(Settings {
                speech_model: "whisper-large-v3-turbo".to_string(),
                ..e.settings()
            })
            .unwrap();
        let ev1 = until(&rx, |s| {
            s.requested_model == Some(SpeechModel::WhisperLargeV3Turbo)
        })
        .unwrap();
        assert_eq!(
            ev1.effective_model,
            SpeechModel::WhisperLargeV3Turbo,
            "same effective model"
        );
        assert_eq!(
            drops.load(Ordering::SeqCst),
            0,
            "no unload when target unchanged"
        );
        let log1 = std::fs::read_to_string(dir.path().join("model-log.jsonl")).unwrap();
        assert!(
            !log1.contains(r#""event":"speech_model""#),
            "recognized speech_model emits no dropped log"
        );

        // Explicit Whisper -> unknown string -> normalized Automatic with dropped speech_model log.
        let _s2 = e
            .set_settings(Settings {
                speech_model: "unknown-dropped".to_string(),
                ..e.settings()
            })
            .unwrap();
        let ev2 = until(&rx, |s| s.requested_model.is_none()).unwrap();
        assert_eq!(ev2.requested_model, None, "normalized back to Automatic");
        let log2 = std::fs::read_to_string(dir.path().join("model-log.jsonl")).unwrap();
        assert!(
            log2.contains(r#""event":"speech_model""#),
            "unrecognized speech_model logs dropped record"
        );

        // Changing BOTH preference (None -> Some(Whisper)) and model_folder keeps effective_model equal
        // while changing path -> target_changed MUST be true and release old context!
        let alt_w = dir.path().join("alt-whisper");
        std::fs::create_dir_all(&alt_w).unwrap();
        std::fs::write(alt_w.join("whisper-large-v3-turbo-Q8_0.gguf"), body).unwrap();
        let _s3 = e
            .set_settings(Settings {
                speech_model: "whisper-large-v3-turbo".to_string(),
                model_folder: alt_w.display().to_string(),
                ..e.settings()
            })
            .unwrap();
        assert_eq!(
            drops.load(Ordering::SeqCst),
            1,
            "same-model path change during preference switch released old context"
        );
        e.load_model().unwrap();
        let r1 = e.shutdown();
        assert!(
            r1.freed_model,
            "loaded catalog engine shutdown reports freed_model == true"
        );
    }

    #[test]
    fn catalog_stale_download_promotion_and_clean_folder_edit_logging() {
        let body = b"abcd";
        let cpu = vec![compute_dev(
            "CPU",
            "Host",
            "cpu",
            ComputeDeviceType::Cpu,
            None,
        )];
        // Stale download promotion into old folder never marks new folder installed, and clean folder-only edit logs no dropped speech_model.
        let d2 = TempDir::new().unwrap();
        let (dl, dl_gate) = FakeDownloader {
            body: body.to_vec(),
            ..FakeDownloader::default()
        }
        .gated();
        let (tx2, rx2) = mpsc::channel();
        let e2 = Engine::open_catalog_for_test(
            managed_config(&d2),
            catalog_env(cpu, body, dl.clone(), Arc::default(), Arc::default()),
            events(Mutex::new(tx2)),
        );
        let _start_dl = e2.download_model().unwrap();
        reaches(&dl.opens, 1);
        let alt_folder = d2.path().join("alt-models");
        std::fs::create_dir_all(&alt_folder).unwrap();
        let _moved = e2
            .set_settings(Settings {
                model_folder: alt_folder.display().to_string(),
                ..e2.settings()
            })
            .unwrap();
        let log_clean_folder = std::fs::read_to_string(d2.path().join("model-log.jsonl")).unwrap();
        assert!(
            !log_clean_folder.contains(r#""event":"speech_model""#),
            "valid folder-only edit logs no dropped speech_model"
        );
        dl_gate.send(()).unwrap();
        let _done_dl = until(&rx2, |s| s.download.is_none()).unwrap();
        assert!(
            !e2.model_status().is_installed(),
            "stale download promotion into old folder never marks new folder installed"
        );
        let _r2 = e2.shutdown();
    }

    #[test]
    fn concurrent_set_settings_waits_for_switch_and_with_adapters_honors_catalog_mirrors() {
        let body = b"abcd";
        let cpu = vec![compute_dev(
            "CPU",
            "Host",
            "cpu",
            ComputeDeviceType::Cpu,
            None,
        )];
        // Concurrent set_settings waits while another set_settings holds session.switching during drop.
        let d3 = TempDir::new().unwrap();
        write(&d3, "models/parakeet-tdt-0.6b-v3-Q8_0.gguf", body);
        write(&d3, "models/whisper-large-v3-turbo-Q8_0.gguf", body);
        let (enter_tx, enter_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let gate_rx = Arc::new(Mutex::new(gate_rx));
        let once = Arc::new(AtomicBool::new(false));
        let e3 = Engine::open_catalog_for_test(
            managed_config(&d3),
            CatalogTestEnv {
                devices: cpu,
                artifact_digests: synthetic_digests(body),
                downloader: Box::new(FakeDownloader::default()),
                on_load: Arc::new(|_, _| Ok("cpu".to_string())),
                on_drop: Arc::new(move || {
                    if !once.swap(true, Ordering::SeqCst) {
                        let _sent = enter_tx.send(());
                        let _recv = gate_rx.lock().unwrap().recv_timeout(Duration::from_secs(2));
                    }
                }),
            },
            Arc::new(|_| {}),
        );
        e3.load_model().unwrap();
        let t1 = {
            let e = e3.clone();
            thread::spawn(move || {
                e.set_settings(Settings {
                    speech_model: "whisper-large-v3-turbo".to_string(),
                    ..e.settings()
                })
            })
        };
        enter_rx.recv_timeout(PATIENCE).unwrap();
        let t2 = {
            let e = e3.clone();
            thread::spawn(move || {
                e.set_settings(Settings {
                    summaries: false,
                    ..e.settings()
                })
            })
        };
        thread::sleep(Duration::from_millis(25));
        gate_tx.send(()).unwrap();
        assert!(t1.join().unwrap().is_ok(), "first switch finished");
        assert!(
            !t2.join().unwrap().unwrap().summaries,
            "queued second set_settings ran after switch"
        );
        let _r3 = e3.shutdown();

        // Engine::with_adapters with catalog_mirrors applies the mirror URL on initial catalog source.
        let d4 = TempDir::new().unwrap();
        let mut mirrors = BTreeMap::new();
        let _prev = mirrors.insert(
            SpeechModel::WhisperLargeV3Turbo,
            "https://mirror.example.test/with-adapters.gguf".to_string(),
        );
        let fakes = Fakes::with(FakeTranscriber {
            model: Some(d4.path().join("models/whisper-large-v3-turbo-Q8_0.gguf")),
            ..FakeTranscriber::default()
        });
        let (e4, _rx4) = fakes.open(EngineConfig {
            catalog_mirrors: mirrors,
            ..config(&d4)
        });
        reaches(&fakes.downloader.opens, 1);
        assert_eq!(
            fakes.downloader.urls.lock().unwrap().as_slice(),
            ["https://mirror.example.test/with-adapters.gguf"],
            "with_adapters initial_catalog_source honors catalog_mirrors"
        );
        let _r4 = e4.shutdown();
    }

    #[test]
    fn cached_installed_switch_returns_while_replacement_warm_is_held() {
        let body = b"cached-switch-gguf-payload";
        let cpu = vec![compute_dev(
            "CPU",
            "Host",
            "cpu",
            ComputeDeviceType::Cpu,
            None,
        )];
        let dir = TempDir::new().unwrap();
        write(&dir, "models/parakeet-tdt-0.6b-v3-Q8_0.gguf", body);
        write(&dir, "models/whisper-large-v3-turbo-Q8_0.gguf", body);

        let loaded: LoadedLog = Arc::default();
        let drops = Arc::new(AtomicUsize::new(0));
        let load_count = Arc::new(AtomicUsize::new(0));
        let (warm_entered_tx, warm_entered_rx) = mpsc::channel();
        let (warm_gate_tx, warm_gate_rx) = mpsc::channel::<()>();
        let warm_gate_rx = Arc::new(Mutex::new(warm_gate_rx));
        let loaded_for_hook = Arc::clone(&loaded);
        let mut env = catalog_env(
            cpu,
            body,
            FakeDownloader::default(),
            Arc::clone(&loaded),
            Arc::clone(&drops),
        );
        env.artifact_digests = synthetic_digests(body);
        env.on_load = Arc::new(move |path, dev| {
            if load_count.fetch_add(1, Ordering::SeqCst) == 1 {
                let _sent = warm_entered_tx.send(());
                let _released = warm_gate_rx.lock().unwrap().recv_timeout(PATIENCE);
            }
            loaded_for_hook
                .lock()
                .unwrap()
                .push((path.to_path_buf(), dev.and_then(|d| d.device_id.clone())));
            Ok("cpu".to_string())
        });

        let (tx, rx) = mpsc::channel();
        let engine = Engine::open_catalog_for_test(config(&dir), env, events(Mutex::new(tx)));
        let _initial_warm = rx.recv_timeout(PATIENCE).unwrap();
        let initial = engine.model_status();
        assert_eq!(
            (initial.effective_model, initial.loaded),
            (SpeechModel::ParakeetTdt06bV3, true),
            "initial Parakeet warm finished"
        );

        let answered = engine
            .set_settings(Settings {
                speech_model: "whisper-large-v3-turbo".to_string(),
                ..engine.settings()
            })
            .unwrap();
        assert_eq!(answered.speech_model, "whisper-large-v3-turbo");

        warm_entered_rx.recv_timeout(PATIENCE).unwrap();
        let during = engine.model_status();
        assert_eq!(
            (
                during.effective_model,
                during.is_installed(),
                during.loaded,
                drops.load(Ordering::SeqCst),
            ),
            (SpeechModel::WhisperLargeV3Turbo, true, false, 1),
            "cached switch released old context and retargeted while replacement Warm is held"
        );
        assert_eq!(
            engine.set_settings(Settings {
                speech_model: "parakeet-tdt-0.6b-v3".to_string(),
                ..engine.settings()
            }),
            Err(EngineError::ModelBusy),
            "overlapping switch stays refused with ModelBusy while replacement Warm runs"
        );

        warm_gate_tx.send(()).unwrap();
        let _retarget_event = rx.recv_timeout(PATIENCE).unwrap();
        let _warm_done_event = rx.recv_timeout(PATIENCE).unwrap();
        assert!(
            engine.model_status().loaded,
            "replacement loaded after Warm releases"
        );
        let names: Vec<String> = loaded
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "parakeet-tdt-0.6b-v3-Q8_0.gguf",
                "whisper-large-v3-turbo-Q8_0.gguf"
            ],
            "loaded model filenames match switch sequence"
        );
        let _report = engine.shutdown();
    }

    #[test]
    fn catalog_install_state_reports_all_models_mixed_states_and_leaves_missing_folder_absent() {
        let dir = TempDir::new().unwrap();

        // Missing folder: reports Missing for every model in SpeechModel::ALL and stays absent.
        let missing_folder = dir.path().join("never-created");
        let missing_states = catalog_install_state(&missing_folder);
        let keys: Vec<SpeechModel> = missing_states.keys().copied().collect();
        assert_eq!(
            keys,
            SpeechModel::ALL,
            "catalog_install_state reports exactly SpeechModel::ALL"
        );
        for model in SpeechModel::ALL {
            assert_eq!(
                missing_states.get(&model),
                Some(&ModelInstallState::Missing),
                "{model}: missing folder reports Missing"
            );
        }
        assert!(
            !missing_folder.exists(),
            "catalog_install_state must leave a missing folder absent"
        );

        // Mixed folder: corrupt file -> Invalid, non-regular directory -> Invalid, absent -> Missing.
        let mixed = dir.path().join("mixed");
        std::fs::create_dir_all(&mixed).unwrap();
        std::fs::write(
            mixed.join(SpeechModel::ParakeetTdt06bV3.spec().filename),
            b"not-a-valid-gguf",
        )
        .unwrap();
        std::fs::create_dir(mixed.join(SpeechModel::Qwen3Asr17b.spec().filename)).unwrap();
        let states = catalog_install_state(&mixed);
        assert_eq!(
            states.keys().copied().collect::<Vec<_>>(),
            SpeechModel::ALL,
            "mixed folder reports exactly SpeechModel::ALL"
        );
        assert_eq!(
            states.get(&SpeechModel::ParakeetTdt06bV3),
            Some(&ModelInstallState::Invalid),
            "corrupt file reports Invalid"
        );
        assert_eq!(
            states.get(&SpeechModel::Qwen3Asr17b),
            Some(&ModelInstallState::Invalid),
            "non-regular directory at model path reports Invalid"
        );
        assert_eq!(
            states.get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&ModelInstallState::Missing),
            "absent file reports Missing"
        );
    }

    #[test]
    fn download_catalog_model_reservation_error_and_with_urls_and_pinned_byte_rejection() {
        let dir = TempDir::new().unwrap();

        // Regular-file destination folder fails reservation before HTTP can open.
        let blocker = dir.path().join("not-a-folder");
        std::fs::write(&blocker, b"sentinel").unwrap();
        let err =
            download_catalog_model(SpeechModel::WhisperLargeV3Turbo, &blocker, |_| {}).unwrap_err();
        assert!(
            !err.0.is_empty(),
            "download_catalog_model returns a reservation PortError for a regular-file folder"
        );
        assert_eq!(
            std::fs::read(&blocker).unwrap(),
            b"sentinel",
            "regular-file destination remains intact"
        );

        let dl_probe = FakeDownloader {
            body: b"small".to_vec(),
            ..FakeDownloader::default()
        };
        let err_with = download_catalog_model_with(
            SpeechModel::WhisperLargeV3Turbo,
            &blocker,
            None,
            &dl_probe,
            |_| {},
        )
        .unwrap_err();
        assert!(
            !err_with.0.is_empty(),
            "download_catalog_model_with also fails reservation on a regular-file folder"
        );
        assert_eq!(
            dl_probe.opens.load(Ordering::SeqCst),
            0,
            "reservation fails before downloader.open is called"
        );

        // Fake downloader on a real directory observes default pinned URL and mirror URL,
        // and rejects a small body against the pinned catalog byte count.
        let dest = dir.path().join("models");
        let model = SpeechModel::ParakeetTdt06bV3;
        let small = b"too-short";
        let dl_default = FakeDownloader {
            body: small.to_vec(),
            ..FakeDownloader::default()
        };
        let default_err =
            download_catalog_model_with(model, &dest, None, &dl_default, |_| {}).unwrap_err();
        assert_eq!(
            dl_default.urls.lock().unwrap().as_slice(),
            [model.spec().url.as_str()],
            "default download_catalog_model_with opens the pinned catalog URL"
        );
        assert!(
            default_err.0.contains(&format!(
                "stopped after {} of {} bytes",
                small.len(),
                model.spec().bytes
            )),
            "small fake body is rejected against pinned catalog bytes: {default_err}"
        );

        let mirror = "https://mirror.example.test/parakeet-Q8_0.gguf";
        let dl_mirror = FakeDownloader {
            body: small.to_vec(),
            ..FakeDownloader::default()
        };
        let mirror_err =
            download_catalog_model_with(model, &dest, Some(mirror), &dl_mirror, |_| {})
                .unwrap_err();
        assert_eq!(
            dl_mirror.urls.lock().unwrap().as_slice(),
            [mirror],
            "mirror download_catalog_model_with opens the mirror URL"
        );
        assert!(
            mirror_err.0.contains(&format!(
                "stopped after {} of {} bytes",
                small.len(),
                model.spec().bytes
            )),
            "mirror download still enforces pinned catalog bytes: {mirror_err}"
        );
    }

    fn overwrite_preserving_mtime(path: &Path, bytes: &[u8]) {
        let mtime = std::fs::metadata(path).unwrap().modified().unwrap();
        std::fs::write(path, bytes).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    }

    #[test]
    fn catalog_struct_install_state_multi_folder_cache_and_pinned_fallback() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Catalog>();

        let dir = TempDir::new().unwrap();
        let missing_dir = dir.path().join("absent-catalog-dir");
        for (label, cat) in [("new", Catalog::new()), ("default", Catalog::default())] {
            let states = cat.install_state(&missing_dir);
            assert_eq!(
                states.keys().copied().collect::<Vec<_>>(),
                SpeechModel::ALL,
                "Catalog::{label} reports SpeechModel::ALL"
            );
            for model in SpeechModel::ALL {
                assert_eq!(
                    states.get(&model),
                    Some(&ModelInstallState::Missing),
                    "Catalog::{label} reports Missing for {model}"
                );
            }
            assert!(
                !missing_dir.exists(),
                "Catalog::{label} leaves missing folder absent"
            );
        }

        let body = b"standin-whisper-gguf-bytes!!";
        let bad_same_len = b"CORRUPT-whisper-gguf-bytes!!";
        assert_eq!(
            body.len(),
            bad_same_len.len(),
            "same-length stand-in fixture"
        );
        let len = u64::try_from(body.len()).unwrap();
        let sha = format!("{:x}", Sha256::digest(body));
        let mut digests = BTreeMap::new();
        let _prev = digests.insert(SpeechModel::WhisperLargeV3Turbo, (len, sha));
        let catalog = Catalog::with_test_digests(digests.clone());

        let (folder_a, folder_b) = (dir.path().join("folder-a"), dir.path().join("folder-b"));
        std::fs::create_dir_all(&folder_a).unwrap();
        std::fs::create_dir_all(&folder_b).unwrap();
        let whisper_name = SpeechModel::WhisperLargeV3Turbo.spec().filename;
        let parakeet_name = SpeechModel::ParakeetTdt06bV3.spec().filename;
        let (whisper_a, whisper_b) = (folder_a.join(&whisper_name), folder_b.join(&whisper_name));
        std::fs::write(&whisper_a, body).unwrap();
        std::fs::write(&whisper_b, body).unwrap();
        std::fs::write(folder_a.join(&parakeet_name), body).unwrap();

        let state_a = catalog.install_state(&folder_a);
        assert_eq!(
            state_a.get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&ModelInstallState::Verified),
            "overridden Whisper verifies in folder A"
        );
        assert_eq!(
            state_a.get(&SpeechModel::ParakeetTdt06bV3),
            Some(&ModelInstallState::Invalid),
            "omitted Parakeet falls back to pinned spec and rejects small file"
        );
        assert_eq!(
            state_a.get(&SpeechModel::Qwen3Asr17b),
            Some(&ModelInstallState::Missing),
            "omitted absent Qwen reports Missing"
        );
        assert_eq!(
            catalog
                .install_state(&folder_b)
                .get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&ModelInstallState::Verified),
            "overridden Whisper verifies in folder B"
        );

        overwrite_preserving_mtime(&whisper_a, bad_same_len);
        assert_eq!(
            catalog
                .install_state(&folder_a)
                .get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&ModelInstallState::Verified),
            "folder A stayed cached across scanning folder B without cross-folder eviction"
        );
        assert_eq!(
            Catalog::with_test_digests(digests)
                .install_state(&folder_a)
                .get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&ModelInstallState::Invalid),
            "fresh Catalog verifies disk bytes and detects corruption"
        );
    }

    #[test]
    fn catalog_struct_download_model_reservation_and_with_promotion_and_eviction() {
        let dir = TempDir::new().unwrap();
        let blocker = dir.path().join("file-blocker");
        std::fs::write(&blocker, b"file").unwrap();
        let res_err = Catalog::new()
            .download_model(SpeechModel::WhisperLargeV3Turbo, &blocker, |_| {})
            .unwrap_err();
        assert!(
            !res_err.0.is_empty(),
            "Catalog::download_model fails reservation on regular-file destination"
        );

        let body = b"standin-whisper-gguf-bytes!!";
        let bad_same_len = b"CORRUPT-whisper-gguf-bytes!!";
        let len = u64::try_from(body.len()).unwrap();
        let mut digests = BTreeMap::new();
        let _prev = digests.insert(
            SpeechModel::WhisperLargeV3Turbo,
            (len, format!("{:x}", Sha256::digest(body))),
        );
        let catalog = Catalog::with_test_digests(digests);

        let (folder_a, folder_b) = (dir.path().join("folder-a"), dir.path().join("folder-b"));
        std::fs::create_dir_all(&folder_a).unwrap();
        std::fs::create_dir_all(&folder_b).unwrap();
        let whisper_name = SpeechModel::WhisperLargeV3Turbo.spec().filename;
        let (whisper_a, whisper_b) = (folder_a.join(&whisper_name), folder_b.join(&whisper_name));
        std::fs::write(&whisper_a, body).unwrap();
        std::fs::write(&whisper_b, body).unwrap();
        let _seed_a = catalog.install_state(&folder_a);
        let _seed_b = catalog.install_state(&folder_b);

        let dl_ok = FakeDownloader {
            body: body.to_vec(),
            ..FakeDownloader::default()
        };
        let progress = Arc::new(Mutex::new(Vec::new()));
        let progress_cb = Arc::clone(&progress);
        let promoted = catalog
            .download_model_with(
                SpeechModel::WhisperLargeV3Turbo,
                &folder_a,
                Some("https://mirror.example.test/whisper.gguf"),
                &dl_ok,
                move |dl| progress_cb.lock().unwrap().push(dl),
            )
            .unwrap();
        assert_eq!(promoted, whisper_a, "promotion returns target path");
        assert_eq!(
            std::fs::read(&whisper_a).unwrap(),
            body,
            "promoted bytes match"
        );
        assert_eq!(
            dl_ok.urls.lock().unwrap().as_slice(),
            ["https://mirror.example.test/whisper.gguf"],
            "download_model_with used mirror URL"
        );
        assert!(
            progress.lock().unwrap().contains(&Download {
                model: SpeechModel::WhisperLargeV3Turbo,
                received_bytes: len,
                total_bytes: len,
            }),
            "download_model_with reported 100% Download progress"
        );

        overwrite_preserving_mtime(&whisper_a, bad_same_len);
        assert_eq!(
            catalog
                .install_state(&folder_a)
                .get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&ModelInstallState::Invalid),
            "promotion evicted folder A so next install_state cold-verified disk bytes"
        );
        overwrite_preserving_mtime(&whisper_b, bad_same_len);
        assert_eq!(
            catalog
                .install_state(&folder_b)
                .get(&SpeechModel::WhisperLargeV3Turbo),
            Some(&ModelInstallState::Verified),
            "promoting folder A did not evict unrelated folder B"
        );
    }

    #[test]
    fn catalog_struct_download_model_with_failure_cleans_only_own_partial() {
        let dir = TempDir::new().unwrap();
        let body = b"standin-whisper-gguf-bytes!!";
        let bad_same_len = b"CORRUPT-whisper-gguf-bytes!!";
        let len = u64::try_from(body.len()).unwrap();
        let mut digests = BTreeMap::new();
        let _prev = digests.insert(
            SpeechModel::WhisperLargeV3Turbo,
            (len, format!("{:x}", Sha256::digest(body))),
        );
        let catalog = Catalog::with_test_digests(digests);

        let folder = dir.path().join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        let whisper_name = SpeechModel::WhisperLargeV3Turbo.spec().filename;
        let whisper = folder.join(&whisper_name);
        std::fs::write(&whisper, body).unwrap();
        let foreign_name = format!("{whisper_name}.part.other");
        let foreign_partial = folder.join(&foreign_name);
        std::fs::write(&foreign_partial, b"foreign").unwrap();

        let dl_bad = FakeDownloader {
            body: bad_same_len.to_vec(),
            ..FakeDownloader::default()
        };
        let fail_err = catalog
            .download_model_with(
                SpeechModel::WhisperLargeV3Turbo,
                &folder,
                None,
                &dl_bad,
                |_| {},
            )
            .unwrap_err();
        assert!(
            fail_err.0.contains("checksum"),
            "checksum mismatch surfaces: {fail_err}"
        );
        assert_eq!(
            std::fs::read(&whisper).unwrap(),
            body,
            "target untouched on failure"
        );
        assert_eq!(
            std::fs::read(&foreign_partial).unwrap(),
            b"foreign",
            "foreign partial untouched"
        );
        let mut entries: Vec<String> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        let mut expected = vec![whisper_name, foreign_name];
        expected.sort();
        assert_eq!(
            entries, expected,
            "failed download removes only its own partial"
        );
    }

    fn wait_until_engine(timeout: Duration, mut pred: impl FnMut() -> bool) {
        let deadline = Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(Instant::now);
        while !pred() {
            assert!(Instant::now() < deadline, "timed out waiting for condition");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn update_install_blockers_names_recording_paused_transcription_and_cleanup() {
        let dir = TempDir::new().unwrap();
        let (transcriber, decode_entered) = FakeTranscriber::default().entering();
        let (transcriber, decode_gate) = transcriber.gated();
        let (cleaner, clean_entered, clean_gate) = FakeCleaner::default().gated();
        let fakes = Fakes {
            transcriber,
            cleaner,
            ..Fakes::default()
        };
        let (engine, rx) = fakes.open(EngineConfig {
            model_lifecycle: ModelLifecycle::Managed,
            ..config(&dir)
        });
        engine.load_model().unwrap();
        assert!(engine.model_status().loaded, "resident idle model loaded");
        assert!(
            engine.update_install_blockers().is_empty(),
            "resident idle model context is allowed"
        );

        let _rec = engine.record().unwrap();
        assert_eq!(
            engine.update_install_blockers(),
            vec![UpdateBlocker::ActiveRecording],
            "recording reports ActiveRecording without reserving"
        );
        assert_eq!(
            engine.try_begin_update_install().unwrap_err(),
            UpdateInstallError::Busy(vec![UpdateBlocker::ActiveRecording]),
            "busy install leaves recording intact"
        );

        let _paused = engine.pause().unwrap();
        decode_entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            engine.update_install_blockers(),
            vec![UpdateBlocker::PausedSession, UpdateBlocker::Transcription],
            "paused with pending segment reports canonical blockers"
        );

        decode_gate.send(()).unwrap();
        let _settled = until(&rx, |s| s.phase == Phase::Paused && s.pending == 0).unwrap();
        wait_until_engine(PATIENCE, || {
            engine.update_install_blockers() == vec![UpdateBlocker::PausedSession]
        });

        // Obsolete post-Discard Segment still reports Transcription until worker retires.
        let _resumed = engine.resume().unwrap();
        let _paused2 = engine.pause().unwrap();
        decode_entered.recv_timeout(PATIENCE).unwrap();
        let _discarded = engine.discard().unwrap();
        assert_eq!(engine.state().phase, Phase::Ready, "discarded to Ready");
        assert_eq!(
            engine.update_install_blockers(),
            vec![UpdateBlocker::Transcription],
            "obsolete post-Discard Segment still blocks as Transcription"
        );
        decode_gate.send(()).unwrap();
        wait_until_engine(PATIENCE, || engine.update_install_blockers().is_empty());

        // Local-AI Cleanup post-processing reports Transcription.
        let mut s = engine.settings();
        s.cleanup = true;
        s.cleanup_model = "gemma3:4b".to_string();
        let _saved = engine.set_settings(s).unwrap();
        let _rec2 = engine.record().unwrap();
        let _done = engine.stop().unwrap();
        decode_entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            engine.update_install_blockers(),
            vec![UpdateBlocker::Transcription],
            "transcribing reports Transcription"
        );
        decode_gate.send(()).unwrap();
        clean_entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            engine.update_install_blockers(),
            vec![UpdateBlocker::Transcription],
            "post-processing cleanup reports Transcription"
        );
        clean_gate.send(()).unwrap();
        assert_eq!(
            engine.wait(PATIENCE).unwrap(),
            "hello world",
            "dictation finishes after cleanup"
        );
        wait_until_engine(PATIENCE, || engine.update_install_blockers().is_empty());
        let _rep = engine.shutdown();
    }

    #[test]
    fn update_install_blockers_names_download_encode_summary_and_model_lifecycle() {
        // SpeechModelDownload.
        let dl_dir = TempDir::new().unwrap();
        let missing = dl_dir.path().join("missing.gguf");
        let (downloader, dl_entered, dl_gate) = FakeDownloader {
            body: b"abcd".to_vec(),
            ..FakeDownloader::default()
        }
        .gated_with_entry();
        let dl_fakes = Fakes {
            transcriber: FakeTranscriber {
                model: Some(missing),
                ..FakeTranscriber::default()
            },
            downloader,
            source: Some(Source {
                url: "https://example.invalid/m.gguf".to_string(),
                bytes: 4,
                sha256: ABCD.to_string(),
            }),
            ..Fakes::default()
        };
        let (dl_engine, _dl_rx) = dl_fakes.open(EngineConfig {
            model_lifecycle: ModelLifecycle::Managed,
            ..config(&dl_dir)
        });
        let _started = dl_engine.download_model().unwrap();
        dl_entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            dl_engine.update_install_blockers(),
            vec![UpdateBlocker::SpeechModelDownload],
            "active download reports SpeechModelDownload"
        );
        dl_gate.send(()).unwrap();
        wait_until_engine(PATIENCE, || dl_engine.update_install_blockers().is_empty());
        let _dl_rep = dl_engine.shutdown();

        // LibraryAudioEncode + LibraryTitleSummary + real TempDir DataDir flush.
        let lib_dir = TempDir::new().unwrap();
        let (encoder, enc_entered, enc_gate) = FakeEncoder {
            write_to: Some(lib_dir.path().to_path_buf()),
            ..FakeEncoder::default()
        }
        .gated();
        let (summarizer, sum_entered, sum_gate) = FakeSummarizer::gated_with_entry();
        let (lib_engine, _lib_rx) = Fakes {
            encoder,
            summarizer,
            ..Fakes::default()
        }
        .open(EngineConfig {
            model_lifecycle: ModelLifecycle::Managed,
            library: true,
            library_summaries: true,
            summary_model: "gemma3:4b".to_string(),
            ..config(&lib_dir)
        });
        lib_engine.load_model().unwrap();
        let _lib_rec = lib_engine.record().unwrap();
        assert_eq!(
            lib_engine.stop_and_wait(PATIENCE).unwrap(),
            "hello world",
            "library dictation finished"
        );
        enc_entered.recv_timeout(PATIENCE).unwrap();
        sum_entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            lib_engine.update_install_blockers(),
            vec![
                UpdateBlocker::LibraryAudioEncode,
                UpdateBlocker::LibraryTitleSummary,
            ],
            "Encode and Summary report canonical blockers"
        );
        enc_gate.send(()).unwrap();
        wait_until_engine(PATIENCE, || {
            lib_engine.update_install_blockers() == vec![UpdateBlocker::LibraryTitleSummary]
        });
        sum_gate.send(()).unwrap();
        wait_until_engine(PATIENCE, || lib_engine.update_install_blockers().is_empty());
        let lib_permit = lib_engine.try_begin_update_install().unwrap();
        assert!(
            lib_engine.cancel_update_install(&lib_permit),
            "cancel real DataDir permit"
        );
        let _lib_rep = lib_engine.shutdown();
    }

    #[test]
    fn update_install_blockers_names_warm_load_unload_and_settings_switch() {
        let lc_dir = TempDir::new().unwrap();
        let (lc_transcriber, load_entered, load_gate) = FakeTranscriber::default().gated_load();
        let (lc_transcriber, rel_entered, rel_gate) = lc_transcriber.gated_release();
        let (lc_engine, _lc_rx) = Fakes::with(lc_transcriber).open(EngineConfig {
            model_lifecycle: ModelLifecycle::Eager,
            ..config(&lc_dir)
        });
        load_entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            lc_engine.update_install_blockers(),
            vec![UpdateBlocker::SpeechModelLifecycle],
            "Eager Warm reports SpeechModelLifecycle"
        );
        load_gate.send(()).unwrap();
        wait_until_engine(PATIENCE, || lc_engine.update_install_blockers().is_empty());

        let unload_handle = thread::spawn({
            let eng = lc_engine.clone();
            move || eng.unload_model()
        });
        rel_entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            lc_engine.update_install_blockers(),
            vec![UpdateBlocker::SpeechModelLifecycle],
            "explicit unload_model reports SpeechModelLifecycle"
        );
        rel_gate.send(()).unwrap();
        assert_eq!(unload_handle.join().unwrap(), Ok(true), "unload freed");
        assert!(
            lc_engine.update_install_blockers().is_empty(),
            "unload clears"
        );

        let load_handle = thread::spawn({
            let eng = lc_engine.clone();
            move || eng.load_model()
        });
        load_entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            lc_engine.update_install_blockers(),
            vec![UpdateBlocker::SpeechModelLifecycle],
            "explicit load_model reports SpeechModelLifecycle"
        );
        load_gate.send(()).unwrap();
        assert_eq!(load_handle.join().unwrap(), Ok(()), "load succeeded");
        assert!(
            lc_engine.update_install_blockers().is_empty(),
            "load clears"
        );
        let _lc_rep = lc_engine.shutdown();
    }

    #[test]
    fn update_install_blockers_names_settings_catalog_switch() {
        let sw_dir = TempDir::new().unwrap();
        let body = b"catalog-switch-model-bytes";
        let len = u64::try_from(body.len()).unwrap();
        let sha = format!("{:x}", Sha256::digest(body));
        let models_dir = sw_dir.path().join("models");
        std::fs::create_dir_all(&models_dir).unwrap();
        std::fs::write(
            models_dir.join(SpeechModel::WhisperLargeV3Turbo.spec().filename),
            body,
        )
        .unwrap();
        std::fs::write(
            models_dir.join(SpeechModel::ParakeetTdt06bV3.spec().filename),
            body,
        )
        .unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let entered_tx = Mutex::new(entered_tx);
        let release_rx = Mutex::new(release_rx);
        let mut digests = BTreeMap::new();
        let _w = digests.insert(SpeechModel::WhisperLargeV3Turbo, (len, sha.clone()));
        let _p = digests.insert(SpeechModel::ParakeetTdt06bV3, (len, sha));
        let sw_engine = Engine::open_catalog_for_test(
            EngineConfig {
                model: ModelSource::Catalog,
                model_lifecycle: ModelLifecycle::Managed,
                lexicon: LexiconSource::None,
                ..EngineConfig::new(sw_dir.path())
            },
            CatalogTestEnv {
                devices: Vec::new(),
                artifact_digests: digests,
                downloader: Box::new(FakeDownloader::default()),
                on_load: Arc::new(|_, _| Ok("cpu".to_string())),
                on_drop: Arc::new(move || {
                    let _sent = entered_tx.lock().unwrap().send(());
                    let _opened = release_rx.lock().unwrap().recv_timeout(PATIENCE);
                }),
            },
            Arc::new(|_| {}),
        );
        sw_engine.load_model().unwrap();
        let mut next = sw_engine.settings();
        next.speech_model = SpeechModel::WhisperLargeV3Turbo.id().to_string();
        let switch_handle = thread::spawn({
            let eng = sw_engine.clone();
            move || eng.set_settings(next)
        });
        entered_rx.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            sw_engine.update_install_blockers(),
            vec![UpdateBlocker::SpeechModelLifecycle],
            "set_settings catalog switch reports SpeechModelLifecycle"
        );
        release_tx.send(()).unwrap();
        let _saved = switch_handle.join().unwrap().unwrap();
        assert!(
            sw_engine.update_install_blockers().is_empty(),
            "switch blocker clears"
        );
        let _sw_rep = sw_engine.shutdown();
    }

    fn assert_all_regular_work_refused_as_reserved(engine: &Engine) {
        let refused = Err(EngineError::UpdateInstallReserved);
        assert_eq!(engine.record(), refused, "record refused");
        assert_eq!(engine.act(Action::New, ""), refused, "act(New) refused");
        assert_eq!(
            engine.act(Action::Copy, "edited"),
            refused,
            "act(Copy) refused"
        );
        assert_eq!(engine.pause(), refused, "pause refused");
        assert_eq!(engine.resume(), refused, "resume refused");
        assert_eq!(engine.stop(), refused, "stop refused");
        assert_eq!(
            engine.stop_and_wait(PATIENCE),
            Err(EngineError::UpdateInstallReserved),
            "stop_and_wait refused"
        );
        assert_eq!(engine.discard(), refused, "discard refused");
        assert_eq!(engine.retry(), refused, "retry refused");
        assert_eq!(engine.download_model(), refused, "download_model refused");
        assert_eq!(engine.toggle(), refused, "toggle refused");
        assert_eq!(engine.press_pause(), refused, "press_pause refused");
        assert_eq!(
            engine.load_model(),
            Err(EngineError::UpdateInstallReserved),
            "load_model refused"
        );
        assert_eq!(
            engine.unload_model(),
            Err(EngineError::UpdateInstallReserved),
            "unload_model refused"
        );
        let mut mutated = engine.settings();
        mutated.copy_sound = true;
        assert_eq!(
            engine.set_settings(mutated),
            Err(EngineError::UpdateInstallReserved),
            "set_settings refused"
        );
    }

    #[test]
    fn install_reservation_excludes_work_effects_and_preserves_read_only_queries() {
        let dir = TempDir::new().unwrap();
        let fakes = Fakes::default();
        let (engine, rx) = fakes.open(EngineConfig {
            model_lifecycle: ModelLifecycle::Managed,
            library: true,
            ..config(&dir)
        });
        engine.load_model().unwrap();
        let _rec = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "hello world",
            "initial session finished"
        );
        wait_until_engine(PATIENCE, || engine.update_install_blockers().is_empty());
        while rx.try_recv().is_ok() {}

        let starts_before = fakes.recorder.starts.load(Ordering::SeqCst);
        let stops_before = fakes.recorder.stops.load(Ordering::SeqCst);
        let transcript_before = std::fs::read(dir.path().join("segments/transcript.txt")).unwrap();
        let mut initial_settings = engine.settings();
        initial_settings.copy_sound = false;
        let _saved = engine.set_settings(initial_settings).unwrap();
        let settings_before = std::fs::read(dir.path().join("settings.json")).unwrap();
        let state_before = engine.state();

        let permit = engine.try_begin_update_install().unwrap();
        assert_all_regular_work_refused_as_reserved(&engine);

        assert_eq!(
            (
                fakes.recorder.starts.load(Ordering::SeqCst),
                fakes.recorder.stops.load(Ordering::SeqCst),
            ),
            (starts_before, stops_before),
            "no recorder calls during reservation"
        );
        assert_eq!(
            std::fs::read(dir.path().join("segments/transcript.txt")).unwrap(),
            transcript_before,
            "preliminary New did not delete finished transcript"
        );
        assert_eq!(
            std::fs::read(dir.path().join("settings.json")).unwrap(),
            settings_before,
            "refused set_settings did not rewrite settings.json"
        );
        assert!(
            !dir.path().join("menubar-log.jsonl").exists(),
            "refused toggle/press_pause did not write menubar-log.jsonl"
        );
        assert_eq!(
            engine.state(),
            state_before,
            "session state and revision unchanged"
        );
        assert!(
            rx.try_recv().is_err(),
            "no Event::State emitted for refused calls"
        );
        assert_eq!(engine.library().len(), 1, "library() remains readable");
        assert!(
            engine.model_status().loaded,
            "model_status() remains readable"
        );
        assert!(
            engine.update_install_blockers().is_empty(),
            "update_install_blockers() remains readable"
        );

        assert!(
            engine.cancel_update_install(&permit),
            "cancel reopens admission"
        );
        let _rec2 = engine.record().unwrap();
        assert_eq!(
            engine.stop_and_wait(PATIENCE).unwrap(),
            "hello world",
            "recording succeeds after cancel"
        );
        let _rep = engine.shutdown();
    }

    fn open_stale_release_catalog_engine(
        dir: &TempDir,
        stream: Option<StreamRecorder>,
    ) -> (Engine, PathBuf, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let body = b"catalog-stale-release-model-bytes";
        let len = u64::try_from(body.len()).unwrap();
        let sha = format!("{:x}", Sha256::digest(body));
        let whisper_name = SpeechModel::WhisperLargeV3Turbo.spec().filename;
        let orig_folder = dir.path().join("models");
        let next_folder = dir.path().join("models-next");
        std::fs::create_dir_all(&orig_folder).unwrap();
        std::fs::create_dir_all(&next_folder).unwrap();
        std::fs::write(orig_folder.join(&whisper_name), body).unwrap();
        std::fs::write(next_folder.join(&whisper_name), body).unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let entered_tx = Mutex::new(entered_tx);
        let release_rx = Mutex::new(release_rx);
        let mut digests = BTreeMap::new();
        let _prev = digests.insert(SpeechModel::WhisperLargeV3Turbo, (len, sha));
        let catalog_env = CatalogTestEnv {
            devices: Vec::new(),
            artifact_digests: digests,
            downloader: Box::new(FakeDownloader::default()),
            on_load: Arc::new(|_, _| Ok("cpu".to_string())),
            on_drop: Arc::new(move || {
                let _sent = entered_tx.lock().unwrap().send(());
                let _opened = release_rx.lock().unwrap().recv_timeout(PATIENCE);
            }),
        };
        let engine = Engine::open_catalog_for_test(
            EngineConfig {
                model: ModelSource::Catalog,
                model_lifecycle: ModelLifecycle::Managed,
                recorder: stream,
                lexicon: LexiconSource::None,
                ..EngineConfig::new(dir.path())
            },
            catalog_env,
            Arc::new(|_| {}),
        );
        (engine, next_folder, entered_rx, release_tx)
    }

    #[test]
    fn immediate_folder_stale_release_reports_speech_model_lifecycle_until_finished() {
        let dir = TempDir::new().unwrap();
        let (engine, next_folder, drop_entered, drop_release) =
            open_stale_release_catalog_engine(&dir, None);
        engine.load_model().unwrap();
        assert!(
            engine.update_install_blockers().is_empty(),
            "idle resident catalog model is install-ready"
        );
        let mut next = engine.settings();
        next.model_folder = next_folder.display().to_string();
        let set_handle = thread::spawn({
            let eng = engine.clone();
            move || eng.set_settings(next)
        });
        drop_entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            engine.update_install_blockers(),
            vec![UpdateBlocker::SpeechModelLifecycle],
            "set_settings immediate out-of-lock stale release reports SpeechModelLifecycle"
        );
        assert_eq!(
            engine.try_begin_update_install().unwrap_err(),
            UpdateInstallError::Busy(vec![UpdateBlocker::SpeechModelLifecycle]),
            "try_begin_update_install refuses during immediate stale release"
        );
        drop_release.send(()).unwrap();
        let _saved = set_handle.join().unwrap().unwrap();
        assert!(
            engine.update_install_blockers().is_empty(),
            "blocker clears once immediate stale release completes"
        );
        assert!(
            engine.try_begin_update_install().is_ok(),
            "install succeeds after immediate stale release"
        );
        let _rep = engine.shutdown();
    }

    #[test]
    fn worker_take_ready_stale_release_reports_speech_model_lifecycle_until_finished() {
        let dir = TempDir::new().unwrap();
        let stream = StreamRecorder::new();
        let (engine, next_folder, drop_entered, drop_release) =
            open_stale_release_catalog_engine(&dir, Some(stream.clone()));
        engine.load_model().unwrap();
        let _rec = engine.record().unwrap();
        stream.push(&vec![0.5; 16_000]);

        let mut next = engine.settings();
        next.model_folder = next_folder.display().to_string();
        let _saved = engine.set_settings(next).unwrap();
        assert_eq!(
            engine.update_install_blockers(),
            vec![
                UpdateBlocker::ActiveRecording,
                UpdateBlocker::SpeechModelLifecycle,
            ],
            "pending stale release reports SpeechModelLifecycle alongside ActiveRecording"
        );

        let _done = engine.stop().unwrap();
        drop_entered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(
            engine.state().phase,
            Phase::Finished,
            "dictation already finished while worker runs out-of-lock stale release"
        );
        assert_eq!(
            engine.update_install_blockers(),
            vec![UpdateBlocker::SpeechModelLifecycle],
            "Jobs::send_with out-of-lock stale release reports SpeechModelLifecycle"
        );
        assert_eq!(
            engine.try_begin_update_install().unwrap_err(),
            UpdateInstallError::Busy(vec![UpdateBlocker::SpeechModelLifecycle]),
            "try_begin_update_install refuses during Jobs::send_with stale release"
        );
        drop_release.send(()).unwrap();
        wait_until_engine(PATIENCE, || engine.update_install_blockers().is_empty());
        assert!(
            engine.try_begin_update_install().is_ok(),
            "install succeeds after Jobs::send_with stale release finishes"
        );
        let _rep = engine.shutdown();
    }

    #[test]
    fn engine_library_lists_absent_library_during_reservation_without_creating_directory() {
        let dir = TempDir::new().unwrap();
        let (engine, _rx) = Fakes::default().open(EngineConfig {
            model_lifecycle: ModelLifecycle::Managed,
            library: true,
            ..config(&dir)
        });
        assert!(
            !dir.path().join("library").exists(),
            "library dir starts absent"
        );
        let permit = engine.try_begin_update_install().unwrap();
        assert!(
            engine.library().is_empty(),
            "absent library lists empty during reservation"
        );
        assert!(
            !dir.path().join("library").exists(),
            "Engine::library never creates an absent library directory"
        );
        assert!(
            engine.cancel_update_install(&permit),
            "cancel reopens admission"
        );
        let _rep = engine.shutdown();
    }

    /// Mono 8-bit, 1 kHz, 100 frames, of which the start sound keeps 60.
    fn system_sound() -> Vec<u8> {
        let mut bytes = b"FORM\0\0\0\x92AIFFCOMM\0\0\0\x12".to_vec();
        bytes.extend_from_slice(&[0, 1, 0, 0, 0, 100, 0, 8]);
        bytes.extend_from_slice(&[0x40, 0x08, 0xFA, 0, 0, 0, 0, 0, 0, 0]);
        bytes.extend_from_slice(b"SSND\0\0\0\x6C\0\0\0\0\0\0\0\0");
        bytes.extend(0..100);
        bytes
    }

    /// One start sound as the shell plays it, with its `sound` log line.
    fn start_sound(engine: &Engine, source: &str, play: Result<(), &str>) -> Vec<String> {
        let mut played = Vec::new();
        let (outcome, error) = menubar::sound_outcome(engine.start_sound_path(source), |file| {
            played.push(file.to_string());
            play.map_err(str::to_string)
        });
        engine.log_menubar(&menubar::Log::Sound {
            trigger: "start",
            phase: "recording",
            previous: Some("idle"),
            copy_sound: true,
            reason: "start",
            outcome,
            error: error.as_deref(),
        });
        played
    }

    #[test]
    fn the_start_sound_is_cut_once_a_launch_and_reused() {
        let dir = TempDir::new().unwrap();
        write(&dir, "system.aiff", &system_sound());
        let source = dir.path().join("system.aiff");
        let source = source.to_str().unwrap();
        let (engine, _rx) = Fakes::default().open(config(&dir));
        let cut = dir.path().join("start-sound.aiff");
        let played = vec![cut.to_str().unwrap().to_string()];
        assert!(!cut.exists(), "not before the first start sound");
        assert_eq!(start_sound(&engine, source, Ok(())), played);
        let bytes = std::fs::read(&cut).unwrap();
        let want = scriber_core::audio::trim_aiff(&system_sound(), menubar::START_SOUND_DURATION);
        assert_eq!(Ok(bytes), want);
        std::fs::remove_file(source).unwrap();
        write(&dir, "start-sound.aiff", b"kept");
        assert_eq!(start_sound(&engine, source, Ok(())), played);
        assert_eq!(std::fs::read(&cut).unwrap(), b"kept", "not cut again");
        assert!(menubar_log(&dir).iter().all(|l| l["outcome"] == "played"));
    }

    #[test]
    fn a_start_sound_that_fails_is_logged_and_leaves_recording_alone() {
        for (sound, blocked, play, reason, plays) in [
            (None, false, Ok(()), "read: ", 0),
            (
                Some(&b"nope"[..]),
                false,
                Ok(()),
                "cut: not an AIFF file",
                0,
            ),
            (Some(&system_sound()[..]), true, Ok(()), "write: ", 0),
            (
                Some(&system_sound()[..]),
                false,
                Err("no device"),
                "no device",
                1,
            ),
        ] {
            let dir = TempDir::new().unwrap();
            if let Some(bytes) = sound {
                write(&dir, "system.aiff", bytes);
            }
            if blocked {
                std::fs::create_dir(dir.path().join("start-sound.aiff")).unwrap();
            }
            let source = dir.path().join("system.aiff");
            let (engine, _rx) = Fakes::default().open(config(&dir));
            let recording = engine.toggle().unwrap();
            let played = start_sound(&engine, source.to_str().unwrap(), play);
            assert_eq!(played.len(), plays, "{reason}");
            assert_eq!(engine.state().phase, recording.phase, "{reason}");
            assert_eq!(recording.phase, Phase::Recording);
            let line = menubar_log(&dir).pop().unwrap();
            assert_eq!(line["outcome"], "failed", "{reason}");
            assert!(
                line["error"].as_str().unwrap().starts_with(reason),
                "{line}"
            );
        }
    }
}
