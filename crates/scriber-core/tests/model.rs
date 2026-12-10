//! The speech model at launch: its warm-up when it is installed, and its
//! download when it is missing. Against fake ports.

#[expect(dead_code, reason = "these tests need no segment helpers")]
mod common;

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use std::cell::RefCell;
    use std::sync::Mutex;

    use scriber_core::dictation::{
        DOWNLOADING, Dictation, DictationError, ModelLifecycle, download_failed, model_missing,
        work,
    };
    use scriber_core::download::{Source, fetch_to};
    use scriber_core::model::{Action, Download, Phase};
    use scriber_core::ports::Files as _;
    use scriber_core::speech::SpeechModel;
    use scriber_core::store::{MODEL_LOG, model_path_for};
    use serde_json::{Value, json};

    use crate::common::World;

    const PATH: &str = "/models/whisper-large-v3-turbo-Q8_0.gguf";
    const DEFAULT_WHISPER: &str = "models/whisper-large-v3-turbo-Q8_0.gguf";

    /// A failure: its reason, the source, and how to break the world.
    type Case = (&'static str, Source, fn(&World));

    /// A world whose model is missing, with a network serving `blocks`.
    fn missing(blocks: &[&[u8]]) -> World {
        let w = World::default();
        *w.transcriber.missing.borrow_mut() = Some(PATH.to_string());
        *w.downloader.blocks.borrow_mut() = blocks.iter().map(|b| b.to_vec()).collect();
        w
    }

    /// A source that `blocks`, joined, satisfy.
    fn source(blocks: &[&[u8]]) -> Source {
        let body = blocks.concat();
        Source {
            url: "https://example.test/m.bin".to_string(),
            bytes: u64::try_from(body.len()).unwrap(),
            sha256: format!("{:x}", Sha256::digest(&body)),
        }
    }

    /// Launches against `source` and runs the download it queued.
    fn launch_and_download(w: &World, source: Source) -> Dictation {
        let p = w.ports();
        let mut d = Dictation::launch_from(source, &p);
        let job = w.queue.jobs.borrow_mut().remove(0);
        let _snapshot = d.complete(w.run(&job), &p);
        d
    }

    fn file(w: &World, path: &str) -> Option<Vec<u8>> {
        w.files.files.borrow().get(path).cloned()
    }

    /// Every partial file currently stored for `target` (legacy `.part` or
    /// per-invocation `.part.<id>`).
    fn partials_for(w: &World, target: &str) -> Vec<String> {
        let prefix = format!("{target}.part");
        w.files
            .files
            .borrow()
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect()
    }

    /// The model log's lines, parsed.
    fn model_log(w: &World) -> Vec<Value> {
        file(w, MODEL_LOG)
            .map(|bytes| {
                String::from_utf8(bytes)
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn the_pinned_model() {
        let spec = SpeechModel::WhisperLargeV3Turbo.spec();
        assert_eq!(
            (
                spec.url.as_str(),
                spec.bytes,
                spec.sha256.as_str(),
                spec.filename.as_str(),
            ),
            (
                "https://huggingface.co/handy-computer/whisper-large-v3-turbo-gguf/resolve/main/whisper-large-v3-turbo-Q8_0.gguf",
                886_381_728,
                "257aa7ec9121c22c167d5e2c49e3e76b4ba0e6e27ebc13074eba0a80f8190220",
                "whisper-large-v3-turbo-Q8_0.gguf",
            ),
            "url, size, sha256, filename"
        );
        assert_eq!(
            SpeechModel::WhisperLargeV3Turbo.source(),
            Source {
                url: spec.url,
                bytes: spec.bytes,
                sha256: spec.sha256,
            },
            "active Whisper source matches catalog spec"
        );
    }

    fn assert_managed_launch(
        is_missing: bool,
        is_download: bool,
        blocks: &[&[u8]],
        custom: &Source,
    ) {
        let mw = if is_missing {
            missing(blocks)
        } else {
            World::default()
        };
        mw.files.put_segment(0, vec![0; 44]);
        let mp = mw.ports();
        let mut md = if is_download {
            Dictation::launch_managed_from(custom.clone(), &mp)
        } else {
            Dictation::launch_managed_local(&mp)
        };
        assert_eq!(
            md.lifecycle(),
            ModelLifecycle::Managed,
            "missing={is_missing} download={is_download}: managed lifecycle"
        );
        assert_eq!(
            md.snapshot(&mp),
            Dictation::recover(&mp).snapshot(&mp),
            "missing={is_missing} download={is_download}: recovers once like recover"
        );
        assert!(
            mw.queue.jobs.borrow().is_empty(),
            "missing={is_missing} download={is_download}: queues zero startup jobs"
        );
        assert_eq!(
            mw.transcriber.warms.get(),
            0,
            "missing={is_missing} download={is_download}: no startup warm"
        );
        assert_eq!(
            mw.transcriber.loads.get(),
            0,
            "missing={is_missing} download={is_download}: no initializer call"
        );
        assert!(
            mw.downloader.urls.borrow().is_empty(),
            "missing={is_missing} download={is_download}: no startup download"
        );
        if !is_download {
            assert_eq!(
                md.apply(Action::DownloadModel, "", &mp),
                Err(DictationError::LocalModel),
                "missing={is_missing}: local managed has no download source"
            );
        } else if !is_missing {
            assert_eq!(
                md.apply(Action::DownloadModel, "", &mp),
                Err(DictationError::NoDownload),
                "present download managed refuses redundant download"
            );
        } else {
            let s = md.apply(Action::DownloadModel, "", &mp).unwrap();
            assert_eq!(
                s.download,
                Some(Download {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    received_bytes: 0,
                    total_bytes: custom.bytes,
                }),
                "retains actual custom source byte count"
            );
            let dl = mw.queue.jobs.borrow_mut().remove(0);
            let _out = mw.run(&dl);
            assert_eq!(
                *mw.downloader.urls.borrow(),
                std::slice::from_ref(&custom.url),
                "retains actual custom source URL"
            );
        }
    }

    #[test]
    fn launch_queues_the_warm_up_and_otherwise_recovers_like_recover() {
        assert_eq!(
            ModelLifecycle::default(),
            ModelLifecycle::Eager,
            "Eager is the default lifecycle"
        );
        let w = World::default();
        let p = w.ports();
        let d = Dictation::launch(&p);
        assert_eq!(d.lifecycle(), ModelLifecycle::Eager, "eager lifecycle");
        assert_eq!(
            d.snapshot(&p),
            Dictation::recover(&p).snapshot(&p),
            "the same state as recover"
        );
        let jobs: Vec<_> = w.queue.jobs.borrow_mut().drain(..).collect();
        assert_eq!(jobs.len(), 1, "one job: the warm-up");
        let _outcome = w.run(&jobs[0]);
        assert_eq!(w.transcriber.warms.get(), 1, "it loads the model");
        assert!(
            w.transcriber.calls.borrow().is_empty(),
            "and transcribes nothing"
        );
        assert!(w.downloader.urls.borrow().is_empty(), "nothing downloaded");

        let blocks: &[&[u8]] = &[b"managed-bytes"];
        let custom = Source {
            url: "https://mirror.example.test/custom.bin".to_string(),
            ..source(blocks)
        };
        for is_missing in [false, true] {
            for is_download in [false, true] {
                assert_managed_launch(is_missing, is_download, blocks, &custom);
            }
        }
    }

    #[test]
    fn launch_finds_the_last_session_on_disk() {
        let w = World::default();
        let p = w.ports();
        let mut d = Dictation::launch(&p);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let _job = d.pause(&p).unwrap();
        let relaunched = Dictation::launch(&p).snapshot(&p);
        assert_eq!(
            (relaunched.phase, relaunched.segments),
            (Phase::Failed, 1),
            "the unfinished session is offered for Retry"
        );
    }

    #[test]
    fn a_queue_that_refuses_the_warm_up_changes_nothing() {
        let w = World::default();
        w.queue.fail.set(true);
        let p = w.ports();
        assert_eq!(
            Dictation::launch(&p).snapshot(&p),
            Dictation::recover(&p).snapshot(&p),
            "launched all the same"
        );
    }

    #[test]
    fn the_warm_up_outcome_never_touches_a_session_whether_or_not_it_loaded() {
        for error in [None, Some("the model is corrupt".to_string())] {
            let w = World::default();
            *w.transcriber.warm_error.borrow_mut() = error.clone();
            let p = w.ports();
            let mut d = Dictation::launch(&p);
            let warm = w.queue.jobs.borrow_mut().remove(0);
            d.new_session(&p).unwrap();
            d.record(&p).unwrap();
            let _segment = d.pause(&p).unwrap();
            let before = d.snapshot(&p);
            assert_eq!(before.pending, 1, "a segment is pending");
            let after = d.complete(w.run(&warm), &p);
            assert_eq!(
                after, before,
                "{error:?}: nothing changed, not even the revision"
            );
        }
    }

    #[test]
    fn a_missing_model_downloads_the_pinned_model_at_launch() {
        let w = missing(&[]);
        let p = w.ports();
        let spec = SpeechModel::WhisperLargeV3Turbo.spec();
        let d = Dictation::launch(&p);
        let s = d.snapshot(&p);
        assert_eq!(
            (s.model_error, s.download),
            (
                None,
                Some(Download {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    received_bytes: 0,
                    total_bytes: spec.bytes,
                })
            ),
            "downloading, not an error"
        );
        let job = w.queue.jobs.borrow_mut().remove(0);
        let _outcome = w.run(&job);
        assert_eq!(
            *w.downloader.urls.borrow(),
            [spec.url],
            "from the pinned URL"
        );
        assert_eq!(w.transcriber.warms.get(), 0, "not warmed yet");
    }

    #[test]
    fn record_waits_for_the_download() {
        let w = missing(&[]);
        let p = w.ports();
        let mut d = Dictation::launch(&p);
        d.new_session(&p).unwrap();
        assert_eq!(
            d.record(&p),
            Err(DictationError::ModelMissing(DOWNLOADING.to_string())),
            "refused while downloading"
        );
        assert_eq!(
            DOWNLOADING, "The speech model is still downloading.",
            "sentence"
        );
        assert!(
            w.recorder.calls.borrow().is_empty(),
            "the microphone never started"
        );
    }

    #[test]
    fn a_verified_download_is_renamed_into_place_and_warmed() {
        let blocks: &[&[u8]] = &[b"hello", b" ", b"world"];
        let w = missing(blocks);
        w.downloader.interrupt.set(true);
        let p = w.ports();
        let mut d = Dictation::launch_from(source(blocks), &p);
        let before = d.snapshot(&p).revision;
        let job = w.queue.jobs.borrow_mut().remove(0);
        let outcome = w.run(&job);
        assert_eq!(
            file(&w, DEFAULT_WHISPER).as_deref(),
            Some(b"hello world".as_slice()),
            "the model is in place"
        );
        assert!(
            partials_for(&w, DEFAULT_WHISPER).is_empty(),
            "no partial file remains"
        );
        assert_eq!(
            *w.files.reserved.borrow(),
            [format!("{DEFAULT_WHISPER}.part.1")],
            "reserved its own sibling partial"
        );
        assert_eq!(
            outcome.promoted_download(),
            Some((SpeechModel::WhisperLargeV3Turbo, DEFAULT_WHISPER)),
            "outcome exposes promoted catalog model and target"
        );
        *w.transcriber.missing.borrow_mut() = None;
        let s = d.complete(outcome, &p);
        assert_eq!(
            (s.model_error, s.download, s.notice),
            (None, None, None),
            "ready, with no notice"
        );
        assert_eq!(s.revision, before + 1, "a change");
        let warm = w.queue.jobs.borrow_mut().remove(0);
        let warm_outcome = w.run(&warm);
        assert_eq!(
            warm_outcome.promoted_download(),
            None,
            "non-download outcome has no promoted_download"
        );
        assert_eq!(w.transcriber.warms.get(), 1, "then warmed up");
        d.new_session(&p).unwrap();
        assert_eq!(d.record(&p), Ok(()), "and Record works");

        // In managed mode, an explicit verified download installs the file,
        // sets fetch back to Idle, queues no warm and never initializes or
        // evicts residency.
        let mw = missing(blocks);
        let mp = mw.ports();
        let mut md = Dictation::launch_managed_from(source(blocks), &mp);
        assert!(mw.queue.jobs.borrow().is_empty(), "managed launch is cold");
        let _started = md.apply(Action::DownloadModel, "", &mp).unwrap();
        let mjob = mw.queue.jobs.borrow_mut().remove(0);
        let moutcome = mw.run(&mjob);
        assert_eq!(
            file(&mw, DEFAULT_WHISPER).as_deref(),
            Some(b"hello world".as_slice()),
            "managed model is renamed into place"
        );
        assert!(
            partials_for(&mw, DEFAULT_WHISPER).is_empty(),
            "no managed partial file remains"
        );
        *mw.transcriber.missing.borrow_mut() = None;
        let ms = md.complete(moutcome, &mp);
        assert_eq!(
            (ms.model_error, ms.download, ms.notice),
            (None, None, None),
            "managed download returns to Idle cleanly"
        );
        assert!(
            mw.queue.jobs.borrow().is_empty(),
            "managed downloaded queues zero warm jobs"
        );
        assert_eq!(mw.transcriber.warms.get(), 0, "no warm in managed mode");
        assert_eq!(
            mw.transcriber.loads.get(),
            0,
            "no initializer in managed mode"
        );
        assert!(
            !mw.transcriber.loaded.get(),
            "model stays cold after managed download"
        );

        // If a context is already resident when a managed download finishes,
        // completion does not evict it.
        let mw2 = missing(blocks);
        mw2.transcriber.loaded.set(true);
        let mp2 = mw2.ports();
        let mut md2 = Dictation::launch_managed_from(source(blocks), &mp2);
        let _started2 = md2.apply(Action::DownloadModel, "", &mp2).unwrap();
        let mjob2 = mw2.queue.jobs.borrow_mut().remove(0);
        let moutcome2 = mw2.run(&mjob2);
        *mw2.transcriber.missing.borrow_mut() = None;
        let _ms2 = md2.complete(moutcome2, &mp2);
        assert!(
            mw2.transcriber.loaded.get(),
            "managed download completion does not evict an already-resident context"
        );
        assert!(
            mw2.queue.jobs.borrow().is_empty(),
            "still no warm job queued"
        );
    }

    #[test]
    fn progress_is_reported_once_per_whole_percent() {
        let body = [b'x'; 300];
        let blocks: Vec<&[u8]> = body.chunks(1).collect();
        let w = missing(&blocks);
        let _d = launch_and_download(&w, source(&blocks));
        let want: Vec<u64> = (1..=100).map(|n| n * 3).collect();
        assert_eq!(*w.progress.borrow(), want, "every third byte is a percent");
    }

    #[test]
    fn progress_moves_the_snapshot_only_while_downloading() {
        let w = missing(&[]);
        let p = w.ports();
        let mut d = Dictation::launch_from(source(&[b"abcd"]), &p);
        let before = d.snapshot(&p).revision;
        let s = d.progress(2, &p);
        assert_eq!(
            (s.download, s.revision),
            (
                Some(Download {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    received_bytes: 2,
                    total_bytes: 4,
                }),
                before + 1
            ),
            "moved"
        );
        let job = w.queue.jobs.borrow_mut().remove(0);
        let failed = d.complete(w.run(&job), &p);
        let late = d.progress(3, &p);
        assert_eq!(late, failed, "ignored once the download is over");
    }

    #[test]
    fn a_failed_download_leaves_no_partial_file_and_offers_a_retry() {
        let hello: &[&[u8]] = &[b"hello", b" ", b"world"];
        let other = Source {
            sha256: "0".repeat(64),
            ..source(hello)
        };
        let longer = Source {
            bytes: 12,
            ..source(hello)
        };
        let shorter = Source {
            bytes: 10,
            ..source(hello)
        };
        let cases: [Case; 9] = [
            ("http status 404", source(hello), |w| {
                *w.downloader.refuse.borrow_mut() = Some("http status 404".to_string());
            }),
            ("the connection was reset", source(hello), |w| {
                *w.downloader.error.borrow_mut() = Some("the connection was reset".to_string());
            }),
            ("it stopped after 11 of 12 bytes", longer, |_| {}),
            ("it is larger than expected", shorter, |_| {}),
            ("its checksum does not match", other, |_| {}),
            ("disk full", source(hello), |w| {
                w.files.fail_append.set(true);
            }),
            ("disk full", source(hello), |w| {
                w.files.fail_reserve.set(true);
            }),
            (
                "could not reserve a temporary download file",
                source(hello),
                |w| w.files.reserve_collisions.set(usize::MAX),
            ),
            ("read-only volume", source(hello), |w| {
                w.files.fail_rename.set(true);
            }),
        ];
        for (reason, src, setup) in cases {
            let w = missing(hello);
            setup(&w);
            let p = w.ports();
            let d = launch_and_download(&w, src);
            let s = d.snapshot(&p);
            let want = download_failed(reason);
            assert_eq!(
                (s.model_error.as_deref(), s.download),
                (Some(want.as_str()), None),
                "{reason}"
            );
            assert!(
                partials_for(&w, DEFAULT_WHISPER).is_empty(),
                "{reason}: no partial file"
            );
            assert_eq!(file(&w, DEFAULT_WHISPER), None, "{reason}: no model");
        }
        assert_eq!(
            download_failed("x"),
            "Could not download the speech model: x.",
            "sentence"
        );
    }

    #[test]
    fn retry_downloads_again_after_a_failure_and_record_says_why_until_then() {
        let hello: &[&[u8]] = &[b"hello world"];
        let w = missing(hello);
        *w.downloader.error.borrow_mut() = Some("offline".to_string());
        let p = w.ports();
        let mut d = launch_and_download(&w, source(hello));
        d.new_session(&p).unwrap();
        assert_eq!(
            d.record(&p),
            Err(DictationError::ModelMissing(download_failed("offline"))),
            "record says why"
        );
        *w.downloader.error.borrow_mut() = None;
        let s = d.apply(Action::DownloadModel, "", &p).unwrap();
        assert_eq!(
            (s.model_error, s.download.map(|got| got.received_bytes)),
            (None, Some(0)),
            "downloading again"
        );
        assert_eq!(
            d.apply(Action::DownloadModel, "", &p),
            Err(DictationError::NoDownload),
            "not twice at once"
        );
        let job = w.queue.jobs.borrow_mut().remove(0);
        let outcome = w.run(&job);
        assert_eq!(
            file(&w, DEFAULT_WHISPER).as_deref(),
            Some(b"hello world".as_slice()),
            "in place"
        );
        assert_eq!(
            *w.files.reserved.borrow(),
            [
                format!("{DEFAULT_WHISPER}.part.1"),
                format!("{DEFAULT_WHISPER}.part.2"),
            ],
            "retry obtains its own fresh reservation"
        );
        assert!(
            partials_for(&w, DEFAULT_WHISPER).is_empty(),
            "no partial remains after retry succeeds"
        );
        let done = d.complete(outcome.clone(), &p);
        assert_eq!(done.download, None, "done");
        assert_eq!(d.complete(outcome, &p), done, "a second outcome is ignored");
    }

    #[test]
    fn download_is_refused_while_the_model_is_installed() {
        let w = World::default();
        let p = w.ports();
        let mut d = Dictation::launch(&p);
        let before = d.snapshot(&p);
        let e = d.apply(Action::DownloadModel, "", &p).unwrap_err();
        assert_eq!(e, DictationError::NoDownload, "refused");
        assert_eq!(
            e.to_string(),
            "The speech model is already installed or downloading.",
            "sentence"
        );
        assert_eq!(d.snapshot(&p), before, "nothing changed");
        assert_eq!(
            Action::DownloadModel.to_string(),
            "download the speech model",
            "name"
        );
        assert_eq!(Action::UndoLearn.to_string(), "undo learning", "undo name");
        assert_eq!(Action::Accept.to_string(), "accept", "accept name");
    }

    #[test]
    fn a_queue_that_refuses_the_download_fails_it_at_once() {
        let w = missing(&[]);
        w.queue.fail.set(true);
        let p = w.ports();
        let s = Dictation::launch(&p).snapshot(&p);
        assert_eq!(
            s.model_error,
            Some(download_failed(
                "it could not be queued: the worker stopped"
            )),
            "offered again"
        );
    }

    #[test]
    fn a_missing_model_that_is_not_downloading_says_where_it_belongs() {
        let w = missing(&[]);
        let p = w.ports();
        let d = Dictation::recover(&p);
        assert_eq!(
            d.snapshot(&p).model_error,
            Some(model_missing(PATH)),
            "the model-missing state, not a crash"
        );
    }

    #[test]
    fn work_reports_each_progress_snapshot_then_the_outcome() {
        let body = [b'x'; 200];
        let blocks: Vec<&[u8]> = body.chunks(50).collect();
        let w = missing(&blocks);
        let p = w.ports();
        let shared = Mutex::new(Dictation::launch_from(source(&blocks), &p));
        let job = w.queue.jobs.borrow_mut().remove(0);
        let reports = RefCell::new(Vec::new());
        work(&shared, &job, &p, &|s| reports.borrow_mut().push(s));
        let received: Vec<_> = reports
            .borrow()
            .iter()
            .map(|s| s.download.map(|d| d.received_bytes))
            .collect();
        assert_eq!(
            received,
            [Some(50), Some(100), Some(150), Some(200), None],
            "each quarter, then done"
        );
        assert_eq!(
            reports.borrow().last(),
            Some(&shared.lock().unwrap().snapshot(&p)),
            "the last report is the session as it stands"
        );
    }

    #[test]
    fn launch_local_with_the_model_installed_queues_only_the_warm_up() {
        let w = World::default();
        let p = w.ports();
        let d = Dictation::launch_local(&p);
        assert_eq!(
            d.snapshot(&p),
            Dictation::recover(&p).snapshot(&p),
            "the same state as recover"
        );
        let jobs: Vec<_> = w.queue.jobs.borrow_mut().drain(..).collect();
        assert_eq!(jobs.len(), 1, "one job: the warm-up");
        let _outcome = w.run(&jobs[0]);
        assert_eq!(w.transcriber.warms.get(), 1, "it loads the model");
        assert!(w.downloader.urls.borrow().is_empty(), "nothing downloaded");
    }

    #[test]
    fn launch_local_refuses_a_download_as_local_even_when_installed() {
        let w = World::default();
        let p = w.ports();
        let mut d = Dictation::launch_local(&p);
        assert_eq!(
            d.apply(Action::DownloadModel, "", &p),
            Err(DictationError::LocalModel),
            "local, not NoDownload"
        );
    }

    #[test]
    fn launch_local_with_the_model_missing_queues_nothing() {
        let w = missing(&[]);
        let p = w.ports();
        let mut d = Dictation::launch_local(&p);
        assert!(w.queue.jobs.borrow().is_empty(), "no job queued");
        let s = d.snapshot(&p);
        assert_eq!(
            (s.model_error, s.download),
            (Some(model_missing(PATH)), None),
            "says where the model belongs, and does not download it"
        );
        assert_eq!(
            d.apply(Action::DownloadModel, "", &p),
            Err(DictationError::LocalModel),
            "refused"
        );
        assert!(w.queue.jobs.borrow().is_empty(), "still no job");
    }

    #[test]
    fn a_recovered_session_has_no_download_source() {
        let w = missing(&[]);
        let p = w.ports();
        assert_eq!(
            Dictation::recover(&p).apply(Action::DownloadModel, "", &p),
            Err(DictationError::LocalModel),
            "refused"
        );
    }

    #[test]
    fn the_local_model_sentence() {
        assert_eq!(
            DictationError::LocalModel.to_string(),
            "The speech model is a local file, so there is nothing to download.",
            "sentence"
        );
    }

    #[test]
    fn a_configured_model_folder_receives_the_download() {
        let blocks: &[&[u8]] = &[b"hello", b" ", b"world"];
        let body = blocks.concat();
        let w = missing(blocks);
        w.files
            .write("settings.json", br#"{"model_folder":"/x/models"}"#)
            .unwrap();
        let _d = launch_and_download(&w, source(blocks));
        assert_eq!(
            file(&w, "/x/models/whisper-large-v3-turbo-Q8_0.gguf").as_deref(),
            Some(body.as_slice()),
            "the model is in the configured folder"
        );
        assert!(
            partials_for(&w, "/x/models/whisper-large-v3-turbo-Q8_0.gguf").is_empty(),
            "no partial file in the configured folder"
        );
        assert_eq!(
            file(&w, DEFAULT_WHISPER),
            None,
            "the default model is untouched"
        );
        assert!(
            partials_for(&w, DEFAULT_WHISPER).is_empty(),
            "the default partial files are untouched"
        );
    }

    #[test]
    fn a_successful_download_never_touches_another_writers_or_stale_partial_at_the_model_path() {
        let blocks: &[&[u8]] = &[b"hello world"];
        let body = blocks.concat();
        let w = missing(blocks);
        let stale_part = format!("{DEFAULT_WHISPER}.part");
        let colliding = format!("{DEFAULT_WHISPER}.part.1");
        w.files.write(&stale_part, b"legacy-stale").unwrap();
        w.files.write(&colliding, b"other-writer").unwrap();
        let _d = launch_and_download(&w, source(blocks));
        assert_eq!(
            file(&w, DEFAULT_WHISPER).as_deref(),
            Some(body.as_slice()),
            "the model is in place"
        );
        assert_eq!(
            file(&w, &stale_part).as_deref(),
            Some(b"legacy-stale".as_slice()),
            "legacy .part is never touched"
        );
        assert_eq!(
            file(&w, &colliding).as_deref(),
            Some(b"other-writer".as_slice()),
            "colliding writer's partial is never modified or deleted"
        );
        assert_eq!(
            *w.files.reserved.borrow(),
            [format!("{DEFAULT_WHISPER}.part.2")],
            "skipped colliding partial and reserved its own sibling"
        );
        assert_eq!(
            file(&w, &format!("{DEFAULT_WHISPER}.part.2")),
            None,
            "own reserved partial was renamed into place"
        );
    }

    #[test]
    fn a_successful_download_never_touches_colliding_partial_in_a_configured_folder() {
        let blocks: &[&[u8]] = &[b"hello world"];
        let body = blocks.concat();
        let w = missing(blocks);
        let target = "/x/models/whisper-large-v3-turbo-Q8_0.gguf";
        let colliding = format!("{target}.part.1");
        w.files
            .write("settings.json", br#"{"model_folder":"/x/models"}"#)
            .unwrap();
        w.files.write(&colliding, b"other-writer").unwrap();
        let _d = launch_and_download(&w, source(blocks));
        assert_eq!(
            file(&w, target).as_deref(),
            Some(body.as_slice()),
            "the model is in the configured folder"
        );
        assert_eq!(
            file(&w, &colliding).as_deref(),
            Some(b"other-writer".as_slice()),
            "colliding partial in configured folder is untouched"
        );
        assert_eq!(
            *w.files.reserved.borrow(),
            [format!("{target}.part.2")],
            "reserved a distinct sibling in the configured folder"
        );
        assert_eq!(
            file(&w, &format!("{target}.part.2")),
            None,
            "own reserved partial was renamed away"
        );
    }

    #[test]
    fn a_failed_download_in_a_configured_folder_touches_nothing() {
        let blocks: &[&[u8]] = &[b"hello world"];
        let w = missing(blocks);
        let target = "/x/models/whisper-large-v3-turbo-Q8_0.gguf";
        let other_partial = format!("{target}.part.1");
        w.files
            .write("settings.json", br#"{"model_folder":"/x/models"}"#)
            .unwrap();
        w.files.write(&other_partial, b"other-writer").unwrap();
        w.files.fail_reserve.set(true);
        let _d = launch_and_download(&w, source(blocks));
        assert_eq!(file(&w, target), None, "no final model created");
        assert_eq!(
            file(&w, &other_partial).as_deref(),
            Some(b"other-writer".as_slice()),
            "other writer's partial is untouched when reservation fails"
        );
        assert_eq!(file(&w, DEFAULT_WHISPER), None, "default model untouched");
        assert!(
            partials_for(&w, DEFAULT_WHISPER).is_empty(),
            "no default partials"
        );
        assert_eq!(
            model_log(&w),
            vec![
                json!({
                    "event": "launch",
                    "model": "whisper-large-v3-turbo",
                    "configured": "/x/models",
                    "target": target,
                    "partial": null,
                    "outcome": "download"
                }),
                json!({
                    "event": "download",
                    "model": "whisper-large-v3-turbo",
                    "configured": "/x/models",
                    "target": target,
                    "partial": null,
                    "outcome": "failed",
                    "error": "disk full"
                }),
            ],
            "reservation failure logs partial: null on both launch and download"
        );
    }

    #[test]
    fn the_model_log_records_a_successful_download_of_the_default() {
        let blocks: &[&[u8]] = &[b"hello world"];
        let w = missing(blocks);
        let _d = launch_and_download(&w, source(blocks));
        assert_eq!(
            model_log(&w),
            vec![
                json!({
                    "event": "launch",
                    "model": "whisper-large-v3-turbo",
                    "configured": "",
                    "target": DEFAULT_WHISPER,
                    "partial": null,
                    "outcome": "download"
                }),
                json!({
                    "event": "download",
                    "model": "whisper-large-v3-turbo",
                    "configured": "",
                    "target": DEFAULT_WHISPER,
                    "partial": format!("{DEFAULT_WHISPER}.part.1"),
                    "outcome": "downloaded",
                    "error": null
                }),
            ],
            "both lines, exactly"
        );
    }

    #[test]
    fn the_model_log_records_a_failed_checksum() {
        let blocks: &[&[u8]] = &[b"hello world"];
        let other = Source {
            sha256: "0".repeat(64),
            ..source(blocks)
        };
        let w = missing(blocks);
        let _d = launch_and_download(&w, other);
        assert_eq!(
            model_log(&w),
            vec![
                json!({
                    "event": "launch",
                    "model": "whisper-large-v3-turbo",
                    "configured": "",
                    "target": DEFAULT_WHISPER,
                    "partial": null,
                    "outcome": "download"
                }),
                json!({
                    "event": "download",
                    "model": "whisper-large-v3-turbo",
                    "configured": "",
                    "target": DEFAULT_WHISPER,
                    "partial": format!("{DEFAULT_WHISPER}.part.1"),
                    "outcome": "failed",
                    "error": "its checksum does not match"
                }),
            ],
            "both lines, exactly"
        );
    }

    #[test]
    fn the_model_log_records_null_partial_when_collision_limit_is_exhausted() {
        let blocks: &[&[u8]] = &[b"hello world"];
        let w = missing(blocks);
        w.files.reserve_collisions.set(usize::MAX);
        let _d = launch_and_download(&w, source(blocks));
        assert_eq!(
            model_log(&w),
            vec![
                json!({
                    "event": "launch",
                    "model": "whisper-large-v3-turbo",
                    "configured": "",
                    "target": DEFAULT_WHISPER,
                    "partial": null,
                    "outcome": "download"
                }),
                json!({
                    "event": "download",
                    "model": "whisper-large-v3-turbo",
                    "configured": "",
                    "target": DEFAULT_WHISPER,
                    "partial": null,
                    "outcome": "failed",
                    "error": "could not reserve a temporary download file"
                }),
            ],
            "exhausted reservation collisions report partial: null"
        );
    }

    #[test]
    fn the_model_log_records_a_configured_folder() {
        let blocks: &[&[u8]] = &[b"hello world"];
        let w = missing(blocks);
        w.files
            .write("settings.json", br#"{"model_folder":"/x/models"}"#)
            .unwrap();
        let _d = launch_and_download(&w, source(blocks));
        let lines = model_log(&w);
        let target = "/x/models/whisper-large-v3-turbo-Q8_0.gguf";
        assert_eq!(
            lines,
            vec![
                json!({
                    "event": "launch",
                    "model": "whisper-large-v3-turbo",
                    "configured": "/x/models",
                    "target": target,
                    "partial": null,
                    "outcome": "download"
                }),
                json!({
                    "event": "download",
                    "model": "whisper-large-v3-turbo",
                    "configured": "/x/models",
                    "target": target,
                    "partial": format!("{target}.part.1"),
                    "outcome": "downloaded",
                    "error": null
                }),
            ],
            "launch has null partial; download logs the reserved shared-folder partial"
        );
    }

    #[test]
    fn the_model_log_records_an_already_installed_model() {
        let w = World::default();
        w.transcriber.model.set(SpeechModel::ParakeetTdt06bV3);
        let p = w.ports();
        let _d = Dictation::launch(&p);
        assert_eq!(
            model_log(&w),
            vec![json!({
                "event": "launch",
                "model": "parakeet-tdt-0.6b-v3",
                "configured": "",
                "target": "models/parakeet-tdt-0.6b-v3-Q8_0.gguf",
                "partial": null,
                "outcome": "already_installed"
            })],
            "one line, no owned partial, and no download"
        );
    }

    #[test]
    fn fetch_to_promotes_verified_bytes_to_explicit_targets_independently() {
        let w = World::default();
        let legacy_bin = "models/ggml-large-v3-turbo.bin";
        w.files.write(legacy_bin, b"legacy-bin").unwrap();

        let parakeet_target = model_path_for(&w.files, SpeechModel::ParakeetTdt06bV3);
        let competing_part = format!("{parakeet_target}.part.1");
        w.files.write(&competing_part, b"other-writer").unwrap();

        let parakeet_blocks: &[&[u8]] = &[b"para", b"keet"];
        *w.downloader.blocks.borrow_mut() = parakeet_blocks.iter().map(|b| b.to_vec()).collect();
        let parakeet_src = Source {
            url: "https://mirror.example.test/parakeet.gguf".to_string(),
            ..source(parakeet_blocks)
        };
        let seen = RefCell::new(Vec::new());
        assert_eq!(
            fetch_to(
                &parakeet_target,
                &parakeet_src,
                &w.files,
                &w.downloader,
                &|b| {
                    seen.borrow_mut().push(b);
                }
            ),
            Ok(()),
            "verified Parakeet target promoted"
        );
        assert_eq!(
            file(&w, &parakeet_target).as_deref(),
            Some(b"parakeet".as_slice()),
            "Parakeet target has exact promoted bytes"
        );
        assert_eq!(
            file(&w, &competing_part).as_deref(),
            Some(b"other-writer".as_slice()),
            "competing writer's partial is untouched"
        );
        assert_eq!(
            file(&w, &format!("{parakeet_target}.part.2")),
            None,
            "own reserved Parakeet partial was promoted away"
        );
        assert_eq!(
            file(&w, legacy_bin).as_deref(),
            Some(b"legacy-bin".as_slice()),
            "legacy model untouched"
        );
        assert_eq!(
            *w.downloader.urls.borrow(),
            ["https://mirror.example.test/parakeet.gguf"],
            "mirror URL used"
        );

        // A second distinct target downloads independently without disturbing the first.
        let qwen_target = model_path_for(&w.files, SpeechModel::Qwen3Asr17b);
        let qwen_blocks: &[&[u8]] = &[b"qwen", b"-asr"];
        *w.downloader.blocks.borrow_mut() = qwen_blocks.iter().map(|b| b.to_vec()).collect();
        let qwen_src = Source {
            url: "https://mirror.example.test/qwen.gguf".to_string(),
            ..source(qwen_blocks)
        };
        assert_eq!(
            fetch_to(&qwen_target, &qwen_src, &w.files, &w.downloader, &|_| {}),
            Ok(()),
            "second distinct target promoted"
        );
        assert_eq!(
            file(&w, &qwen_target).as_deref(),
            Some(b"qwen-asr".as_slice()),
            "Qwen target promoted"
        );
        assert!(
            partials_for(&w, &qwen_target).is_empty(),
            "Qwen reserved partial promoted away"
        );
        assert_eq!(
            file(&w, &parakeet_target).as_deref(),
            Some(b"parakeet".as_slice()),
            "first target remains intact"
        );
    }

    #[test]
    fn fetch_to_preserves_existing_target_and_cleans_up_part_on_every_failure() {
        let hello: &[&[u8]] = &[b"hello", b" ", b"world"];
        let wrong_hash = Source {
            sha256: "0".repeat(64),
            ..source(hello)
        };
        let undersize = Source {
            bytes: 12,
            ..source(hello)
        };
        let oversize = Source {
            bytes: 10,
            ..source(hello)
        };
        let cases: [Case; 9] = [
            ("disk full", source(hello), |w| {
                w.files.fail_reserve.set(true);
            }),
            (
                "could not reserve a temporary download file",
                source(hello),
                |w| w.files.reserve_collisions.set(usize::MAX),
            ),
            ("http status 404", source(hello), |w| {
                *w.downloader.refuse.borrow_mut() = Some("http status 404".to_string());
            }),
            ("the connection was reset", source(hello), |w| {
                *w.downloader.error.borrow_mut() = Some("the connection was reset".to_string());
            }),
            ("disk full", source(hello), |w| {
                w.files.fail_append.set(true);
            }),
            ("it stopped after 11 of 12 bytes", undersize, |_| {}),
            ("it is larger than expected", oversize, |_| {}),
            ("its checksum does not match", wrong_hash.clone(), |_| {}),
            ("read-only volume", source(hello), |w| {
                w.files.fail_rename.set(true);
            }),
        ];

        for (reason, src, setup) in cases {
            let w = World::default();
            *w.downloader.blocks.borrow_mut() = hello.iter().map(|b| b.to_vec()).collect();
            let target = "/shared/models/parakeet-tdt-0.6b-v3-Q8_0.gguf";
            let other_partial = format!("{target}.part.1");
            w.files.write(target, b"existing-good-model").unwrap();
            w.files.write(&other_partial, b"other-writer").unwrap();
            setup(&w);

            let err = fetch_to(target, &src, &w.files, &w.downloader, &|_| {}).unwrap_err();
            assert_eq!(err, reason, "{reason}: exact failure phrase");
            assert_eq!(
                file(&w, target).as_deref(),
                Some(b"existing-good-model".as_slice()),
                "{reason}: existing target preserved"
            );
            assert_eq!(
                file(&w, &other_partial).as_deref(),
                Some(b"other-writer".as_slice()),
                "{reason}: other writer's partial preserved"
            );
            assert_eq!(
                partials_for(&w, target),
                vec![other_partial],
                "{reason}: only own partial file cleaned up"
            );
        }

        // Best-effort cleanup: if removing own partial also fails, the original error is still
        // returned and the existing target remains untouched.
        let w = World::default();
        *w.downloader.blocks.borrow_mut() = hello.iter().map(|b| b.to_vec()).collect();
        let target = "/shared/models/Qwen3-ASR-1.7B-Q8_0.gguf";
        w.files.write(target, b"existing-qwen").unwrap();
        w.files.fail_remove.set(true);
        let err = fetch_to(target, &wrong_hash, &w.files, &w.downloader, &|_| {}).unwrap_err();
        assert_eq!(
            err, "its checksum does not match",
            "original error preserved even when best-effort partial cleanup fails"
        );
        assert_eq!(
            file(&w, target).as_deref(),
            Some(b"existing-qwen".as_slice()),
            "existing target preserved when cleanup fails"
        );
    }

    #[test]
    fn fetch_to_reports_whole_percent_receipt_progress_independently_of_promotion() {
        // Whole-percent progress on success: 300 bytes in 1-byte blocks emits every 3rd byte.
        let body = [b'x'; 300];
        let blocks: Vec<&[u8]> = body.chunks(1).collect();
        let w = World::default();
        *w.downloader.blocks.borrow_mut() = blocks.iter().map(|b| b.to_vec()).collect();
        let target = DEFAULT_WHISPER;
        let reported = RefCell::new(Vec::new());
        assert_eq!(
            fetch_to(target, &source(&blocks), &w.files, &w.downloader, &|b| {
                reported.borrow_mut().push(b);
            }),
            Ok(()),
            "verified download promoted"
        );
        let want: Vec<u64> = (1..=100).map(|n| n * 3).collect();
        assert_eq!(
            *reported.borrow(),
            want,
            "progress reports once per whole percent"
        );
        assert_eq!(
            file(&w, target).as_deref(),
            Some(body.as_slice()),
            "promoted only with Ok"
        );

        // Full receipt (100%) of wrong-digest bytes may be reported before checksum failure
        // without promoting over the prior verified target or touching another writer's partial.
        let quarter_body = [b'y'; 200];
        let quarters: Vec<&[u8]> = quarter_body.chunks(50).collect();
        let wrong_hash = Source {
            sha256: "f".repeat(64),
            ..source(&quarters)
        };
        let w_hash = World::default();
        *w_hash.downloader.blocks.borrow_mut() = quarters.iter().map(|b| b.to_vec()).collect();
        let other_partial = format!("{target}.part.1");
        w_hash.files.write(target, b"prior-verified").unwrap();
        w_hash.files.write(&other_partial, b"other-writer").unwrap();
        let hash_progress = RefCell::new(Vec::new());
        assert_eq!(
            fetch_to(
                target,
                &wrong_hash,
                &w_hash.files,
                &w_hash.downloader,
                &|b| {
                    hash_progress.borrow_mut().push(b);
                }
            ),
            Err("its checksum does not match".to_string()),
            "checksum mismatch fails after full receipt"
        );
        assert_eq!(
            *hash_progress.borrow(),
            [50, 100, 150, 200],
            "full 100% receipt reported before checksum verification failed"
        );
        assert_eq!(
            file(&w_hash, target).as_deref(),
            Some(b"prior-verified".as_slice()),
            "checksum mismatch never promotes over the prior verified target"
        );
        assert_eq!(
            partials_for(&w_hash, target),
            vec![other_partial],
            "only own reserved partial removed after checksum failure"
        );

        // Full receipt (100%) may be reported before rename failure without promoting target.
        let w_rename = World::default();
        *w_rename.downloader.blocks.borrow_mut() = quarters.iter().map(|b| b.to_vec()).collect();
        w_rename.files.write(target, b"prior-verified").unwrap();
        w_rename.files.fail_rename.set(true);
        let rename_progress = RefCell::new(Vec::new());
        assert_eq!(
            fetch_to(
                target,
                &source(&quarters),
                &w_rename.files,
                &w_rename.downloader,
                &|b| {
                    rename_progress.borrow_mut().push(b);
                }
            ),
            Err("read-only volume".to_string()),
            "rename failure fails after full receipt"
        );
        assert_eq!(
            *rename_progress.borrow(),
            [50, 100, 150, 200],
            "full receipt reported before rename failed"
        );
        assert_eq!(
            file(&w_rename, target).as_deref(),
            Some(b"prior-verified".as_slice()),
            "rename failure does not promote target"
        );
        assert!(
            partials_for(&w_rename, target).is_empty(),
            "own reserved partial removed after rename failure"
        );
    }

    #[test]
    fn completion_reconciles_captured_download_after_folder_edit_and_retry_uses_new_destination() {
        let blocks: &[&[u8]] = &[b"first-half", b"second-half"];
        let body = blocks.concat();
        let w = missing(blocks);
        w.transcriber.model.set(SpeechModel::Qwen3Asr17b);
        let first_target = "/first/models/Qwen3-ASR-1.7B-Q8_0.gguf";
        let second_target = "/second/models/Qwen3-ASR-1.7B-Q8_0.gguf";
        *w.transcriber.missing.borrow_mut() = Some(first_target.to_string());
        w.files
            .write(
                "settings.json",
                br#"{"model_folder":"/first/models","speech_model":"parakeet-tdt-0.6b-v3"}"#,
            )
            .unwrap();
        let p = w.ports();
        let mut d = Dictation::launch_from(source(blocks), &p);
        let starting = d.snapshot(&p);
        assert_eq!(
            (starting.requested_model, starting.effective_model),
            (
                Some(SpeechModel::ParakeetTdt06bV3),
                SpeechModel::Qwen3Asr17b
            ),
            "saved requested and active effective models are reported independently"
        );
        assert_eq!(
            starting.download,
            Some(Download {
                model: SpeechModel::Qwen3Asr17b,
                received_bytes: 0,
                total_bytes: u64::try_from(body.len()).unwrap(),
            }),
            "download reports the captured active catalog model"
        );

        let job = w.queue.jobs.borrow_mut().remove(0);
        // Folder edit persists mid-transfer; runtime now points at /second/models.
        let outcome = job.run(&p, &|_received| {
            w.files
                .write(
                    "settings.json",
                    br#"{"model_folder":"/second/models","speech_model":"parakeet-tdt-0.6b-v3"}"#,
                )
                .unwrap();
            *w.transcriber.missing.borrow_mut() = Some(second_target.to_string());
        });
        assert_eq!(
            outcome.promoted_download(),
            Some((SpeechModel::Qwen3Asr17b, first_target)),
            "promoted outcome identifies the captured model and old path"
        );
        let after = d.complete(outcome, &p);

        assert_eq!(
            file(&w, first_target).as_deref(),
            Some(body.as_slice()),
            "verified bytes stay promoted at the original resolved folder"
        );
        assert!(
            partials_for(&w, first_target).is_empty(),
            "original reserved partial promoted away"
        );
        assert_eq!(
            (file(&w, second_target), after.download, after.model_error),
            (None, None, Some(model_missing(second_target))),
            "new folder is untouched, stale progress clears, and new target stays missing"
        );
        assert!(
            w.queue.jobs.borrow().is_empty(),
            "stale successful completion never queues Warm for the new target"
        );
        assert_eq!(
            model_log(&w).last(),
            Some(&json!({
                "event": "download",
                "model": "qwen3-asr-1.7b",
                "configured": "/first/models",
                "target": first_target,
                "partial": format!("{first_target}.part.1"),
                "outcome": "downloaded",
                "error": null
            })),
            "DownloadLine logs the exact captured model, target and reserved partial"
        );

        // Retry resolves the new destination and warms once promoted there.
        let retry_snap = d.apply(Action::DownloadModel, "", &p).unwrap();
        assert_eq!(retry_snap.download, starting.download, "retry uses model");
        let retry_job = w.queue.jobs.borrow_mut().remove(0);
        let retry_outcome = w.run(&retry_job);
        assert_eq!(
            file(&w, second_target).as_deref(),
            Some(body.as_slice()),
            "retry promoted"
        );
        *w.transcriber.missing.borrow_mut() = None;
        let finished = d.complete(retry_outcome, &p);
        assert_eq!(
            (
                finished.download,
                finished.model_error,
                w.queue.jobs.borrow().len()
            ),
            (None, None, 1),
            "current-target retry completes cleanly and queues Warm once"
        );
    }

    #[test]
    fn stale_download_failure_after_folder_edit_never_sets_new_target_model_error() {
        let blocks: &[&[u8]] = &[b"first-half", b"second-half"];
        let w = missing(blocks);
        w.transcriber.model.set(SpeechModel::ParakeetTdt06bV3);
        let first_target = "/first/models/parakeet-tdt-0.6b-v3-Q8_0.gguf";
        let second_target = "/second/models/parakeet-tdt-0.6b-v3-Q8_0.gguf";
        *w.transcriber.missing.borrow_mut() = Some(first_target.to_string());
        w.files
            .write("settings.json", br#"{"model_folder":"/first/models"}"#)
            .unwrap();
        *w.downloader.error.borrow_mut() = Some("connection dropped".to_string());

        let p = w.ports();
        let mut d = Dictation::launch_from(source(blocks), &p);
        let job = w.queue.jobs.borrow_mut().remove(0);

        // Folder changes before the old download fails.
        w.files
            .write("settings.json", br#"{"model_folder":"/second/models"}"#)
            .unwrap();
        *w.transcriber.missing.borrow_mut() = Some(second_target.to_string());
        let outcome = w.run(&job);
        assert_eq!(
            outcome.promoted_download(),
            None,
            "failed download is not a promotion"
        );
        let after = d.complete(outcome, &p);
        assert_eq!(after.download, None, "progress cleared");
        assert_eq!(
            after.model_error,
            Some(model_missing(second_target)),
            "stale failure never sets the new target's download error"
        );
        assert!(w.queue.jobs.borrow().is_empty(), "no Warm queued");

        // A failure recorded on the current folder also stops showing once the
        // folder is later changed.
        *w.downloader.error.borrow_mut() = Some("timeout".to_string());
        let _retry = d.apply(Action::DownloadModel, "", &p).unwrap();
        let second_job = w.queue.jobs.borrow_mut().remove(0);
        let failed = d.complete(w.run(&second_job), &p);
        assert_eq!(
            failed.model_error,
            Some(download_failed("timeout")),
            "current-target failure reports download_failed"
        );
        let third_target = "/third/models/parakeet-tdt-0.6b-v3-Q8_0.gguf";
        w.files
            .write("settings.json", br#"{"model_folder":"/third/models"}"#)
            .unwrap();
        *w.transcriber.missing.borrow_mut() = Some(third_target.to_string());
        assert_eq!(
            d.snapshot(&p).model_error,
            Some(model_missing(third_target)),
            "stale recorded failure is ignored once the folder moves on"
        );
        assert_eq!(
            d.ensure_model_installed(&p),
            Err(DictationError::ModelMissing(model_missing(third_target))),
            "ensure_model_installed also ignores stale failure"
        );
    }

    #[test]
    fn full_receipt_wrong_digest_clears_progress_preserves_artifact_and_never_warms() {
        let quarter_body = [b'z'; 200];
        let quarters: Vec<&[u8]> = quarter_body.chunks(50).collect();
        let wrong_hash = Source {
            sha256: "e".repeat(64),
            ..source(&quarters)
        };
        let w = missing(&quarters);
        w.files.write(DEFAULT_WHISPER, b"prior-verified").unwrap();
        let p = w.ports();
        let shared = Mutex::new(Dictation::launch_from(wrong_hash, &p));
        let job = w.queue.jobs.borrow_mut().remove(0);
        let reports = RefCell::new(Vec::new());
        work(&shared, &job, &p, &|s| reports.borrow_mut().push(s));
        let seen_received: Vec<Option<u64>> = reports
            .borrow()
            .iter()
            .map(|s| s.download.map(|dl| dl.received_bytes))
            .collect();
        assert_eq!(
            seen_received,
            [Some(50), Some(100), Some(150), Some(200), None],
            "reached 100% receipt then cleared progress on verification failure"
        );
        let final_snap = reports.borrow().last().unwrap().clone();
        assert_eq!(
            final_snap.model_error,
            Some(download_failed("its checksum does not match")),
            "verification error surfaced"
        );
        assert_eq!(
            file(&w, DEFAULT_WHISPER).as_deref(),
            Some(b"prior-verified".as_slice()),
            "prior verified final artifact preserved"
        );
        assert!(
            w.queue.jobs.borrow().is_empty(),
            "verification failure never queues Warm"
        );
    }

    #[test]
    fn retarget_speech_model_updates_identity_source_and_lifecycle_work() {
        let blocks: &[&[u8]] = &[b"parakeet-bytes"];
        let w = World::default();
        let p = w.ports();
        let mut d = Dictation::launch_from(source(blocks), &p);
        let _initial_warm = w.queue.jobs.borrow_mut().drain(..).collect::<Vec<_>>();
        assert_eq!(d.requested_model(), None, "initially Automatic");

        // Eager installed retarget updates requested_model and queues Warm.
        w.transcriber.model.set(SpeechModel::ParakeetTdt06bV3);
        let src1 = Source {
            url: "https://mirror.example.test/parakeet.gguf".to_string(),
            ..source(blocks)
        };
        let s1 = d.retarget_speech_model(Some(SpeechModel::ParakeetTdt06bV3), src1, &p);
        assert_eq!(
            (d.requested_model(), s1.requested_model, s1.effective_model),
            (
                Some(SpeechModel::ParakeetTdt06bV3),
                Some(SpeechModel::ParakeetTdt06bV3),
                SpeechModel::ParakeetTdt06bV3,
            ),
            "retarget updated requested and effective models"
        );
        let warm_jobs: Vec<_> = w.queue.jobs.borrow_mut().drain(..).collect();
        assert_eq!(warm_jobs.len(), 1, "Eager installed retarget queues Warm");
        assert!(warm_jobs[0].uses_speech_model(), "queued job is Warm");

        // Eager missing retarget queues a download for the new model and source.
        w.transcriber.model.set(SpeechModel::Qwen3Asr17b);
        *w.transcriber.missing.borrow_mut() = Some("models/Qwen3-ASR-1.7B-Q8_0.gguf".to_string());
        let src2 = Source {
            url: "https://mirror.example.test/qwen.gguf".to_string(),
            ..source(blocks)
        };
        let s2 = d.retarget_speech_model(Some(SpeechModel::Qwen3Asr17b), src2.clone(), &p);
        assert_eq!(
            s2.download,
            Some(Download {
                model: SpeechModel::Qwen3Asr17b,
                received_bytes: 0,
                total_bytes: src2.bytes,
            }),
            "Eager missing retarget starts download for new model"
        );
        let dl_job = w.queue.jobs.borrow_mut().remove(0);
        let _outcome = w.run(&dl_job);
        assert_eq!(
            *w.downloader.urls.borrow(),
            ["https://mirror.example.test/qwen.gguf"],
            "download uses the updated source URL"
        );

        // Managed retarget stays cold and clears stale failure.
        let mw = missing(blocks);
        *mw.downloader.error.borrow_mut() = Some("offline".to_string());
        let mp = mw.ports();
        let mut md = Dictation::launch_managed_from(source(blocks), &mp);
        let _start = md.apply(Action::DownloadModel, "", &mp).unwrap();
        let fail_job = mw.queue.jobs.borrow_mut().remove(0);
        let _failed = md.complete(mw.run(&fail_job), &mp);
        mw.transcriber.model.set(SpeechModel::ParakeetTdt06bV3);
        let new_path = "models/parakeet-tdt-0.6b-v3-Q8_0.gguf";
        *mw.transcriber.missing.borrow_mut() = Some(new_path.to_string());
        let ms = md.retarget_speech_model(Some(SpeechModel::ParakeetTdt06bV3), src2, &mp);
        assert_eq!(
            (ms.download, ms.model_error),
            (None, Some(model_missing(new_path))),
            "Managed retarget stays cold and clears stale failure"
        );
        assert!(
            mw.queue.jobs.borrow().is_empty(),
            "Managed retarget queues no download or warm"
        );
    }
}
