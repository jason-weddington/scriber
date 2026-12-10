//! Speech model catalog, pure selection, target path resolution, and
//! third-party attributions.

#[expect(dead_code, reason = "these tests need only the fake data folder")]
mod common;

#[cfg(test)]
mod tests {
    use scriber_core::download::Source;
    use scriber_core::ports::Files as _;
    use scriber_core::speech::{
        Backend, HintBudgets, HintSupport, LanguageSupport, SelectionContext, SpeechModel,
        SpeechModelSpec, SpeechModelsInfo, Timing, TradeoffNotes, about_credits, catalog,
        select_model,
    };
    use scriber_core::store::model_path_for;

    use crate::common::FakeFiles;

    #[test]
    fn catalog_matches_pinned_specs_in_deterministic_order() {
        assert_eq!(
            SpeechModel::ALL,
            [
                SpeechModel::ParakeetTdt06bV3,
                SpeechModel::Qwen3Asr17b,
                SpeechModel::WhisperLargeV3Turbo,
            ],
            "catalog order is Parakeet, Qwen, Whisper"
        );

        let models = catalog();
        assert_eq!(
            models,
            vec![
                SpeechModelSpec {
                    id: SpeechModel::ParakeetTdt06bV3,
                    name: "Parakeet TDT 0.6B v3".to_string(),
                    filename: "parakeet-tdt-0.6b-v3-Q8_0.gguf".to_string(),
                    bytes: 739_508_576,
                    sha256: "5859f77944efcd8eafa23a6350731960b2b55b2203df51f319665c807d802cc7"
                        .to_string(),
                    url: "https://huggingface.co/handy-computer/parakeet-tdt-0.6b-v3-gguf/resolve/main/parakeet-tdt-0.6b-v3-Q8_0.gguf"
                        .to_string(),
                    languages: "25 European languages".to_string(),
                    licence: "CC-BY-4.0".to_string(),
                    timing: Timing::Timed,
                    hints: HintSupport::Vocabulary,
                    tradeoffs: TradeoffNotes {
                        accuracy: "6.3 in 100 words".to_string(),
                        size_memory: "0.7 GB, 1.1 GB".to_string(),
                        speed: "2.5× Whisper".to_string(),
                        languages: "25 European".to_string(),
                        licence: "CC BY 4.0".to_string(),
                    },
                },
                SpeechModelSpec {
                    id: SpeechModel::Qwen3Asr17b,
                    name: "Qwen3-ASR 1.7B".to_string(),
                    filename: "Qwen3-ASR-1.7B-Q8_0.gguf".to_string(),
                    bytes: 2_185_030_624,
                    sha256: "9a0d81792dfea2d5f278b8a63deb3ea6e02139ce42c2301f32ea19c4f77526b7"
                        .to_string(),
                    url: "https://huggingface.co/handy-computer/Qwen3-ASR-1.7B-gguf/resolve/main/Qwen3-ASR-1.7B-Q8_0.gguf"
                        .to_string(),
                    languages: "30 languages".to_string(),
                    licence: "Apache-2.0".to_string(),
                    timing: Timing::Untimed,
                    hints: HintSupport::VocabularyAndContext,
                    tradeoffs: TradeoffNotes {
                        accuracy: "5.6 in 100 words".to_string(),
                        size_memory: "2.2 GB, 2.9 GB".to_string(),
                        speed: "0.6× Whisper".to_string(),
                        languages: "30".to_string(),
                        licence: "Apache 2.0".to_string(),
                    },
                },
                SpeechModelSpec {
                    id: SpeechModel::WhisperLargeV3Turbo,
                    name: "Whisper large-v3-turbo".to_string(),
                    filename: "whisper-large-v3-turbo-Q8_0.gguf".to_string(),
                    bytes: 886_381_728,
                    sha256: "257aa7ec9121c22c167d5e2c49e3e76b4ba0e6e27ebc13074eba0a80f8190220"
                        .to_string(),
                    url: "https://huggingface.co/handy-computer/whisper-large-v3-turbo-gguf/resolve/main/whisper-large-v3-turbo-Q8_0.gguf"
                        .to_string(),
                    languages: "99 languages".to_string(),
                    licence: "MIT".to_string(),
                    timing: Timing::Timed,
                    hints: HintSupport::InitialPrompt,
                    tradeoffs: TradeoffNotes {
                        accuracy: "7.8 in 100 words".to_string(),
                        size_memory: "0.9 GB, 1.0 GB".to_string(),
                        speed: "Baseline".to_string(),
                        languages: "99".to_string(),
                        licence: "MIT".to_string(),
                    },
                },
            ],
            "exact catalog specs"
        );
        assert_eq!(
            SpeechModel::WhisperLargeV3Turbo.spec(),
            models[2],
            "WhisperLargeV3Turbo.spec returns the pinned Gate 1 Q8_0 artifact record"
        );
    }

