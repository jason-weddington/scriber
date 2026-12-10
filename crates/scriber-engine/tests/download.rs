//! Deterministic concurrent-writer regressions for [`DataDir`] and
//! [`scriber_core::download::fetch_to`] over a real filesystem directory.

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io::{self, Read};
    use std::path::Path;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread;

    use scriber_core::download::{Source, fetch_to};
    use scriber_core::ports::{Downloader, Files as _, PortError};
    use scriber_core::speech::SpeechModel;
    use scriber_core::store::model_path_for;
    use scriber_engine::DataDir;
    use sha2::{Digest, Sha256};
    use tempfile::TempDir;

    /// A rendezvous barrier that immediately releases all waiters if any peer
    /// exits without arriving (preventing hangs when a peer fails early).
    struct AbortableBarrier {
        target: usize,
        state: Mutex<(usize, bool)>,
        cv: Condvar,
    }

    impl AbortableBarrier {
        fn new(target: usize) -> Self {
            Self {
                target,
                state: Mutex::new((0, false)),
                cv: Condvar::new(),
            }
        }

        fn wait(&self) {
            let mut guard = self.state.lock().unwrap();
            guard.0 = guard.0.saturating_add(1);
            if guard.0 >= self.target {
                self.cv.notify_all();
                return;
            }
            while guard.0 < self.target && !guard.1 {
                guard = self.cv.wait(guard).unwrap();
            }
        }

        fn abort(&self) {
            let mut guard = self.state.lock().unwrap();
            guard.1 = true;
            self.cv.notify_all();
        }
    }

    /// Aborts an [`AbortableBarrier`] when a worker thread exits early.
    struct AbortOnDrop(Arc<AbortableBarrier>);

    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    /// A single deterministic step in a synthetic [`Downloader`] body.
    enum Step {
        /// Deliver these bytes immediately.
        Chunk(Vec<u8>),
        /// Signal `reached` once prior chunks have been read, then wait for
        /// `release` before continuing.
        Gate {
            reached: Sender<()>,
            release: Receiver<()>,
        },
        /// Wait on a shared barrier with peer writers.
        Sync(Arc<AbortableBarrier>),
        /// Fail the read with an I/O error.
        Fail(String),
    }

    /// A [`Read`] implementation driven by a deterministic script of [`Step`]s.
    struct ScriptedBody {
        steps: VecDeque<Step>,
    }

    impl Read for ScriptedBody {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            while let Some(step) = self.steps.pop_front() {
                match step {
                    Step::Chunk(bytes) => {
                        let len = bytes.len().min(buf.len());
                        buf[..len].copy_from_slice(&bytes[..len]);
                        return Ok(len);
                    }
                    Step::Gate { reached, release } => {
                        reached.send(()).unwrap();
                        release.recv().unwrap();
                    }
                    Step::Sync(barrier) => {
                        barrier.wait();
                    }
                    Step::Fail(msg) => {
                        return Err(io::Error::other(msg));
                    }
                }
            }
            Ok(0)
        }
    }

    /// A one-shot synthetic [`Downloader`] that hands out a single [`ScriptedBody`].
    struct ScriptedDownloader {
        steps: Mutex<Option<VecDeque<Step>>>,
    }

    impl ScriptedDownloader {
        fn new(steps: Vec<Step>) -> Self {
            Self {
                steps: Mutex::new(Some(VecDeque::from(steps))),
            }
        }
    }

    impl Downloader for ScriptedDownloader {
        fn open(&self, _url: &str) -> Result<Box<dyn Read>, PortError> {
            let steps = self
                .steps
                .lock()
                .unwrap()
                .take()
                .expect("scripted downloader opened once");
            Ok(Box::new(ScriptedBody { steps }))
        }
    }

    fn source_for(body: &[u8]) -> Source {
        Source {
            url: "https://mirror.example.test/model.gguf".to_string(),
            bytes: u64::try_from(body.len()).unwrap(),
            sha256: format!("{:x}", Sha256::digest(body)),
        }
    }

    fn partial_files_in(dir: &Path, filename_prefix: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with(filename_prefix))
            .collect();
        names.sort();
        names
    }

    /// Spawns a writer thread over an independent [`DataDir`] that delivers
    /// `first`, pauses until released, then runs `tail`.
    fn spawn_gated_writer(
        root: &Path,
        target: &'static str,
        source: &Source,
        first: &[u8],
        tail: Step,
    ) -> (
        Receiver<()>,
        Sender<()>,
        thread::JoinHandle<Result<(), String>>,
    ) {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let root_owned = root.to_path_buf();
        let source_owned = source.clone();
        let first_owned = first.to_vec();
        let handle = thread::spawn(move || {
            let files = DataDir::new(root_owned);
            let dl = ScriptedDownloader::new(vec![
                Step::Chunk(first_owned),
                Step::Gate {
                    reached: reached_tx,
                    release: release_rx,
                },
                tail,
            ]);
            fetch_to(target, &source_owned, &files, &dl, &|_| {})
        });
        (reached_rx, release_tx, handle)
    }

    #[test]
    fn overlapping_same_target_writers_preserve_verified_bytes_through_failure_and_retry() {
        let shared = TempDir::new().unwrap();
        let target = "models/parakeet-tdt-0.6b-v3-Q8_0.gguf";
        let prefix = "parakeet-tdt-0.6b-v3-Q8_0.gguf.part.";
        let models_dir = shared.path().join("models");
        let good_part1 = b"verified-model-";
        let good_part2 = b"payload-v1";
        let good_body = [good_part1.as_slice(), good_part2.as_slice()].concat();
        let good_source = source_for(&good_body);

        // Writer 1 writes its first chunk and pauses before finishing.
        let (w1_reached_rx, w1_release_tx, w1) = spawn_gated_writer(
            shared.path(),
            target,
            &good_source,
            good_part1,
            Step::Chunk(good_part2.to_vec()),
        );
        w1_reached_rx.recv().unwrap();
        let partials_after_w1 = partial_files_in(&models_dir, prefix);
        assert_eq!(
            partials_after_w1.len(),
            1,
            "writer 1 holds its own sibling partial"
        );
        let w1_partial = models_dir.join(&partials_after_w1[0]);
        assert_eq!(
            std::fs::read(&w1_partial).unwrap(),
            good_part1,
            "writer 1's partial contains chunk 1"
        );

        // Writer 2 uses an independent DataDir on the exact same directory:
        // its first slot collides on Writer 1's partial (leaving it untouched),
        // reserves its own distinct sibling, writes competing bytes, then fails.
        let (w2_reached_rx, w2_release_tx, w2) = spawn_gated_writer(
            shared.path(),
            target,
            &good_source,
            b"competing-",
            Step::Fail("connection dropped".to_string()),
        );
        w2_reached_rx.recv().unwrap();
        let partials_both = partial_files_in(&models_dir, prefix);
        assert_eq!(
            partials_both.len(),
            2,
            "both overlapping writers own distinct sibling partials"
        );
        let w2_partial = models_dir.join(
            partials_both
                .iter()
                .find(|name| *name != &partials_after_w1[0])
                .expect("writer 2 has a distinct partial"),
        );
        assert_eq!(
            std::fs::read(&w1_partial).unwrap(),
            good_part1,
            "writer 2's collision never touched writer 1's partial"
        );
        assert_eq!(
            std::fs::read(&w2_partial).unwrap(),
            b"competing-",
            "writer 2 wrote only into its own partial"
        );
        assert!(
            !shared.path().join(target).exists(),
            "final target does not exist before promotion"
        );

        // Writer 1 completes and promotes while Writer 2 is still active.
        w1_release_tx.send(()).unwrap();
        assert_eq!(w1.join().unwrap(), Ok(()), "writer 1 succeeds");
        assert_eq!(
            std::fs::read(shared.path().join(target)).unwrap(),
            good_body,
            "writer 1 promoted verified bytes"
        );
        assert!(!w1_partial.exists(), "writer 1's partial was promoted away");
        assert_eq!(
            std::fs::read(&w2_partial).unwrap(),
            b"competing-",
            "writer 1 left writer 2's partial intact"
        );

        // Writer 2 fails: deletes only its own partial and preserves target.
        w2_release_tx.send(()).unwrap();
        assert_eq!(
            w2.join().unwrap(),
            Err("connection dropped".to_string()),
            "writer 2 fails with stream error"
        );
        assert_eq!(
            std::fs::read(shared.path().join(target)).unwrap(),
            good_body,
            "writer 2's failure preserved writer 1's verified target"
        );
        assert!(
            partial_files_in(&models_dir, prefix).is_empty(),
            "writer 2 cleaned up its own partial"
        );

        assert_retry_after_crash_preserves_crashed_partial(
            shared.path(),
            &models_dir,
            target,
            &good_source,
            &good_body,
        );
    }

    /// Simulates a crashed leftover partial on disk at slot 0, then retries
    /// with an independent [`DataDir`] to verify the retry skips the crashed
    /// partial untouched, obtains its own reservation, and promotes verified bytes.
    fn assert_retry_after_crash_preserves_crashed_partial(
        root: &Path,
        models_dir: &Path,
        target: &str,
        good_source: &Source,
        good_body: &[u8],
    ) {
        let crashed_partial = models_dir.join(format!(
            "parakeet-tdt-0.6b-v3-Q8_0.gguf.part.{}.0",
            std::process::id()
        ));
        std::fs::write(&crashed_partial, b"crashed-leftover").unwrap();

        let retry_files = DataDir::new(root.to_path_buf());
        let retry_dl = ScriptedDownloader::new(vec![Step::Chunk(good_body.to_vec())]);
        assert_eq!(
            fetch_to(target, good_source, &retry_files, &retry_dl, &|_| {}),
            Ok(()),
            "retry obtains its own reservation after crash and succeeds"
        );
        assert_eq!(
            std::fs::read(root.join(target)).unwrap(),
            good_body,
            "verified bytes remain in place after retry"
        );
        assert_eq!(
            std::fs::read(&crashed_partial).unwrap(),
            b"crashed-leftover",
            "retry never modified or deleted the crashed partial"
        );
        assert_eq!(
            partial_files_in(models_dir, "parakeet-tdt-0.6b-v3-Q8_0.gguf.part."),
            vec![
                crashed_partial
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string()
            ],
            "retry promoted only its own partial"
        );
    }

    #[test]
    fn concurrent_verifiers_of_same_catalog_artifact_both_promote_atomically() {
        let shared = TempDir::new().unwrap();
        let configured_models = TempDir::new().unwrap();
        let setup = DataDir::new(shared.path().to_path_buf());
        setup
            .write(
                "settings.json",
                format!(
                    r#"{{"model_folder":"{}"}}"#,
                    configured_models.path().to_str().unwrap()
                )
                .as_bytes(),
            )
            .unwrap();
        let target = model_path_for(&setup, SpeechModel::ParakeetTdt06bV3);
        let body = b"identical-verified-catalog-artifact".to_vec();
        let src = source_for(&body);
        let barrier = Arc::new(AbortableBarrier::new(2));

        let mut handles = Vec::new();
        for _ in 0..2 {
            let root = shared.path().to_path_buf();
            let target_owned = target.clone();
            let src_owned = src.clone();
            let body_owned = body.clone();
            let barrier_owned = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                let _abort_guard = AbortOnDrop(Arc::clone(&barrier_owned));
                let files = DataDir::new(root);
                let dl = ScriptedDownloader::new(vec![
                    Step::Chunk(body_owned[..12].to_vec()),
                    Step::Sync(barrier_owned),
                    Step::Chunk(body_owned[12..].to_vec()),
                ]);
                fetch_to(&target_owned, &src_owned, &files, &dl, &|_| {})
            }));
        }

        for handle in handles {
            assert_eq!(
                handle.join().unwrap(),
                Ok(()),
                "both concurrent verifiers promote the same verified bytes"
            );
        }
        assert_eq!(
            std::fs::read(&target).unwrap(),
            body,
            "final catalog artifact holds the exact verified bytes"
        );
        assert!(
            partial_files_in(configured_models.path(), "parakeet-tdt-0.6b-v3").len() == 1,
            "only the final catalog artifact remains (no leftover partials)"
        );
    }

    #[test]
    fn distinct_target_fetch_to_promotes_while_another_targets_reader_is_held() {
        let shared = TempDir::new().unwrap();
        let models_dir = shared.path().join("models");

        let target_a = "models/parakeet-tdt-0.6b-v3-Q8_0.gguf";
        let body_a = b"parakeet-verified-bytes".to_vec();
        let src_a = source_for(&body_a);

        let target_b = "models/Qwen3-ASR-1.7B-Q8_0.gguf";
        let body_b = b"qwen-verified-bytes".to_vec();
        let src_b = source_for(&body_b);

        let target_c = "models/whisper-large-v3-turbo-q8_0.gguf";
        let body_c = b"whisper-verified-bytes".to_vec();
        let src_c = source_for(&body_c);

        // Hold Target A's reader open mid-transfer.
        let (a_held_tx, a_held_rx) = mpsc::channel();
        let (a_release_tx, a_release_rx) = mpsc::channel();
        let shared_dir = Arc::new(DataDir::new(shared.path().to_path_buf()));
        let dir_for_a = Arc::clone(&shared_dir);
        let body_a_clone = body_a.clone();
        let src_a_clone = src_a.clone();
        let thread_a = thread::spawn(move || {
            let dl = ScriptedDownloader::new(vec![
                Step::Chunk(body_a_clone[..8].to_vec()),
                Step::Gate {
                    reached: a_held_tx,
                    release: a_release_rx,
                },
                Step::Chunk(body_a_clone[8..].to_vec()),
            ]);
            fetch_to(target_a, &src_a_clone, dir_for_a.as_ref(), &dl, &|_| {})
        });

        a_held_rx.recv().unwrap();

        // While Target A's reader is held, Target B (via an independent DataDir)
        // and Target C (via the same shared DataDir) both complete and promote.
        let independent_dir = DataDir::new(shared.path().to_path_buf());
        let dl_b = ScriptedDownloader::new(vec![Step::Chunk(body_b.clone())]);
        assert_eq!(
            fetch_to(target_b, &src_b, &independent_dir, &dl_b, &|_| {}),
            Ok(()),
            "distinct target B promotes while target A's reader is held"
        );
        assert_eq!(
            std::fs::read(shared.path().join(target_b)).unwrap(),
            body_b,
            "target B has its exact verified bytes"
        );
        assert!(
            partial_files_in(&models_dir, "Qwen3-ASR-1.7B-Q8_0.gguf.part.").is_empty(),
            "target B left no partial"
        );

        let dl_c = ScriptedDownloader::new(vec![Step::Chunk(body_c.clone())]);
        assert_eq!(
            fetch_to(target_c, &src_c, shared_dir.as_ref(), &dl_c, &|_| {}),
            Ok(()),
            "distinct target C promotes on shared DataDir while target A is held"
        );
        assert_eq!(
            std::fs::read(shared.path().join(target_c)).unwrap(),
            body_c,
            "target C has its exact verified bytes"
        );

        // Target A's partial is still alive and untouched while B and C promoted.
        assert_eq!(
            partial_files_in(&models_dir, "parakeet-tdt-0.6b-v3-Q8_0.gguf.part.").len(),
            1,
            "target A's partial remained intact while B and C promoted"
        );
        assert!(
            !shared.path().join(target_a).exists(),
            "target A is not promoted before its reader finishes"
        );

        // Release Target A and verify clean completion.
        a_release_tx.send(()).unwrap();
        assert_eq!(thread_a.join().unwrap(), Ok(()), "target A succeeds");
        assert_eq!(
            std::fs::read(shared.path().join(target_a)).unwrap(),
            body_a,
            "target A has its exact verified bytes"
        );
        assert!(
            partial_files_in(&models_dir, "parakeet-tdt-0.6b-v3-Q8_0.gguf.part.").is_empty(),
            "target A left no partial after promotion"
        );
    }

    #[test]
    fn parallel_independent_data_dirs_run_at_ten_x_without_global_lock() {
        let shared = TempDir::new().unwrap();
        let workers = 10usize;
        let barrier = Arc::new(AbortableBarrier::new(workers));
        let mut handles = Vec::with_capacity(workers);

        for i in 0..workers {
            let root = shared.path().to_path_buf();
            let barrier_owned = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                let _abort_guard = AbortOnDrop(Arc::clone(&barrier_owned));
                let files = DataDir::new(root);
                let target = format!("models/model-{i}.gguf");
                let body = format!("verified-model-payload-{i}").into_bytes();
                let src = source_for(&body);
                let dl = ScriptedDownloader::new(vec![
                    Step::Chunk(body[..10].to_vec()),
                    Step::Sync(barrier_owned),
                    Step::Chunk(body[10..].to_vec()),
                ]);
                let res = fetch_to(&target, &src, &files, &dl, &|_| {});
                (target, body, res)
            }));
        }

        for handle in handles {
            let (target, body, res) = handle.join().unwrap();
            assert_eq!(res, Ok(()), "{target}: parallel download succeeds");
            assert_eq!(
                std::fs::read(shared.path().join(&target)).unwrap(),
                body,
                "{target}: verified bytes match"
            );
        }
        let leftover_partials: Vec<String> = std::fs::read_dir(shared.path().join("models"))
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.contains(".part."))
            .collect();
        assert!(
            leftover_partials.is_empty(),
            "no leftover partial files after 10x parallel work: {leftover_partials:?}"
        );
    }
}
