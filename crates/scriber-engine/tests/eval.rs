//! Integration tests for `scriber_engine::eval` and the re-exported
//! `scriber_core::assemble_transcribe_hint`. Runs completely offline with
//! synthetic audio fixtures, temporary directories, fake transcribers, and
//! deterministic fake clocks.

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeSet, VecDeque};
    use std::fs;
    use std::io;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use scriber_core::audio::encode_wav;
    use scriber_core::ports::{Phrase, PortError, TranscribeHint, Transcriber, Transcription};
    use scriber_core::speech::SpeechModel;
    use scriber_core::transcript::trim_trailing_silence;
    use scriber_core::vocabulary;
    use scriber_engine::eval::{
        AudioFormat, CliAction, CliArgs, DatasetManifest, DecoderPlan, EvalCase, EvalEffects,
        EvalError, EvalOutput, FFMPEG, Platform, PredictionRow, RunMeta, Split, USAGE,
        decode_f32le_bytes, decode_wav_bytes, default_dataset_root, default_vad_settings,
        duration_ms_f64, format_predictions_jsonl, is_valid_sha256, parse_cli, parse_context_turns,
        parse_dataset, plan_decoder, resolve_audio_format, resolve_contained_path,
        resolve_provenance, run_eval, samples_to_ms, select_cases, sha256_file, sha256_reader,
        verify_file_sha256,
    };
    use scriber_engine::extract::write_f32_wav;
    use scriber_engine::{AFCONVERT, DeviceBackend, DeviceSelection};
    use serde_json::{Value, json};
    use tempfile::TempDir;

    // ---- synthetic helpers -------------------------------------------------

    fn voiced_samples(len: usize) -> Vec<f32> {
        vec![0.25; len]
    }

    fn silent_samples(len: usize) -> Vec<f32> {
        vec![0.0; len]
    }

    fn voiced_with_trailing_silence(voiced_len: usize, silence_len: usize) -> Vec<f32> {
        let mut pcm = voiced_samples(voiced_len);
        pcm.extend(silent_samples(silence_len));
        pcm
    }

    fn dummy_sha(hex_digit: char) -> String {
        std::iter::repeat_n(hex_digit, 64).collect()
    }

    struct FakeTranscriber {
        model: SpeechModel,
        warm_result: Result<(), PortError>,
        warm_calls: RefCell<usize>,
        responses: RefCell<VecDeque<Result<Transcription, PortError>>>,
        captured_hints: RefCell<Vec<TranscribeHint>>,
        captured_samples: RefCell<Vec<Vec<f32>>>,
    }

    impl FakeTranscriber {
        fn new(model: SpeechModel, responses: Vec<Result<Transcription, PortError>>) -> Self {
            Self {
                model,
                warm_result: Ok(()),
                warm_calls: RefCell::new(0),
                responses: RefCell::new(responses.into()),
                captured_hints: RefCell::new(Vec::new()),
                captured_samples: RefCell::new(Vec::new()),
            }
        }

        fn failing_warm(model: SpeechModel, msg: &str) -> Self {
            Self {
                model,
                warm_result: Err(PortError(msg.to_string())),
                warm_calls: RefCell::new(0),
                responses: RefCell::new(VecDeque::new()),
                captured_hints: RefCell::new(Vec::new()),
                captured_samples: RefCell::new(Vec::new()),
            }
        }
    }

    impl Transcriber for FakeTranscriber {
        fn active_model(&self) -> SpeechModel {
            self.model
        }

        fn missing_model(&self) -> Option<String> {
            None
        }

        fn is_loaded(&self) -> bool {
            true
        }

        fn warm(&self) -> Result<(), PortError> {
            let mut count = self.warm_calls.borrow_mut();
            *count = count.saturating_add(1);
            self.warm_result.clone()
        }

        fn transcribe(
            &self,
            samples: &[f32],
            hint: &TranscribeHint,
        ) -> Result<Transcription, PortError> {
            self.captured_samples.borrow_mut().push(samples.to_vec());
            self.captured_hints.borrow_mut().push(hint.clone());
            self.responses
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Err(PortError("unexpected transcribe call".to_string())))
        }

        fn transcribe_loaded(
            &self,
            samples: &[f32],
            hint: &TranscribeHint,
        ) -> Result<Transcription, PortError> {
            self.transcribe(samples, hint)
        }

        fn release(&self) -> bool {
            false
        }

        fn unload(&self) -> bool {
            false
        }
    }

    type DecodeResult = Result<Vec<f32>, EvalError>;
    type VadResult = Result<Option<Vec<(f64, f64)>>, EvalError>;

    struct FakeEffects {
        decode_results: VecDeque<DecodeResult>,
        decode_plans: Vec<DecoderPlan>,
        vad_results: VecDeque<VadResult>,
        vad_inputs: Vec<usize>,
        monotonic_ticks: VecDeque<Duration>,
        last_tick: Duration,
        utc_stamps: VecDeque<String>,
    }

    impl FakeEffects {
        fn new(decode_results: Vec<DecodeResult>) -> Self {
            Self {
                decode_results: decode_results.into(),
                decode_plans: Vec::new(),
                vad_results: VecDeque::new(),
                vad_inputs: Vec::new(),
                monotonic_ticks: VecDeque::new(),
                last_tick: Duration::ZERO,
                utc_stamps: VecDeque::from([
                    "2026-12-10T01:00:00Z".to_string(),
                    "2026-12-10T01:00:05Z".to_string(),
                ]),
            }
        }

        fn with_ticks(mut self, millis: &[u64]) -> Self {
            self.monotonic_ticks = millis.iter().copied().map(Duration::from_millis).collect();
            self
        }

        fn with_vad(mut self, vad_results: Vec<VadResult>) -> Self {
            self.vad_results = vad_results.into();
            self
        }
    }

    impl EvalEffects for FakeEffects {
        fn decode_audio(&mut self, plan: &DecoderPlan) -> Result<Vec<f32>, EvalError> {
            self.decode_plans.push(plan.clone());
            self.decode_results
                .pop_front()
                .unwrap_or_else(|| Err(EvalError::Audio("no fake decode result queued".into())))
        }

        fn run_vad(&mut self, samples: &[f32]) -> Result<Option<Vec<(f64, f64)>>, EvalError> {
            self.vad_inputs.push(samples.len());
            self.vad_results.pop_front().unwrap_or(Ok(None))
        }

        fn monotonic_now(&mut self) -> Duration {
            if let Some(tick) = self.monotonic_ticks.pop_front() {
                self.last_tick = tick;
                tick
            } else {
                self.last_tick = self.last_tick.saturating_add(Duration::from_millis(10));
                self.last_tick
            }
        }

        fn utc_now(&mut self) -> String {
            self.utc_stamps
                .pop_front()
                .unwrap_or_else(|| "2026-12-10T01:00:59Z".to_string())
        }
    }

    fn base_meta(root: &Path, temp_dir: &Path) -> RunMeta {
        RunMeta {
            scriber_commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
            scriber_dirty: false,
            dataset_sha256: dummy_sha('a'),
            model_id: None,
            model_file: "model.gguf".to_string(),
            model_sha256: dummy_sha('b'),
            split: None,
            variant: None,
            dataset_root: root.to_path_buf(),
            temp_dir: temp_dir.to_path_buf(),
            platform: Platform::Other,
            no_warmup: false,
        }
    }

    fn make_case(id: &str, audio: &str, split: &str) -> EvalCase {
        EvalCase {
            id: id.to_string(),
            audio: audio.to_string(),
            split: split.to_string(),
            audio_sha256: None,
            audio_format: None,
            vocabulary_file: None,
            context_file: None,
        }
    }

    fn temp_workspace() -> (TempDir, PathBuf, PathBuf) {
        let dir = TempDir::new().expect("create tempdir");
        let root = dir.path().join("root");
        let out = dir.path().join("out");
        fs::create_dir_all(&root).expect("create root");
        fs::create_dir_all(&out).expect("create out");
        (dir, root, out)
    }

    // ---- AC 6: scriber_core::assemble_transcribe_hint ----------------------

    #[test]
    fn core_root_reexports_assemble_transcribe_hint() {
        let terms = vec!["Scriber".to_string(), "Vortac".to_string()];
        let turns = vec!["first turn".to_string(), "second turn".to_string()];

        for model in SpeechModel::ALL {
            let budgets = model.spec().hint_budgets();
            let root_hint = scriber_core::assemble_transcribe_hint(&terms, &terms, &turns, budgets);
            let mod_hint =
                scriber_core::dictation::assemble_transcribe_hint(&terms, &terms, &turns, budgets);
            assert_eq!(
                root_hint, mod_hint,
                "crate-root assemble_transcribe_hint must match dictation::assemble_transcribe_hint for {model}"
            );
        }
    }

    // ---- AC 7: CLI parsing -------------------------------------------------

    #[test]
    fn cli_parses_help_and_minimal_flags() {
        assert!(
            USAGE.contains("--dataset") && USAGE.contains("--no-warmup"),
            "USAGE text must document required and optional flags"
        );
        assert_eq!(
            parse_cli(&["-h"]),
            Ok(CliAction::Help),
            "-h must produce CliAction::Help"
        );
        assert_eq!(
            parse_cli(&["--help"]),
            Ok(CliAction::Help),
            "--help must produce CliAction::Help"
        );
        assert_eq!(
            default_dataset_root(Path::new("v1.json")),
            PathBuf::from("."),
            "bare filename manifest must default dataset_root to '.'"
        );
        assert_eq!(
            default_dataset_root(Path::new("datasets/v1.json")),
            PathBuf::from("datasets"),
            "nested manifest must default dataset_root to its parent directory"
        );

        let minimal = parse_cli(&[
            "--dataset",
            "v1.json",
            "--model",
            "models/whisper.bin",
            "--out",
            "out-dir",
        ])
        .expect("minimal CLI must parse");
        assert_eq!(
            minimal,
            CliAction::Run(CliArgs {
                dataset: PathBuf::from("v1.json"),
                dataset_root: PathBuf::from("."),
                model: PathBuf::from("models/whisper.bin"),
                out: PathBuf::from("out-dir"),
                split: None,
                model_id: None,
                variant: None,
                gpu_device: None,
                silero_model: None,
                no_warmup: false,
            }),
            "minimal CLI must populate defaults cleanly"
        );
    }

    #[test]
    fn cli_parses_all_optional_flags_splits_models_and_gpu_devices() {
        for (split_str, expected_split) in [
            ("calibration", Split::Calibration),
            ("holdout", Split::Holdout),
        ] {
            assert_eq!(
                Split::parse(split_str),
                Some(expected_split),
                "Split::parse({split_str}) must succeed"
            );
            assert_eq!(
                expected_split.as_str(),
                split_str,
                "Split::as_str must round-trip {split_str}"
            );
        }

        for (model_id_str, expected_model) in [
            ("parakeet-tdt-0.6b-v3", SpeechModel::ParakeetTdt06bV3),
            ("qwen3-asr-1.7b", SpeechModel::Qwen3Asr17b),
            ("whisper-large-v3-turbo", SpeechModel::WhisperLargeV3Turbo),
        ] {
            let full = parse_cli(&[
                "--dataset",
                "datasets/v1.json",
                "--dataset-root",
                "custom-root",
                "--model",
                "models/m.gguf",
                "--out",
                "results",
                "--split",
                "calibration",
                "--model-id",
                model_id_str,
                "--variant",
                "q8_0",
                "--gpu-device",
                "metal@0000:0A:1F.7",
                "--silero-model",
                "models/silero.bin",
                "--no-warmup",
            ])
            .expect("full CLI must parse");
            assert_eq!(
                full,
                CliAction::Run(CliArgs {
                    dataset: PathBuf::from("datasets/v1.json"),
                    dataset_root: PathBuf::from("custom-root"),
                    model: PathBuf::from("models/m.gguf"),
                    out: PathBuf::from("results"),
                    split: Some(Split::Calibration),
                    model_id: Some(expected_model),
                    variant: Some("q8_0".to_string()),
                    gpu_device: Some(DeviceSelection {
                        backend: DeviceBackend::Metal,
                        device_id: "0000:0a:1f.7".to_string(),
                    }),
                    silero_model: Some(PathBuf::from("models/silero.bin")),
                    no_warmup: true,
                }),
                "full CLI must capture every flag for {model_id_str}"
            );
        }

        let holdout = parse_cli(&[
            "--dataset",
            "dir/v1.json",
            "--model",
            "m.gguf",
            "--out",
            "out",
            "--split",
            "holdout",
            "--gpu-device",
            "vulkan@0000:01:00.0",
        ])
        .expect("holdout and vulkan PCI gpu-device must parse");
        assert_eq!(
            holdout,
            CliAction::Run(CliArgs {
                dataset: PathBuf::from("dir/v1.json"),
                dataset_root: PathBuf::from("dir"),
                model: PathBuf::from("m.gguf"),
                out: PathBuf::from("out"),
                split: Some(Split::Holdout),
                model_id: None,
                variant: None,
                gpu_device: Some(DeviceSelection {
                    backend: DeviceBackend::Vulkan,
                    device_id: "0000:01:00.0".to_string(),
                }),
                silero_model: None,
                no_warmup: false,
            }),
            "CLI with holdout split and vulkan PCI gpu-device must parse"
        );
    }

    #[test]
    fn cli_rejects_missing_required_flags_and_missing_values() {
        let cases: [(&str, &[&str]); 15] = [
            ("missing dataset", &["--model", "m", "--out", "o"]),
            ("missing model", &["--dataset", "d", "--out", "o"]),
            ("missing out", &["--dataset", "d", "--model", "m"]),
            ("missing dataset value", &["--dataset"]),
            ("missing dataset-root value", &["--dataset-root"]),
            ("missing model value", &["--model"]),
            ("missing out value", &["--out"]),
            ("missing split value", &["--split"]),
            ("missing model-id value", &["--model-id"]),
            ("missing variant value", &["--variant"]),
            ("missing gpu-device value", &["--gpu-device"]),
            ("missing silero-model value", &["--silero-model"]),
            (
                "empty dataset value",
                &["--dataset", "", "--model", "m", "--out", "o"],
            ),
            (
                "empty variant value",
                &[
                    "--dataset",
                    "d",
                    "--model",
                    "m",
                    "--out",
                    "o",
                    "--variant",
                    "",
                ],
            ),
            (
                "empty silero-model value",
                &[
                    "--dataset",
                    "d",
                    "--model",
                    "m",
                    "--out",
                    "o",
                    "--silero-model",
                    "",
                ],
            ),
        ];

        for (label, args) in cases {
            let err = parse_cli(args).expect_err(label);
            assert!(
                matches!(err, EvalError::Cli(ref msg) if !msg.is_empty()),
                "{label}: expected non-empty EvalError::Cli, got {err:?}"
            );
        }
    }

    fn assert_cli_rejected(cases: &[(&str, &[&str])]) {
        for (label, args) in cases {
            let err = parse_cli(args).expect_err(label);
            assert!(
                matches!(err, EvalError::Cli(ref msg) if !msg.is_empty()),
                "{label}: expected non-empty EvalError::Cli, got {err:?}"
            );
        }
    }

    #[test]
    fn cli_rejects_unknown_flags_unsupported_splits_and_models() {
        assert_cli_rejected(&[
            (
                "unknown flag",
                &["--dataset", "d", "--model", "m", "--out", "o", "--bogus"],
            ),
            (
                "stray positional",
                &["--dataset", "d", "--model", "m", "--out", "o", "extra"],
            ),
            (
                "unsupported split train",
                &[
                    "--dataset",
                    "d",
                    "--model",
                    "m",
                    "--out",
                    "o",
                    "--split",
                    "train",
                ],
            ),
            (
                "case-sensitive split Calibration",
                &[
                    "--dataset",
                    "d",
                    "--model",
                    "m",
                    "--out",
                    "o",
                    "--split",
                    "Calibration",
                ],
            ),
            (
                "unsupported model-id",
                &[
                    "--dataset",
                    "d",
                    "--model",
                    "m",
                    "--out",
                    "o",
                    "--model-id",
                    "whisper-tiny",
                ],
            ),
        ]);
    }

    #[test]
    fn cli_rejects_stale_numeric_and_invalid_gpu_selectors() {
        for (label, value) in [
            ("legacy numeric gpu-device 0", "0"),
            ("negative gpu-device -1", "-1"),
            ("unknown backend cuda", "cuda@0000:01:00.0"),
            ("uppercase backend METAL", "METAL@0000:01:00.0"),
            ("malformed BDF missing function", "vulkan@0000:01:00"),
            ("out-of-range PCI device 20", "vulkan@0000:01:20.0"),
            ("out-of-range PCI function 8", "vulkan@0000:01:00.8"),
            ("non-hex BDF", "metal@000g:01:00.0"),
        ] {
            assert_cli_rejected(&[(
                label,
                &[
                    "--dataset",
                    "d",
                    "--model",
                    "m",
                    "--out",
                    "o",
                    "--gpu-device",
                    value,
                ],
            )]);
        }
    }

    // ---- AC 8: datasets/v1.json parsing & split selection ------------------

    #[test]
    fn manifest_parses_v1_ignores_extras_and_selects_splits_in_order() {
        let raw = json!({
            "version": "v1",
            "created_at": "2026-12-01T00:00:00Z",
            "notes": "ignored top-level field",
            "cases": [
                {
                    "id": "case-c1",
                    "audio": "audio/c1.wav",
                    "split": "calibration",
                    "audio_sha256": dummy_sha('1'),
                    "audio_format": "wav",
                    "vocabulary_file": "vocab/c1.txt",
                    "context_file": "ctx/c1.json",
                    "duration_s": 3.5,
                    "tags": ["clean"],
                    "reference_text": "hello world",
                    "required_terms": ["Scriber"],
                    "trailing_words": ["world"],
                    "label_source": "manual",
                    "notes": "ignored case field"
                },
                {
                    "id": "case-h1",
                    "audio": "audio/h1.m4a",
                    "split": "holdout",
                    "audio_sha256": null,
                    "audio_format": null,
                    "vocabulary_file": null,
                    "context_file": null
                },
                {
                    "id": "case-c2",
                    "audio": "audio/c2.wav",
                    "split": "calibration"
                }
            ]
        })
        .to_string();

        let manifest = parse_dataset(&raw).expect("v1 manifest with extras must parse");
        assert_eq!(manifest.version, "v1", "dataset version must be preserved");
        assert_eq!(manifest.cases.len(), 3, "all three cases must be parsed");
        assert_eq!(
            manifest.cases[0].audio_sha256,
            Some(dummy_sha('1')),
            "present audio_sha256 must be parsed"
        );
        assert_eq!(
            manifest.cases[1].vocabulary_file, None,
            "explicit null optional field must parse as None"
        );
        assert_eq!(
            manifest.cases[2].context_file, None,
            "omitted optional field must parse as None"
        );

        let all_ids: Vec<&str> = select_cases(&manifest, None)
            .into_iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(
            all_ids,
            vec!["case-c1", "case-h1", "case-c2"],
            "unfiltered selection must preserve source order"
        );

        let cal_ids: Vec<&str> = select_cases(&manifest, Some(Split::Calibration))
            .into_iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(
            cal_ids,
            vec!["case-c1", "case-c2"],
            "calibration selection must preserve exact source order"
        );

        let holdout_ids: Vec<&str> = select_cases(&manifest, Some(Split::Holdout))
            .into_iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(
            holdout_ids,
            vec!["case-h1"],
            "holdout selection must preserve exact source order"
        );
    }

    #[test]
    fn manifest_rejects_invalid_json_empty_fields_duplicates_and_bad_splits() {
        let invalid_cases = [
            ("invalid json", "{not json".to_string()),
            (
                "empty version",
                json!({"version": "  ", "cases": []}).to_string(),
            ),
            (
                "empty case id",
                json!({
                    "version": "v1",
                    "cases": [{"id": " ", "audio": "a.wav", "split": "calibration"}]
                })
                .to_string(),
            ),
            (
                "duplicate id across splits",
                json!({
                    "version": "v1",
                    "cases": [
                        {"id": "dup", "audio": "a.wav", "split": "calibration"},
                        {"id": "dup", "audio": "b.wav", "split": "holdout"}
                    ]
                })
                .to_string(),
            ),
            (
                "empty audio path",
                json!({
                    "version": "v1",
                    "cases": [{"id": "c1", "audio": "  ", "split": "calibration"}]
                })
                .to_string(),
            ),
            (
                "unsupported split",
                json!({
                    "version": "v1",
                    "cases": [{"id": "c1", "audio": "a.wav", "split": "dev"}]
                })
                .to_string(),
            ),
        ];

        for (label, raw) in invalid_cases {
            let err = parse_dataset(&raw).expect_err(label);
            assert!(
                matches!(err, EvalError::Manifest(ref msg) if !msg.is_empty()),
                "{label}: expected non-empty EvalError::Manifest, got {err:?}"
            );
        }
    }

    // ---- AC 9: Path containment for all three dataset path fields ----------

    #[test]
    fn resolve_contained_path_allows_in_root_and_rejects_escapes() {
        let outer = TempDir::new().expect("create outer tempdir");
        let root = outer.path().join("dataset");
        fs::create_dir_all(root.join("sub")).expect("create sub dir");

        let outside_audio = outer.path().join("secret.wav");
        fs::write(&outside_audio, encode_wav(&voiced_samples(1_600))).expect("write outside wav");
        let inside_audio = root.join("sub/good.wav");
        fs::write(&inside_audio, encode_wav(&voiced_samples(1_600))).expect("write inside wav");

        symlink(&inside_audio, root.join("in_root_link.wav")).expect("create in-root symlink");
        symlink(&outside_audio, root.join("escape_audio.wav")).expect("create escape symlink");

        assert!(
            resolve_contained_path(&root, "sub/good.wav").is_ok(),
            "normal relative path inside root must resolve"
        );
        assert!(
            resolve_contained_path(&root, "in_root_link.wav").is_ok(),
            "symlink targeting inside root must resolve"
        );
        for (label, bad) in [
            ("empty", "  "),
            ("missing target", "does-not-exist.wav"),
            (
                "absolute outside",
                outside_audio.to_str().expect("utf8 path"),
            ),
            ("absolute inside", inside_audio.to_str().expect("utf8 path")),
            ("parent traversal outside", "../secret.wav"),
            ("parent traversal inside", "sub/../sub/good.wav"),
            ("nested parent traversal", "sub/../../secret.wav"),
            ("symlink escape", "escape_audio.wav"),
        ] {
            let err = resolve_contained_path(&root, bad).expect_err(label);
            assert!(
                matches!(err, EvalError::Path(ref msg) if !msg.is_empty()),
                "{label}: expected EvalError::Path, got {err:?}"
            );
        }
        let missing_root = outer.path().join("nonexistent-root");
        assert!(
            matches!(
                resolve_contained_path(&missing_root, "sub/good.wav"),
                Err(EvalError::Path(_))
            ),
            "non-existent dataset root must fail with EvalError::Path"
        );
    }

    #[test]
    fn runner_rejects_escapes_and_non_utf8_for_all_three_dataset_path_fields() {
        let outer = TempDir::new().expect("create outer tempdir");
        let root = outer.path().join("dataset");
        let out = outer.path().join("out");
        fs::create_dir_all(root.join("sub")).expect("create sub dir");
        fs::create_dir_all(&out).expect("create out dir");

        let outside_audio = outer.path().join("secret.wav");
        let outside_vocab = outer.path().join("secret.vocab.txt");
        let outside_ctx = outer.path().join("secret.ctx.txt");
        fs::write(&outside_audio, encode_wav(&voiced_samples(1_600))).expect("write outside wav");
        fs::write(&outside_vocab, "SecretTerm\n").expect("write outside vocab");
        fs::write(&outside_ctx, "secret context").expect("write outside ctx");
        fs::write(
            root.join("sub/good.wav"),
            encode_wav(&voiced_samples(1_600)),
        )
        .expect("write inside wav");
        fs::write(root.join("bad_vocab.txt"), [0xff, 0xfe]).expect("write non-utf8 vocab");
        fs::write(root.join("bad_ctx.txt"), [0xff, 0xfe]).expect("write non-utf8 ctx");

        symlink(&outside_audio, root.join("escape_audio.wav")).expect("escape audio symlink");
        symlink(&outside_vocab, root.join("escape_vocab.txt")).expect("escape vocab symlink");
        symlink(&outside_ctx, root.join("escape_ctx.txt")).expect("escape ctx symlink");

        let abs_audio = outside_audio.to_string_lossy().into_owned();
        let abs_vocab = outside_vocab.to_string_lossy().into_owned();
        let abs_ctx = outside_ctx.to_string_lossy().into_owned();

        let mut cases = vec![
            make_case("audio-abs", &abs_audio, "calibration"),
            make_case("audio-trav", "../secret.wav", "calibration"),
            make_case("audio-sym", "escape_audio.wav", "calibration"),
        ];
        for (id, vocab) in [
            ("vocab-abs", abs_vocab.as_str()),
            ("vocab-trav", "../secret.vocab.txt"),
            ("vocab-sym", "escape_vocab.txt"),
            ("vocab-nonutf8", "bad_vocab.txt"),
        ] {
            let mut case = make_case(id, "sub/good.wav", "calibration");
            case.vocabulary_file = Some(vocab.to_string());
            cases.push(case);
        }
        for (id, ctx) in [
            ("ctx-abs", abs_ctx.as_str()),
            ("ctx-trav", "../secret.ctx.txt"),
            ("ctx-sym", "escape_ctx.txt"),
            ("ctx-nonutf8", "bad_ctx.txt"),
        ] {
            let mut case = make_case(id, "sub/good.wav", "calibration");
            case.context_file = Some(ctx.to_string());
            cases.push(case);
        }

        let dataset = DatasetManifest {
            version: "v1".to_string(),
            cases,
        };
        let transcriber = FakeTranscriber::new(SpeechModel::WhisperLargeV3Turbo, vec![]);
        let mut effects = FakeEffects::new(vec![]);
        let meta = base_meta(&root, &out);

        let output = run_eval(&dataset, &meta, &transcriber, &mut effects)
            .expect("run_eval must record per-case path/utf8 errors");

        assert_eq!(
            effects.decode_plans.len(),
            0,
            "path escapes and non-utf8 files must prevent decode_audio"
        );
        assert_eq!(output.manifest.cases_total, 11, "11 cases emitted");
        assert_eq!(output.manifest.cases_error, 11, "all 11 failed");
        assert_eq!(output.manifest.cases_ok, 0, "none succeeded");
        for row in &output.predictions {
            assert!(
                row.error.as_deref().is_some_and(|m| !m.is_empty()),
                "case {} must record non-empty error",
                row.case_id
            );
            assert_eq!(
                row.audio_ms, None,
                "case {} must have audio_ms: None",
                row.case_id
            );
        }
    }

    // ---- AC 10: audio_sha256 validation prevents decode --------------------

    struct FailingReader;
    impl io::Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("simulated read error"))
        }
    }

    #[test]
    fn sha256_format_and_file_helpers_enforce_strict_lowercase_hex() {
        assert!(
            is_valid_sha256(&format!("0123456789abcdef{}", "0".repeat(48))),
            "64 lowercase hex chars covering 0-9 and a-f must be valid"
        );
        for (label, bad) in [
            ("63 chars", "a".repeat(63)),
            ("65 chars", "a".repeat(65)),
            ("uppercase A", format!("A{}", "a".repeat(63))),
            ("non-hex g", format!("g{}", "a".repeat(63))),
            ("ASCII /", format!("/{}", "a".repeat(63))),
            ("ASCII :", format!(":{}", "a".repeat(63))),
            ("ASCII `", format!("`{}", "a".repeat(63))),
        ] {
            assert!(!is_valid_sha256(&bad), "{label} must be rejected");
        }

        assert!(
            matches!(sha256_reader(&mut FailingReader), Err(EvalError::Io(_))),
            "failing reader must surface EvalError::Io"
        );

        let (_dir, root, _out) = temp_workspace();
        assert!(
            matches!(
                sha256_file(&root.join("missing.wav")),
                Err(EvalError::Io(_))
            ),
            "missing file must return EvalError::Io"
        );
        assert!(
            matches!(
                verify_file_sha256(&root.join("missing.wav"), &dummy_sha('0')),
                Err(EvalError::Io(_))
            ),
            "verify_file_sha256 on missing file must return EvalError::Io"
        );

        let wav_path = root.join("clip.wav");
        fs::write(&wav_path, encode_wav(&voiced_samples(3_200))).expect("write clip.wav");
        let actual_sha = sha256_file(&wav_path).expect("hash clip.wav");
        assert!(
            is_valid_sha256(&actual_sha),
            "sha256_file must return valid 64-char lowercase hex"
        );
        assert!(
            verify_file_sha256(&wav_path, &actual_sha).is_ok(),
            "matching SHA-256 must verify"
        );
        assert!(
            matches!(
                verify_file_sha256(&wav_path, "not-hex"),
                Err(EvalError::Hash(_))
            ),
            "invalid hex must return EvalError::Hash"
        );
        let wrong_sha = if actual_sha.starts_with('0') {
            dummy_sha('1')
        } else {
            dummy_sha('0')
        };
        assert!(
            matches!(
                verify_file_sha256(&wav_path, &wrong_sha),
                Err(EvalError::Hash(_))
            ),
            "mismatched SHA-256 must return EvalError::Hash"
        );
    }

    #[test]
    fn invalid_or_mismatched_audio_sha256_prevents_audio_decode() {
        let (_dir, root, out) = temp_workspace();
        let wav_path = root.join("clip.wav");
        fs::write(&wav_path, encode_wav(&voiced_samples(3_200))).expect("write clip.wav");
        let actual_sha = sha256_file(&wav_path).expect("hash clip.wav");
        let wrong_sha = if actual_sha.starts_with('0') {
            dummy_sha('1')
        } else {
            dummy_sha('0')
        };

        let mut bad_hex = make_case("bad-hex", "clip.wav", "calibration");
        bad_hex.audio_sha256 = Some("ABCD".to_string());
        let mut mismatch = make_case("mismatch", "clip.wav", "calibration");
        mismatch.audio_sha256 = Some(wrong_sha);
        let mut matching = make_case("matching", "clip.wav", "calibration");
        matching.audio_sha256 = Some(actual_sha);

        let dataset = DatasetManifest {
            version: "v1".to_string(),
            cases: vec![bad_hex, mismatch, matching],
        };
        let transcriber = FakeTranscriber::new(
            SpeechModel::WhisperLargeV3Turbo,
            vec![Ok(Transcription::Timed(vec![Phrase {
                text: "hello".to_string(),
                start: 0,
                end: 3_200,
            }]))],
        );
        let mut effects = FakeEffects::new(vec![Ok(voiced_samples(3_200))]);
        let meta = base_meta(&root, &out);

        let output =
            run_eval(&dataset, &meta, &transcriber, &mut effects).expect("run_eval succeeds");
        assert_eq!(
            effects.decode_plans.len(),
            1,
            "decode_audio must be called ONLY for the matching-SHA case"
        );
        assert!(
            output.predictions[0]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("invalid audio_sha256")),
            "invalid hex case must record hash error"
        );
        assert!(
            output.predictions[1]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("mismatch")),
            "mismatch case must record mismatch error"
        );
        assert_eq!(
            output.predictions[2].error, None,
            "matching-SHA case must succeed"
        );
        assert_eq!(
            output.predictions[2].text, "hello",
            "matching-SHA case must keep transcript"
        );
    }

    // ---- AC 11: WAV/M4A decoder selection & synthetic sample decoding ------

    #[test]
    fn audio_format_resolution_and_platform_decoder_plans() {
        assert_eq!(
            resolve_audio_format(Some("wav"), "clip.bin"),
            Ok(AudioFormat::Wav),
            "explicit wav resolves to Wav"
        );
        assert_eq!(
            resolve_audio_format(Some("WAV"), "clip.bin"),
            Ok(AudioFormat::Wav),
            "explicit uppercase WAV resolves to Wav"
        );
        assert_eq!(
            resolve_audio_format(Some("m4a"), "clip.bin"),
            Ok(AudioFormat::M4a),
            "explicit m4a resolves to M4a"
        );
        assert_eq!(
            resolve_audio_format(Some("M4A"), "clip.bin"),
            Ok(AudioFormat::M4a),
            "explicit uppercase M4A resolves to M4a"
        );
        assert_eq!(
            resolve_audio_format(None, "audio/clip.WAV"),
            Ok(AudioFormat::Wav),
            "inferred .WAV resolves to Wav"
        );
        assert_eq!(
            resolve_audio_format(None, "audio/clip.M4a"),
            Ok(AudioFormat::M4a),
            "inferred .M4a resolves to M4a"
        );
        for (explicit, path, label) in [
            (Some("mp3"), "clip.wav", "unsupported explicit"),
            (None, "clip.flac", "unsupported extension"),
            (None, "clip_without_ext", "missing extension"),
        ] {
            assert!(
                matches!(
                    resolve_audio_format(explicit, path),
                    Err(EvalError::Audio(_))
                ),
                "{label} must fail with EvalError::Audio"
            );
        }

        let input = Path::new("/data/sample.m4a");
        let temp = Path::new("/tmp/eval-decode-0.tmp.wav");
        assert_eq!(
            plan_decoder(AudioFormat::Wav, Platform::MacOs, input, temp),
            DecoderPlan::InProcessWav {
                input: input.to_path_buf(),
            },
            "WAV on macOS decodes in-process"
        );
        assert_eq!(
            plan_decoder(AudioFormat::Wav, Platform::Other, input, temp),
            DecoderPlan::InProcessWav {
                input: input.to_path_buf(),
            },
            "WAV on non-macOS decodes in-process"
        );
        assert_eq!(
            plan_decoder(AudioFormat::M4a, Platform::MacOs, input, temp),
            DecoderPlan::Afconvert {
                program: AFCONVERT,
                args: vec![
                    "-f".to_string(),
                    "WAVE".to_string(),
                    "-d".to_string(),
                    "LEF32@16000".to_string(),
                    "-c".to_string(),
                    "1".to_string(),
                    "/data/sample.m4a".to_string(),
                    "/tmp/eval-decode-0.tmp.wav".to_string(),
                ],
                temp_wav: temp.to_path_buf(),
            },
            "M4A on macOS selects /usr/bin/afconvert"
        );
        assert_eq!(
            plan_decoder(AudioFormat::M4a, Platform::Other, input, temp),
            DecoderPlan::Ffmpeg {
                program: FFMPEG,
                args: vec![
                    "-v".to_string(),
                    "error".to_string(),
                    "-i".to_string(),
                    "/data/sample.m4a".to_string(),
                    "-f".to_string(),
                    "f32le".to_string(),
                    "-ac".to_string(),
                    "1".to_string(),
                    "-ar".to_string(),
                    "16000".to_string(),
                    "pipe:1".to_string(),
                ],
            },
            "M4A on non-macOS selects ffmpeg emitting f32le"
        );
    }

    #[test]
    fn synthetic_pcm16_float_wav_and_raw_f32le_sample_decoders() {
        let source = vec![0.0_f32, 0.5, -0.5, 0.25];
        let pcm16_bytes = encode_wav(&source);
        let decoded_pcm16 = decode_wav_bytes(&pcm16_bytes).expect("PCM16 WAV must decode");
        assert_eq!(
            decoded_pcm16.len(),
            source.len(),
            "PCM16 WAV sample count must match"
        );
        for (got, want) in decoded_pcm16.iter().zip(&source) {
            assert!(
                (got - want).abs() < 1e-4,
                "PCM16 sample {got} must be close to {want}"
            );
        }

        let f32_wav_bytes = write_f32_wav(&source).expect("encode float32 WAV");
        let decoded_f32_wav = decode_wav_bytes(&f32_wav_bytes).expect("float32 WAV must decode");
        assert_eq!(
            decoded_f32_wav, source,
            "float32 WAV must round-trip exact samples"
        );
        assert!(
            matches!(decode_wav_bytes(b"not a wav"), Err(EvalError::Audio(_))),
            "non-WAV bytes must fail with EvalError::Audio"
        );

        let raw_f32le: Vec<u8> = source.iter().flat_map(|s| s.to_le_bytes()).collect();
        assert_eq!(
            decode_f32le_bytes(&raw_f32le),
            Ok(source),
            "raw f32le bytes must decode exact samples"
        );
        assert_eq!(
            decode_f32le_bytes(&[]),
            Ok(vec![]),
            "empty f32le bytes must decode to empty Vec"
        );
        for bad_len in [1usize, 2, 3, 5] {
            assert!(
                matches!(
                    decode_f32le_bytes(&vec![0u8; bad_len]),
                    Err(EvalError::Audio(_))
                ),
                "f32le payload of {bad_len} bytes must fail"
            );
        }
    }

    #[test]
    fn runner_passes_platform_specific_m4a_decoder_plans() {
        let (_dir, root, out) = temp_workspace();
        let m4a_path = root.join("clip.m4a");
        fs::write(&m4a_path, b"fake m4a bytes").expect("write fake m4a");
        fs::write(root.join("clip.flac"), b"fake flac").expect("write fake flac");
        let canonical_m4a = fs::canonicalize(&m4a_path).expect("canonicalize m4a");

        let dataset = DatasetManifest {
            version: "v1".to_string(),
            cases: vec![
                make_case("m4a-1", "clip.m4a", "calibration"),
                make_case("bad-fmt", "clip.flac", "calibration"),
            ],
        };

        for platform in [Platform::MacOs, Platform::Other] {
            let transcriber = FakeTranscriber::new(SpeechModel::WhisperLargeV3Turbo, vec![]);
            let mut effects = FakeEffects::new(vec![Ok(silent_samples(1_600))]);
            let mut meta = base_meta(&root, &out);
            meta.platform = platform;
            let output =
                run_eval(&dataset, &meta, &transcriber, &mut effects).expect("run_eval succeeds");
            assert_eq!(
                effects.decode_plans,
                vec![plan_decoder(
                    AudioFormat::M4a,
                    platform,
                    &canonical_m4a,
                    &out.join("eval-decode-0.tmp.wav")
                )],
                "runner must dispatch expected M4A decoder plan for {platform:?}"
            );
            assert!(
                output.predictions[1]
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("unsupported audio format")),
                "unsupported audio format must record per-case error without decoding"
            );
        }
    }

    // ---- AC 12: TranscribeHint per SpeechModel & both context formats ------

    #[test]
    fn transcribe_hint_matches_each_speech_model_and_both_context_formats() {
        assert_eq!(
            parse_context_turns(r#"["turn one", "turn two"]"#),
            vec!["turn one".to_string(), "turn two".to_string()],
            "JSON array of strings must parse as multiple turns"
        );
        assert_eq!(
            parse_context_turns("plain text\nsecond line"),
            vec!["plain text\nsecond line".to_string()],
            "plain UTF-8 context must be passed as a single turn"
        );

        let (_dir, root, out) = temp_workspace();
        fs::write(root.join("a.wav"), encode_wav(&voiced_samples(3_200))).expect("write a.wav");
        fs::write(root.join("b.wav"), encode_wav(&voiced_samples(3_200))).expect("write b.wav");
        fs::write(
            root.join("vocab.txt"),
            "# comment\n\n  Scriber  \nVortac\nParakeet\n",
        )
        .expect("write vocab.txt");
        fs::write(
            root.join("ctx_json.json"),
            r#"["We discussed Scriber.", "Check the Parakeet model."]"#,
        )
        .expect("write ctx_json.json");
        fs::write(root.join("ctx_plain.txt"), "  Plain conversation note.  ")
            .expect("write ctx_plain.txt");

        let mut c1 = make_case("with-json-ctx", "a.wav", "calibration");
        c1.vocabulary_file = Some("vocab.txt".to_string());
        c1.context_file = Some("ctx_json.json".to_string());
        let mut c2 = make_case("with-plain-ctx", "b.wav", "calibration");
        c2.vocabulary_file = Some("vocab.txt".to_string());
        c2.context_file = Some("ctx_plain.txt".to_string());

        let dataset = DatasetManifest {
            version: "v1".to_string(),
            cases: vec![c1, c2],
        };
        let expected_terms = vec![
            "Scriber".to_string(),
            "Vortac".to_string(),
            "Parakeet".to_string(),
        ];

        for model in SpeechModel::ALL {
            let transcriber = FakeTranscriber::new(
                model,
                vec![
                    Ok(Transcription::Untimed("one".to_string())),
                    Ok(Transcription::Untimed("two".to_string())),
                ],
            );
            let mut effects =
                FakeEffects::new(vec![Ok(voiced_samples(3_200)), Ok(voiced_samples(3_200))]);
            let meta = base_meta(&root, &out);

            let output =
                run_eval(&dataset, &meta, &transcriber, &mut effects).expect("run_eval succeeds");
            assert_eq!(
                output.manifest.model_id,
                model.id(),
                "manifest.model_id must default to active transcriber model {model}"
            );

            let hints = transcriber.captured_hints.borrow();
            assert_eq!(hints.len(), 2, "both cases must pass hints to {model}");
            assert_hints_for_model(model, &hints, &expected_terms);
        }
    }

    fn assert_hints_for_model(
        model: SpeechModel,
        hints: &[TranscribeHint],
        expected_terms: &[String],
    ) {
        match model {
            SpeechModel::WhisperLargeV3Turbo => {
                let expected_prompt =
                    vocabulary::prompt_for_budget(expected_terms, vocabulary::MAX_PROMPT_CHARS);
                for (i, hint) in hints.iter().enumerate() {
                    assert!(hint.terms.is_empty(), "Whisper case {i}: terms empty");
                    assert_eq!(
                        hint.prompt.as_deref(),
                        Some(expected_prompt.as_str()),
                        "Whisper case {i}: prompt matches prompt_for_budget"
                    );
                    assert_eq!(hint.context, None, "Whisper case {i}: context None");
                }
            }
            SpeechModel::ParakeetTdt06bV3 => {
                for (i, hint) in hints.iter().enumerate() {
                    assert_eq!(hint.terms, expected_terms, "Parakeet case {i}: terms match");
                    assert_eq!(hint.prompt, None, "Parakeet case {i}: prompt None");
                    assert_eq!(hint.context, None, "Parakeet case {i}: context None");
                }
            }
            SpeechModel::Qwen3Asr17b => {
                assert_eq!(hints[0].terms, expected_terms, "Qwen JSON-ctx: terms match");
                assert_eq!(hints[0].prompt, None, "Qwen JSON-ctx: prompt None");
                assert_eq!(
                    hints[0].context.as_deref(),
                    Some("We discussed Scriber.\nCheck the Parakeet model."),
                    "Qwen JSON-ctx: turns join with newline"
                );
                assert_eq!(
                    hints[1].terms, expected_terms,
                    "Qwen plain-ctx: terms match"
                );
                assert_eq!(hints[1].prompt, None, "Qwen plain-ctx: prompt None");
                assert_eq!(
                    hints[1].context.as_deref(),
                    Some("Plain conversation note."),
                    "Qwen plain-ctx: plain text trimmed"
                );
            }
        }
    }

    #[test]
    fn explicit_model_id_overrides_transcriber_active_model_for_hints_and_manifest() {
        let (_dir, root, out) = temp_workspace();
        fs::write(root.join("a.wav"), encode_wav(&voiced_samples(3_200))).expect("write a.wav");
        fs::write(root.join("vocab.txt"), "Scriber\nVortac\n").expect("write vocab.txt");

        let mut case = make_case("override", "a.wav", "calibration");
        case.vocabulary_file = Some("vocab.txt".to_string());
        let dataset = DatasetManifest {
            version: "v1".to_string(),
            cases: vec![case],
        };

        let transcriber = FakeTranscriber::new(
            SpeechModel::WhisperLargeV3Turbo,
            vec![Ok(Transcription::Untimed("override".to_string()))],
        );
        let mut effects = FakeEffects::new(vec![Ok(voiced_samples(3_200))]);
        let mut meta = base_meta(&root, &out);
        meta.model_id = Some(SpeechModel::ParakeetTdt06bV3);

        let output =
            run_eval(&dataset, &meta, &transcriber, &mut effects).expect("explicit model_id run");
        assert_eq!(
            output.manifest.model_id, "parakeet-tdt-0.6b-v3",
            "explicit model_id must appear in manifest"
        );
        assert_eq!(
            transcriber.captured_hints.borrow()[0].terms,
            vec!["Scriber".to_string(), "Vortac".to_string()],
            "explicit model_id must control hint budgets"
        );
        assert_eq!(
            transcriber.captured_hints.borrow()[0].prompt,
            None,
            "explicit Parakeet model_id must suppress Whisper prompt"
        );
    }

    // ---- AC 13: Silence skip, trailing trim, kept_transcription gating -----

    #[test]
    fn case_pipeline_skips_silence_trims_trailing_silence_and_applies_kept_transcription() {
        let (_dir, root, out) = temp_workspace();
        for name in ["s.wav", "t_phantom.wav", "u_keep.wav", "u_drop.wav"] {
            fs::write(root.join(name), encode_wav(&silent_samples(1_600))).expect("write wav");
        }

        let silent = silent_samples(16_000);
        let voiced_trailing = voiced_with_trailing_silence(16_000, 32_000);
        let expected_trimmed = trim_trailing_silence(&voiced_trailing).to_vec();
        assert_eq!(
            expected_trimmed.len(),
            24_000,
            "trimmed length must be 16_000 voiced + 8_000 padding"
        );
        let short_voiced = voiced_samples(8_000);

        let dataset = DatasetManifest {
            version: "v1".to_string(),
            cases: vec![
                make_case("silent", "s.wav", "calibration"),
                make_case("timed-phantom", "t_phantom.wav", "calibration"),
                make_case("untimed-keep", "u_keep.wav", "calibration"),
                make_case("untimed-hallucination", "u_drop.wav", "calibration"),
            ],
        };

        let transcriber = FakeTranscriber::new(
            SpeechModel::WhisperLargeV3Turbo,
            vec![
                Ok(Transcription::Timed(vec![
                    Phrase {
                        text: "Hello world.".to_string(),
                        start: 0,
                        end: 16_000,
                    },
                    Phrase {
                        text: " Thank you.".to_string(),
                        start: 16_000,
                        end: 24_000,
                    },
                ])),
                Ok(Transcription::Untimed("  Ship it.  ".to_string())),
                Ok(Transcription::Untimed("Thank you.".to_string())),
            ],
        );
        let mut effects = FakeEffects::new(vec![
            Ok(silent),
            Ok(voiced_trailing),
            Ok(short_voiced.clone()),
            Ok(short_voiced),
        ]);
        let meta = base_meta(&root, &out);

        let output =
            run_eval(&dataset, &meta, &transcriber, &mut effects).expect("run_eval succeeds");
        assert_eq!(
            transcriber.captured_samples.borrow().len(),
            3,
            "silent case must not call transcriber"
        );
        assert_eq!(
            transcriber.captured_samples.borrow()[0],
            expected_trimmed,
            "voiced case must pass trimmed PCM to transcriber"
        );

        let silent_row = &output.predictions[0];
        assert!(silent_row.skipped_silent, "silent row sets skipped_silent");
        assert_eq!(silent_row.text, "", "silent row text is empty");
        assert_eq!(silent_row.audio_ms, Some(1000.0), "silent row audio_ms");
        assert_eq!(silent_row.trimmed_audio_ms, None, "silent trimmed_audio_ms");
        assert_eq!(silent_row.decode_ms, None, "silent decode_ms");
        assert_eq!(silent_row.error, None, "silent row has no error");

        let phantom_row = &output.predictions[1];
        assert_eq!(
            phantom_row.text, "Hello world.",
            "kept_transcription must drop trailing phantom phrase over silence"
        );
        assert_eq!(phantom_row.audio_ms, Some(3000.0), "raw audio_ms");
        assert_eq!(phantom_row.trimmed_audio_ms, Some(1500.0), "trimmed ms");
        assert_eq!(phantom_row.timed, Some(true), "timed=true");
        assert_eq!(phantom_row.phrase_count, Some(2), "raw phrase_count=2");

        let untimed_keep = &output.predictions[2];
        assert_eq!(untimed_keep.text, "Ship it.", "untimed text kept");
        assert_eq!(untimed_keep.timed, Some(false), "untimed timed=false");
        assert_eq!(untimed_keep.phrase_count, None, "untimed phrase_count=None");

        let untimed_drop = &output.predictions[3];
        assert_eq!(untimed_drop.text, "", "short hallucination dropped");
        assert_eq!(untimed_drop.timed, Some(false), "dropped untimed=false");
        assert_eq!(untimed_drop.phrase_count, None, "dropped phrase_count=None");
    }

    // ---- AC 14: Warmup and cold rules --------------------------------------

    #[test]
    fn warmup_enabled_runs_once_aborts_on_failure_and_never_marks_cold() {
        let (_dir, root, out) = temp_workspace();
        fs::write(root.join("a.wav"), encode_wav(&voiced_samples(1_600))).expect("write a.wav");

        let dataset = DatasetManifest {
            version: "v1".to_string(),
            cases: vec![
                make_case("c1", "a.wav", "calibration"),
                make_case("c2", "a.wav", "calibration"),
            ],
        };

        let failing =
            FakeTranscriber::failing_warm(SpeechModel::WhisperLargeV3Turbo, "model corrupt");
        let mut fail_effects = FakeEffects::new(vec![]).with_ticks(&[100]);
        let meta = base_meta(&root, &out);
        let err = run_eval(&dataset, &meta, &failing, &mut fail_effects)
            .expect_err("warmup failure must abort run_eval");
        assert!(
            matches!(err, EvalError::Runtime(ref msg) if msg.contains("model corrupt")),
            "warmup failure must return EvalError::Runtime with cause"
        );
        assert_eq!(*failing.warm_calls.borrow(), 1, "warm called once");
        assert_eq!(
            fail_effects.decode_plans.len(),
            0,
            "no cases may decode when warmup fails"
        );

        let ok_tx = FakeTranscriber::new(
            SpeechModel::WhisperLargeV3Turbo,
            vec![
                Ok(Transcription::Untimed("first".to_string())),
                Ok(Transcription::Untimed("second".to_string())),
            ],
        );
        let mut ok_effects =
            FakeEffects::new(vec![Ok(voiced_samples(1_600)), Ok(voiced_samples(1_600))])
                .with_ticks(&[10, 45, 50, 60, 80, 90, 100, 110, 125, 130]);
        let output = run_eval(&dataset, &meta, &ok_tx, &mut ok_effects).expect("warm run succeeds");
        assert_eq!(*ok_tx.warm_calls.borrow(), 1, "warm called once");
        assert_eq!(output.manifest.warmup_ms, Some(35.0), "warmup_ms exact");
        assert!(
            output.predictions.iter().all(|row| !row.cold),
            "all rows must have cold=false when warmup ran"
        );
        assert_eq!(
            output.predictions[0].decode_ms,
            Some(20.0),
            "case 1 decode_ms"
        );
        assert_eq!(output.predictions[0].wall_ms, 40.0, "case 1 wall_ms");
        assert_eq!(
            output.predictions[1].decode_ms,
            Some(15.0),
            "case 2 decode_ms"
        );
        assert_eq!(output.predictions[1].wall_ms, 30.0, "case 2 wall_ms");
    }

    #[test]
    fn no_warmup_keeps_cold_armed_across_silent_and_failed_cases_until_first_success() {
        let (_dir, root, out) = temp_workspace();
        fs::write(root.join("a.wav"), encode_wav(&voiced_samples(1_600))).expect("write a.wav");

        let dataset = DatasetManifest {
            version: "v1".to_string(),
            cases: vec![
                make_case("silent-before", "a.wav", "calibration"),
                make_case("decode-fail", "a.wav", "calibration"),
                make_case("vad-fail", "a.wav", "calibration"),
                make_case("tx-fail", "a.wav", "calibration"),
                make_case("first-ok", "a.wav", "calibration"),
                make_case("second-ok", "a.wav", "calibration"),
            ],
        };

        let transcriber = FakeTranscriber::new(
            SpeechModel::WhisperLargeV3Turbo,
            vec![
                Err(PortError("backend hiccup".to_string())),
                Ok(Transcription::Untimed("first success".to_string())),
                Ok(Transcription::Untimed("second success".to_string())),
            ],
        );
        let mut effects = FakeEffects::new(vec![
            Ok(silent_samples(1_600)),
            Err(EvalError::Audio("corrupt input".to_string())),
            Ok(voiced_samples(1_600)),
            Ok(voiced_samples(1_600)),
            Ok(voiced_samples(1_600)),
            Ok(voiced_samples(1_600)),
        ])
        .with_vad(vec![
            Ok(None),
            Err(EvalError::Runtime("vad crash".to_string())),
            Ok(None),
            Ok(None),
            Ok(None),
        ]);

        let mut meta = base_meta(&root, &out);
        meta.no_warmup = true;

        let output =
            run_eval(&dataset, &meta, &transcriber, &mut effects).expect("no-warmup run succeeds");
        assert_eq!(*transcriber.warm_calls.borrow(), 0, "warm not called");
        assert_eq!(output.manifest.warmup_ms, None, "warmup_ms is None");

        let cold_flags: Vec<(&str, bool)> = output
            .predictions
            .iter()
            .map(|row| (row.case_id.as_str(), row.cold))
            .collect();
        assert_eq!(
            cold_flags,
            vec![
                ("silent-before", false),
                ("decode-fail", false),
                ("vad-fail", false),
                ("tx-fail", false),
                ("first-ok", true),
                ("second-ok", false),
            ],
            "cold stays armed across silent/decode/vad/transcribe errors until first success"
        );
    }

    // ---- AC 15 & AC 16: PredictionRow JSONL & EvalManifest JSON contracts --

    fn run_mixed_contract_fixture() -> EvalOutput {
        let (_dir, root, out) = temp_workspace();
        fs::write(root.join("clip.wav"), encode_wav(&voiced_samples(1_600)))
            .expect("write clip.wav");

        let dataset = DatasetManifest {
            version: "v1".to_string(),
            cases: vec![
                make_case("timed-silero", "clip.wav", "calibration"),
                make_case("untimed-plain", "clip.wav", "calibration"),
                make_case("silent-ok", "clip.wav", "calibration"),
                make_case("decode-err", "clip.wav", "calibration"),
                make_case("tx-err", "clip.wav", "calibration"),
                make_case("after-err-ok", "clip.wav", "calibration"),
            ],
        };

        let transcriber = FakeTranscriber::new(
            SpeechModel::WhisperLargeV3Turbo,
            vec![
                Ok(Transcription::Timed(vec![Phrase {
                    text: "Timed text.".to_string(),
                    start: 0,
                    end: 16_000,
                }])),
                Ok(Transcription::Untimed("Untimed text.".to_string())),
                Err(PortError("whisper failure".to_string())),
                Ok(Transcription::Timed(vec![Phrase {
                    text: "Recovered.".to_string(),
                    start: 0,
                    end: 16_000,
                }])),
            ],
        );

        let mut effects = FakeEffects::new(vec![
            Ok(voiced_samples(16_000)),
            Ok(voiced_samples(16_000)),
            Ok(silent_samples(8_000)),
            Err(EvalError::Audio("decoder failed".to_string())),
            Ok(voiced_samples(16_000)),
            Ok(voiced_samples(16_000)),
        ])
        .with_vad(vec![
            Ok(Some(vec![(0.1, 0.9), (1.2, 1.8)])),
            Ok(None),
            Ok(Some(vec![])),
            Ok(Some(vec![(0.0, 0.5)])),
            Ok(None),
        ]);

        let mut meta = base_meta(&root, &out);
        meta.split = Some(Split::Calibration);
        meta.variant = Some("f16".to_string());
        meta.scriber_dirty = true;

        run_eval(&dataset, &meta, &transcriber, &mut effects).expect("mixed fixture succeeds")
    }

    #[test]
    fn prediction_row_jsonl_pins_values_nullability_and_silero_pairs() {
        assert_eq!(
            format_predictions_jsonl(&[]).expect("format empty jsonl"),
            "",
            "empty predictions serialize to empty JSONL"
        );
        assert_eq!(samples_to_ms(16_000), 1000.0, "16_000 samples == 1000.0 ms");
        assert_eq!(
            duration_ms_f64(Duration::from_micros(1_500)),
            1.5,
            "1500 us == 1.5 ms"
        );

        let vad_defaults = default_vad_settings();
        assert_eq!(vad_defaults.name, "default", "default VAD name");
        assert!(
            (vad_defaults.threshold - 0.5).abs() < f32::EPSILON,
            "default VAD threshold"
        );
        assert_eq!(
            vad_defaults.min_silence_duration_ms, 100,
            "default VAD min_silence_duration_ms"
        );
        assert_eq!(vad_defaults.speech_pad_ms, 30, "default VAD speech_pad_ms");
        assert_eq!(
            vad_defaults.min_speech_duration_ms, 250,
            "default VAD min_speech_duration_ms"
        );

        let output = run_mixed_contract_fixture();
        let jsonl = format_predictions_jsonl(&output.predictions).expect("format jsonl");
        assert!(jsonl.ends_with('\n'), "non-empty JSONL ends with newline");
        let lines: Vec<&str> = jsonl.lines().collect();
        assert_eq!(lines.len(), 6, "one JSONL line per emitted case");

        let expected_keys: BTreeSet<&str> = [
            "case_id",
            "text",
            "audio_ms",
            "trimmed_audio_ms",
            "decode_ms",
            "wall_ms",
            "cold",
            "error",
            "skipped_silent",
            "timed",
            "phrase_count",
            "vad_spans",
        ]
        .into_iter()
        .collect();

        let rows: Vec<Value> = lines
            .iter()
            .map(|line| {
                let value: Value = serde_json::from_str(line).expect("valid JSON line");
                let keys: BTreeSet<&str> = value
                    .as_object()
                    .expect("row is object")
                    .keys()
                    .map(String::as_str)
                    .collect();
                assert_eq!(keys, expected_keys, "PredictionRow JSON keys must match");
                let _typed: PredictionRow =
                    serde_json::from_value(value.clone()).expect("round-trip PredictionRow");
                value
            })
            .collect();

        assert_timed_and_untimed_rows(&rows[0], &rows[1]);
        assert_silent_and_error_rows(&rows[2], &rows[3], &rows[4], &rows[5]);
    }

    fn assert_timed_and_untimed_rows(timed_row: &Value, untimed_row: &Value) {
        assert_eq!(timed_row["case_id"], json!("timed-silero"), "row 0 id");
        assert_eq!(timed_row["text"], json!("Timed text."), "row 0 text");
        assert_eq!(timed_row["audio_ms"], json!(1000.0), "row 0 audio_ms");
        assert_eq!(
            timed_row["trimmed_audio_ms"],
            json!(1000.0),
            "row 0 trimmed_audio_ms"
        );
        assert!(timed_row["decode_ms"].is_f64(), "row 0 decode_ms number");
        assert!(timed_row["wall_ms"].is_f64(), "row 0 wall_ms number");
        assert_eq!(timed_row["cold"], json!(false), "row 0 cold");
        assert_eq!(timed_row["error"], Value::Null, "row 0 error null");
        assert_eq!(
            timed_row["skipped_silent"],
            json!(false),
            "row 0 skipped_silent"
        );
        assert_eq!(timed_row["timed"], json!(true), "row 0 timed");
        assert_eq!(timed_row["phrase_count"], json!(1), "row 0 phrase_count");
        assert_eq!(
            timed_row["vad_spans"],
            json!([[0.1, 0.9], [1.2, 1.8]]),
            "row 0 vad_spans seconds pairs"
        );

        assert_eq!(untimed_row["timed"], json!(false), "row 1 timed=false");
        assert_eq!(
            untimed_row["phrase_count"],
            Value::Null,
            "row 1 untimed phrase_count null"
        );
        assert_eq!(
            untimed_row["vad_spans"],
            Value::Null,
            "row 1 vad_spans null when disabled"
        );
    }

    fn assert_silent_and_error_rows(
        silent_row: &Value,
        decode_err_row: &Value,
        tx_err_row: &Value,
        recovered_row: &Value,
    ) {
        assert_eq!(silent_row["text"], json!(""), "silent text empty");
        assert_eq!(silent_row["audio_ms"], json!(500.0), "silent audio_ms");
        assert_eq!(
            silent_row["trimmed_audio_ms"],
            Value::Null,
            "silent trimmed_audio_ms null"
        );
        assert_eq!(
            silent_row["decode_ms"],
            Value::Null,
            "silent decode_ms null"
        );
        assert_eq!(silent_row["error"], Value::Null, "silent error null");
        assert_eq!(silent_row["skipped_silent"], json!(true), "silent flag");
        assert_eq!(silent_row["timed"], Value::Null, "silent timed null");
        assert_eq!(
            silent_row["phrase_count"],
            Value::Null,
            "silent phrase_count null"
        );
        assert_eq!(silent_row["vad_spans"], json!([]), "silent vad_spans empty");

        assert_eq!(decode_err_row["text"], json!(""), "decode err text empty");
        assert_eq!(
            decode_err_row["audio_ms"],
            Value::Null,
            "decode err audio_ms"
        );
        assert_eq!(
            decode_err_row["trimmed_audio_ms"],
            Value::Null,
            "decode err trimmed_audio_ms"
        );
        assert_eq!(
            decode_err_row["decode_ms"],
            Value::Null,
            "decode err decode_ms"
        );
        assert_eq!(decode_err_row["cold"], json!(false), "decode err cold");
        assert_eq!(
            decode_err_row["error"],
            json!("decoder failed"),
            "decode err message"
        );
        assert_eq!(
            decode_err_row["skipped_silent"],
            json!(false),
            "decode err skipped_silent"
        );
        assert_eq!(decode_err_row["timed"], Value::Null, "decode err timed");
        assert_eq!(
            decode_err_row["phrase_count"],
            Value::Null,
            "decode err phrase_count"
        );
        assert_eq!(
            decode_err_row["vad_spans"],
            Value::Null,
            "decode err vad_spans"
        );

        assert_eq!(tx_err_row["text"], json!(""), "tx err text empty");
        assert_eq!(tx_err_row["audio_ms"], json!(1000.0), "tx err audio_ms");
        assert_eq!(
            tx_err_row["trimmed_audio_ms"],
            json!(1000.0),
            "tx err trimmed_audio_ms"
        );
        assert_eq!(tx_err_row["decode_ms"], Value::Null, "tx err decode_ms");
        assert_eq!(
            tx_err_row["error"],
            json!("whisper failure"),
            "tx err message"
        );
        assert_eq!(tx_err_row["timed"], Value::Null, "tx err timed");
        assert_eq!(
            tx_err_row["phrase_count"],
            Value::Null,
            "tx err phrase_count"
        );
        assert_eq!(
            tx_err_row["vad_spans"],
            json!([[0.0, 0.5]]),
            "tx err preserves pre-transcribe vad_spans"
        );

        assert_eq!(
            recovered_row["text"],
            json!("Recovered."),
            "processing continues after failures"
        );
        assert_eq!(recovered_row["error"], Value::Null, "recovered error null");
    }

    #[test]
    fn manifest_json_pins_field_types_totals_and_exit_codes() {
        let output = run_mixed_contract_fixture();
        let manifest_val = serde_json::to_value(&output.manifest).expect("manifest to json");
        let actual_keys: BTreeSet<&str> = manifest_val
            .as_object()
            .expect("manifest is object")
            .keys()
            .map(String::as_str)
            .collect();
        let expected_keys: BTreeSet<&str> = [
            "scriber_commit",
            "scriber_dirty",
            "dataset_version",
            "dataset_sha256",
            "model_id",
            "model_file",
            "model_sha256",
            "split",
            "variant",
            "warmup_ms",
            "cases_total",
            "cases_ok",
            "cases_error",
            "started_at",
            "finished_at",
        ]
        .into_iter()
        .collect();
        assert_eq!(actual_keys, expected_keys, "EvalManifest JSON keys match");
        assert_eq!(
            manifest_val["scriber_commit"],
            json!("0123456789abcdef0123456789abcdef01234567"),
            "scriber_commit"
        );
        assert_eq!(manifest_val["scriber_dirty"], json!(true), "scriber_dirty");
        assert_eq!(manifest_val["dataset_version"], json!("v1"), "version");
        assert_eq!(
            manifest_val["dataset_sha256"],
            json!(dummy_sha('a')),
            "dataset_sha256"
        );
        assert_eq!(
            manifest_val["model_id"],
            json!("whisper-large-v3-turbo"),
            "model_id"
        );
        assert_eq!(
            manifest_val["model_file"],
            json!("model.gguf"),
            "model_file"
        );
        assert_eq!(
            manifest_val["model_sha256"],
            json!(dummy_sha('b')),
            "model_sha256"
        );
        assert_eq!(manifest_val["split"], json!("calibration"), "split");
        assert_eq!(manifest_val["variant"], json!("f16"), "variant");
        assert!(manifest_val["warmup_ms"].is_f64(), "warmup_ms number");
        assert_eq!(manifest_val["cases_total"], json!(6), "cases_total");
        assert_eq!(
            manifest_val["cases_ok"],
            json!(4),
            "cases_ok includes silence"
        );
        assert_eq!(manifest_val["cases_error"], json!(2), "cases_error");
        assert_eq!(
            manifest_val["started_at"],
            json!("2026-12-10T01:00:00Z"),
            "started_at"
        );
        assert_eq!(
            manifest_val["finished_at"],
            json!("2026-12-10T01:00:05Z"),
            "finished_at"
        );
        assert_eq!(
            output.manifest.exit_code(),
            2,
            "exit_code must be 2 when cases_error > 0"
        );

        let (_dir, root, out) = temp_workspace();
        fs::write(root.join("clip.wav"), encode_wav(&silent_samples(1_600)))
            .expect("write clip.wav");
        let ok_dataset = DatasetManifest {
            version: "v1".to_string(),
            cases: vec![make_case("only-silent", "clip.wav", "holdout")],
        };
        let transcriber = FakeTranscriber::new(SpeechModel::WhisperLargeV3Turbo, vec![]);
        let mut effects = FakeEffects::new(vec![Ok(silent_samples(1_600))]);
        let ok_meta = base_meta(&root, &out);
        let ok_out = run_eval(&ok_dataset, &ok_meta, &transcriber, &mut effects).expect("ok run");
        assert_eq!(ok_out.manifest.exit_code(), 0, "exit_code 0 with no errors");
        assert_eq!(ok_out.manifest.cases_total, 1, "total 1");
        assert_eq!(ok_out.manifest.cases_ok, 1, "silent counts as ok");
        assert_eq!(ok_out.manifest.cases_error, 0, "0 errors");
        let ok_json = serde_json::to_value(&ok_out.manifest).expect("manifest json");
        assert_eq!(ok_json["split"], Value::Null, "unset split is null");
        assert_eq!(ok_json["variant"], Value::Null, "unset variant is null");
    }

    #[test]
    fn resolve_provenance_handles_env_clean_dirty_missing_status_and_missing_commit() {
        assert_eq!(
            resolve_provenance(Some("deadbeef"), Some("ignored"), Some(" M file")),
            Ok(("deadbeef".to_string(), false)),
            "SCRIBER_COMMIT must set scriber_dirty=false"
        );
        assert_eq!(
            resolve_provenance(None, Some("abc123\n"), Some("")),
            Ok(("abc123".to_string(), false)),
            "clean git status must set scriber_dirty=false"
        );
        assert_eq!(
            resolve_provenance(None, Some("abc123\n"), Some(" M src/lib.rs\n")),
            Ok(("abc123".to_string(), true)),
            "dirty git status must set scriber_dirty=true"
        );
        assert_eq!(
            resolve_provenance(None, Some("abc123"), None),
            Ok(("abc123".to_string(), false)),
            "unavailable git status must default scriber_dirty=false"
        );
        assert!(
            matches!(resolve_provenance(None, None, None), Err(EvalError::Io(_))),
            "missing commit must fail with EvalError::Io"
        );
    }

    #[test]
    fn run_eval_distinguishes_disabled_empty_nonempty_and_failed_vad() {
        let (_dir, root, out) = temp_workspace();
        for name in ["disabled.wav", "empty.wav", "nonempty.wav", "failed.wav"] {
            fs::write(root.join(name), encode_wav(&voiced_samples(16_000)))
                .expect("write synthetic wav");
        }
        let dataset = DatasetManifest {
            version: "v1".to_string(),
            cases: vec![
                make_case("vad-disabled", "disabled.wav", "calibration"),
                make_case("vad-empty", "empty.wav", "calibration"),
                make_case("vad-nonempty", "nonempty.wav", "calibration"),
                make_case("vad-failed", "failed.wav", "calibration"),
            ],
        };
        let transcriber = FakeTranscriber::new(
            SpeechModel::WhisperLargeV3Turbo,
            vec![
                Ok(Transcription::Timed(vec![Phrase {
                    text: "One.".to_string(),
                    start: 0,
                    end: 16_000,
                }])),
                Ok(Transcription::Timed(vec![Phrase {
                    text: "Two.".to_string(),
                    start: 0,
                    end: 16_000,
                }])),
                Ok(Transcription::Timed(vec![Phrase {
                    text: "Three.".to_string(),
                    start: 0,
                    end: 16_000,
                }])),
            ],
        );
        let mut effects = FakeEffects::new(vec![
            Ok(voiced_samples(16_000)),
            Ok(voiced_samples(16_000)),
            Ok(voiced_samples(16_000)),
            Ok(voiced_samples(16_000)),
        ])
        .with_vad(vec![
            Ok(None),
            Ok(Some(vec![])),
            Ok(Some(vec![(0.25, 0.75)])),
            Err(EvalError::Runtime(
                "could not run VAD: bad frame".to_string(),
            )),
        ]);
        let meta = base_meta(&root, &out);
        let output =
            run_eval(&dataset, &meta, &transcriber, &mut effects).expect("run_eval succeeds");
        let rows: Vec<Value> = format_predictions_jsonl(&output.predictions)
            .expect("format jsonl")
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid json row"))
            .collect();
        assert_eq!(rows.len(), 4, "four prediction rows");
        assert_eq!(rows[0]["vad_spans"], Value::Null, "disabled VAD -> null");
        assert_eq!(rows[0]["error"], Value::Null, "disabled VAD -> ok");
        assert_eq!(rows[1]["vad_spans"], json!([]), "requested-empty VAD -> []");
        assert_eq!(rows[1]["error"], Value::Null, "requested-empty VAD -> ok");
        assert_eq!(
            rows[2]["vad_spans"],
            json!([[0.25, 0.75]]),
            "requested-nonempty VAD -> exact seconds pairs"
        );
        assert_eq!(
            rows[2]["error"],
            Value::Null,
            "requested-nonempty VAD -> ok"
        );
        assert_eq!(
            rows[3]["vad_spans"],
            Value::Null,
            "failed VAD -> null spans"
        );
        assert_eq!(
            rows[3]["error"],
            json!("could not run VAD: bad frame"),
            "failed VAD records error message"
        );
        assert_eq!(output.manifest.cases_total, 4, "total 4 cases");
        assert_eq!(output.manifest.cases_ok, 3, "3 ok cases");
        assert_eq!(output.manifest.cases_error, 1, "1 failed VAD case");
        assert_eq!(
            output.manifest.exit_code(),
            2,
            "failed VAD produces exit code 2"
        );
    }
}