    #[test]
    fn model_ids_filenames_sources_and_tradeoffs_are_consistent() {
        for (model, id, filename, languages, licence, tradeoffs) in [
            (
                SpeechModel::ParakeetTdt06bV3,
                "parakeet-tdt-0.6b-v3",
                "parakeet-tdt-0.6b-v3-Q8_0.gguf",
                "25 European languages",
                "CC-BY-4.0",
                TradeoffNotes {
                    accuracy: "6.3 in 100 words".to_string(),
                    size_memory: "0.7 GB, 1.1 GB".to_string(),
                    speed: "2.5× Whisper".to_string(),
                    languages: "25 European".to_string(),
                    licence: "CC BY 4.0".to_string(),
                },
            ),
            (
                SpeechModel::Qwen3Asr17b,
                "qwen3-asr-1.7b",
                "Qwen3-ASR-1.7B-Q8_0.gguf",
                "30 languages",
                "Apache-2.0",
                TradeoffNotes {
                    accuracy: "5.6 in 100 words".to_string(),
                    size_memory: "2.2 GB, 2.9 GB".to_string(),
                    speed: "0.6× Whisper".to_string(),
                    languages: "30".to_string(),
                    licence: "Apache 2.0".to_string(),
                },
            ),
            (
                SpeechModel::WhisperLargeV3Turbo,
                "whisper-large-v3-turbo",
                "whisper-large-v3-turbo-Q8_0.gguf",
                "99 languages",
                "MIT",
                TradeoffNotes {
                    accuracy: "7.8 in 100 words".to_string(),
                    size_memory: "0.9 GB, 1.0 GB".to_string(),
                    speed: "Baseline".to_string(),
                    languages: "99".to_string(),
                    licence: "MIT".to_string(),
                },
            ),
        ] {
            assert_eq!(model.id(), id, "{id}: id");
            assert_eq!(model.to_string(), id, "{id}: display");
            assert_eq!(SpeechModel::from_id(id), Some(model), "{id}: from_id");
            assert_eq!(model.filename(), filename, "{id}: filename");

            let spec = model.spec();
            assert_eq!(spec.filename, filename, "{id}: spec filename");
            assert_eq!(spec.languages, languages, "{id}: top-level languages");
            assert_eq!(spec.licence, licence, "{id}: top-level licence");
            assert_eq!(
                model.source(),
                Source {
                    url: spec.url.clone(),
                    bytes: spec.bytes,
                    sha256: spec.sha256.clone(),
                },
                "{id}: pinned source"
            );

            // Mirror override keeps pinned size and SHA-256.
            let mirror_url = format!("https://mirror.example.test/{filename}");
            let mirror = model.source_with_url(mirror_url.clone());
            assert_eq!(mirror.url, mirror_url, "{id}: mirror overrides URL");
            assert_eq!(mirror.bytes, spec.bytes, "{id}: mirror keeps bytes");
            assert_eq!(mirror.sha256, spec.sha256, "{id}: mirror keeps sha256");
            assert_eq!(
                spec.source_with_url(mirror_url),
                mirror,
                "{id}: spec source_with_url matches model source_with_url"
            );

            // Exact Settings comparison facts across all five dimensions.
            assert_eq!(spec.tradeoffs, tradeoffs, "{id}: exact tradeoffs");
        }

        assert_eq!(SpeechModel::from_id(""), None, "empty id is unknown");
        assert_eq!(
            SpeechModel::from_id("ggml-large-v3-turbo"),
            None,
            "legacy filename is not a catalog id"
        );
        assert_eq!(
            SpeechModel::from_id("ParakeetTdt06bV3"),
            None,
            "variant name is not a kebab-case id"
        );
    }

    #[test]
    fn speech_models_info_orders_and_deduplicates_verified_installs() {
        let info = SpeechModelsInfo::new([
            SpeechModel::WhisperLargeV3Turbo,
            SpeechModel::ParakeetTdt06bV3,
            SpeechModel::WhisperLargeV3Turbo,
        ]);
        assert_eq!(info.models, catalog(), "full catalog");
        assert_eq!(
            info.installed,
            vec![
                SpeechModel::ParakeetTdt06bV3,
                SpeechModel::WhisperLargeV3Turbo,
            ],
            "catalog order without duplicates"
        );

        let none = SpeechModelsInfo::new([]);
        assert!(
            none.installed.is_empty(),
            "absent or unverified stays empty"
        );
    }

    #[test]
    fn selector_explicit_choice_wins_even_when_unavailable_or_unqualified() {
        let unqualified = SelectionContext {
            installed: vec![SpeechModel::WhisperLargeV3Turbo],
            backend: Backend::Unsupported,
            language: LanguageSupport::Other,
        };
        for requested in SpeechModel::ALL {
            assert_eq!(
                select_model(Some(requested), &unqualified),
                requested,
                "explicit {requested} wins over installed model and failed qualifications"
            );
        }

        let unverified_cpu = SelectionContext {
            installed: vec![],
            backend: Backend::Cpu {
                realtime_verified: false,
            },
            language: LanguageSupport::Other,
        };
        assert_eq!(
            select_model(Some(SpeechModel::Qwen3Asr17b), &unverified_cpu),
            SpeechModel::Qwen3Asr17b,
            "explicit Qwen is never silently downgraded"
        );
    }

    #[test]
    fn selector_automatic_prefers_verified_installs_in_catalog_order() {
        let unqualified = Backend::Cpu {
            realtime_verified: false,
        };

        // Single verified install is preserved even when backend/language would not pick it fresh.
        for installed in SpeechModel::ALL {
            let ctx = SelectionContext {
                installed: vec![installed],
                backend: unqualified,
                language: LanguageSupport::Other,
            };
            assert_eq!(
                select_model(None, &ctx),
                installed,
                "preserves single verified install {installed}"
            );
        }

        // Multiple verified installs tie-break in catalog order: Parakeet > Qwen > Whisper.
        let cases: &[(&[SpeechModel], SpeechModel, &str)] = &[
            (
                &[SpeechModel::WhisperLargeV3Turbo, SpeechModel::Qwen3Asr17b],
                SpeechModel::Qwen3Asr17b,
                "Qwen beats Whisper regardless of input order",
            ),
            (
                &[
                    SpeechModel::WhisperLargeV3Turbo,
                    SpeechModel::ParakeetTdt06bV3,
                ],
                SpeechModel::ParakeetTdt06bV3,
                "Parakeet beats Whisper regardless of input order",
            ),
            (
                &[SpeechModel::Qwen3Asr17b, SpeechModel::ParakeetTdt06bV3],
                SpeechModel::ParakeetTdt06bV3,
                "Parakeet beats Qwen regardless of input order",
            ),
            (
                &[
                    SpeechModel::WhisperLargeV3Turbo,
                    SpeechModel::Qwen3Asr17b,
                    SpeechModel::ParakeetTdt06bV3,
                ],
                SpeechModel::ParakeetTdt06bV3,
                "Parakeet wins when all three are installed",
            ),
        ];
        for (installed, want, label) in cases {
            let ctx = SelectionContext {
                installed: installed.to_vec(),
                backend: Backend::Unsupported,
                language: LanguageSupport::Other,
            };
            assert_eq!(select_model(None, &ctx), *want, "{label}");
        }
    }

    #[test]
    fn selector_fresh_install_picks_parakeet_only_when_both_qualifications_pass() {
        assert!(Backend::Metal.supports_parakeet(), "Metal qualifies");
        assert!(Backend::Vulkan.supports_parakeet(), "Vulkan qualifies");
        assert!(
            Backend::Cpu {
                realtime_verified: true,
            }
            .supports_parakeet(),
            "verified CPU qualifies"
        );
        assert!(
            !Backend::Cpu {
                realtime_verified: false,
            }
            .supports_parakeet(),
            "unverified CPU does not qualify"
        );
        assert!(
            !Backend::Unsupported.supports_parakeet(),
            "unsupported backend does not qualify"
        );

        for backend in [
            Backend::Metal,
            Backend::Vulkan,
            Backend::Cpu {
                realtime_verified: true,
            },
        ] {
            let ctx = SelectionContext {
                installed: vec![],
                backend,
                language: LanguageSupport::ParakeetEuropean,
            };
            assert_eq!(
                select_model(None, &ctx),
                SpeechModel::ParakeetTdt06bV3,
                "{backend:?} + European language selects Parakeet"
            );
        }

        // Each failed qualification falls back to Whisper.
        let fallbacks = [
            (
                Backend::Cpu {
                    realtime_verified: false,
                },
                LanguageSupport::ParakeetEuropean,
                "unverified CPU falls back to Whisper",
            ),
            (
                Backend::Unsupported,
                LanguageSupport::ParakeetEuropean,
                "unsupported backend falls back to Whisper",
            ),
            (
                Backend::Metal,
                LanguageSupport::Other,
                "non-European language on Metal falls back to Whisper",
            ),
            (
                Backend::Vulkan,
                LanguageSupport::Other,
                "non-European language on Vulkan falls back to Whisper",
            ),
            (
                Backend::Cpu {
                    realtime_verified: true,
                },
                LanguageSupport::Other,
                "non-European language on verified CPU falls back to Whisper",
            ),
            (
                Backend::Cpu {
                    realtime_verified: false,
                },
                LanguageSupport::Other,
                "unverified CPU and non-European language fall back to Whisper",
            ),
            (
                Backend::Unsupported,
                LanguageSupport::Other,
                "unsupported backend and non-European language fall back to Whisper",
            ),
        ];
        for (backend, language, label) in fallbacks {
            let ctx = SelectionContext {
                installed: vec![],
                backend,
                language,
            };
            assert_eq!(
                select_model(None, &ctx),
                SpeechModel::WhisperLargeV3Turbo,
                "{label}"
            );
        }
    }

    #[test]
    fn model_path_for_resolves_default_and_configured_folders() {
        let files = FakeFiles::default();
        assert_eq!(
            model_path_for(&files, SpeechModel::ParakeetTdt06bV3),
            "models/parakeet-tdt-0.6b-v3-Q8_0.gguf",
            "default Parakeet path"
        );
        assert_eq!(
            model_path_for(&files, SpeechModel::Qwen3Asr17b),
            "models/Qwen3-ASR-1.7B-Q8_0.gguf",
            "default Qwen path"
        );
        assert_eq!(
            model_path_for(&files, SpeechModel::WhisperLargeV3Turbo),
            "models/whisper-large-v3-turbo-Q8_0.gguf",
            "default Whisper GGUF path"
        );

        files
            .write("settings.json", br#"{"model_folder":"/shared/models"}"#)
            .unwrap();
        assert_eq!(
            model_path_for(&files, SpeechModel::ParakeetTdt06bV3),
            "/shared/models/parakeet-tdt-0.6b-v3-Q8_0.gguf",
            "configured Parakeet path"
        );
        assert_eq!(
            model_path_for(&files, SpeechModel::Qwen3Asr17b),
            "/shared/models/Qwen3-ASR-1.7B-Q8_0.gguf",
            "configured Qwen path"
        );
        assert_eq!(
            model_path_for(&files, SpeechModel::WhisperLargeV3Turbo),
            "/shared/models/whisper-large-v3-turbo-Q8_0.gguf",
            "configured Whisper GGUF path"
        );

        files
            .write("settings.json", br#"{"model_folder":"/shared/models/"}"#)
            .unwrap();
        assert_eq!(
            model_path_for(&files, SpeechModel::ParakeetTdt06bV3),
            "/shared/models/parakeet-tdt-0.6b-v3-Q8_0.gguf",
            "trailing slash normalized to one slash"
        );

        files
            .write("settings.json", br#"{"model_folder":"relative/models"}"#)
            .unwrap();
        assert_eq!(
            model_path_for(&files, SpeechModel::Qwen3Asr17b),
            "models/Qwen3-ASR-1.7B-Q8_0.gguf",
            "relative model_folder falls back to default"
        );
    }

    #[test]
    fn about_credits_includes_every_required_attribution() {
        let credits = about_credits();
        let required = [
            "Parakeet TDT 0.6B v3",
            "NVIDIA NeMo",
            "nvidia/parakeet-tdt-0.6b-v3",
            "CC-BY-4.0",
            "8-bit quantized GGUF (Q8_0)",
            "Qwen3-ASR-1.7B",
            "Alibaba Qwen",
            "Qwen/Qwen3-ASR-1.7B",
            "Apache-2.0",
            "Whisper large-v3-turbo",
            "OpenAI",
            "transcribe.cpp",
            "MIT",
            "SCOWL",
            "Instrument Sans",
            "Commit Mono",
            "SIL OFL 1.1",
            "Font Awesome Free",
            "Fonticons",
        ];
        for needle in required {
            assert!(
                credits.contains(needle),
                "about_credits must include {needle:?}, got:\n{credits}"
            );
        }

        let parakeet_line = credits
            .lines()
            .find(|line| line.contains("Parakeet TDT 0.6B v3"))
            .unwrap();
        assert!(
            parakeet_line.contains("NVIDIA NeMo")
                && parakeet_line.contains("CC-BY-4.0")
                && parakeet_line.contains("8-bit"),
            "Parakeet line carries NVIDIA NeMo, CC-BY-4.0, and 8-bit conversion notice"
        );

        let qwen_line = credits
            .lines()
            .find(|line| line.contains("Qwen3-ASR-1.7B"))
            .unwrap();
        assert!(
            qwen_line.contains("Alibaba Qwen")
                && qwen_line.contains("Apache-2.0")
                && qwen_line.contains("8-bit"),
            "Qwen line carries Alibaba Qwen, Apache-2.0, and 8-bit conversion notice"
        );

        let whisper_line = credits
            .lines()
            .find(|line| line.contains("Whisper large-v3-turbo"))
            .unwrap();
        assert!(
            whisper_line.contains("OpenAI") && whisper_line.contains("MIT"),
            "Whisper line carries OpenAI and MIT"
        );

        let transcribe_line = credits
            .lines()
            .find(|line| line.contains("transcribe.cpp"))
            .unwrap();
        assert!(
            transcribe_line.contains("MIT"),
            "transcribe.cpp line carries MIT"
        );

        let fonts_line = credits
            .lines()
            .find(|line| line.contains("Instrument Sans"))
            .unwrap();
        assert!(
            fonts_line.contains("Commit Mono") && fonts_line.contains("SIL OFL 1.1"),
            "fonts line carries Instrument Sans, Commit Mono, and SIL OFL 1.1"
        );

        let icons_line = credits
            .lines()
            .find(|line| line.contains("Font Awesome Free"))
            .unwrap();
        assert!(
            icons_line.contains("Fonticons") && icons_line.contains("CC-BY-4.0"),
            "icons line carries Fonticons and CC-BY-4.0"
        );
    }

    #[test]
    fn model_specs_declare_exact_hint_budgets() {
        let cases = [
            (
                SpeechModel::WhisperLargeV3Turbo,
                HintSupport::InitialPrompt,
                (Some(500), None, None),
            ),
            (
                SpeechModel::ParakeetTdt06bV3,
                HintSupport::Vocabulary,
                (None, Some(200), None),
            ),
            (
                SpeechModel::Qwen3Asr17b,
                HintSupport::VocabularyAndContext,
                (None, Some(200), Some(500)),
            ),
        ];
        for (model, support, (prompt_max, vocab_max, context_max)) in cases {
            let spec = model.spec();
            let expected = HintBudgets {
                prompt_max_chars: prompt_max,
                vocab_max_terms: vocab_max,
                context_max_chars: context_max,
            };
            assert_eq!(spec.hints, support, "{model}: hint support");
            assert_eq!(spec.hints.budgets(), expected, "{model}: support budgets");
            assert_eq!(spec.hint_budgets(), expected, "{model}: spec budgets");
            assert_eq!(
                (
                    spec.prompt_max_chars(),
                    spec.vocab_max_terms(),
                    spec.context_max_chars(),
                ),
                (prompt_max, vocab_max, context_max),
                "{model}: exact budget tuple"
            );
        }
    }
}
