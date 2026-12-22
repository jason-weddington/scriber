//! The JSON shapes of the bridge contract (`docs/design.md`), pinned.
//!
//! `fixtures/bridge-shapes.json` is the one example of each shape. These
//! tests prove the Rust types read it and write it back byte-for-byte
//! equivalent; the frontend's mock-honesty test
//! (`apps/desktop/tests/unit/mock.spec.ts`) proves the browser mock answers
//! with the same shapes. A field renamed on either side fails one of them.

#[cfg(test)]
mod tests {
    use serde::Serialize;
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};

    use scriber_core::model::{
        Action, Download, InputDevices, LibraryEntry, Phase, Settings, Snapshot,
    };
    use scriber_core::speech::{SpeechModel, SpeechModelsInfo};
    use scriber_core::updater::{
        MAX_SAFE_JS_INTEGER, OfferedUpdate, UpdateBlocker, UpdateChannel, UpdateConfig,
        UpdateErrorKind, UpdateStatus, UpdaterAction, UpdaterSnapshot,
    };

    const FIXTURE: &str = include_str!("fixtures/bridge-shapes.json");

    fn fixture(key: &str) -> Value {
        let all: Value = serde_json::from_str(FIXTURE).unwrap();
        all.get(key).cloned().unwrap()
    }

    /// Reads the fixture's `key` as `T`, checks it is `want`, and checks that
    /// writing it back gives the fixture's JSON exactly.
    fn round_trip<T>(key: &str, want: &T)
    where
        T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        let json = fixture(key);
        let got: T = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(&got, want, "{key}: reads as the expected value");
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            json,
            "{key}: writes back unchanged"
        );
    }

    #[test]
    fn snapshot_post_processing() {
        round_trip(
            "snapshotPostProcessing",
            &Snapshot {
                revision: 5,
                phase: Phase::Transcribing,
                recorded_ms: 3_000,
                segments: 2,
                pending: 0,
                text: String::new(),
                error: None,
                notice: None,
                model_error: None,
                download: None,
                library_revision: 0,
                microphone: None,
                learned: vec![],
                partial: "First thought.\n\nSecond thought.".to_string(),
                raw_text: None,
                post_processing: true,
                requested_model: None,
                effective_model: SpeechModel::WhisperLargeV3Turbo,
            },
        );
    }

    #[test]
    fn snapshot() {
        round_trip(
            "snapshot",
            &Snapshot {
                revision: 12,
                phase: Phase::Finished,
                recorded_ms: 83_500,
                segments: 3,
                pending: 0,
                text: "First thought.\n\nSecond thought.".to_string(),
                error: None,
                notice: Some("Copied to the clipboard.".to_string()),
                model_error: None,
                download: None,
                library_revision: 3,
                microphone: Some("Jabra Evolve 65".to_string()),
                learned: vec!["tightbeam".to_string()],
                partial: "First thought.\n\nsecond thought".to_string(),
                raw_text: Some("First thought.\n\nsecond thought".to_string()),
                post_processing: false,
                requested_model: Some(SpeechModel::ParakeetTdt06bV3),
                effective_model: SpeechModel::WhisperLargeV3Turbo,
            },
        );
        round_trip(
            "snapshotFailed",
            &Snapshot {
                revision: 7,
                phase: Phase::Failed,
                recorded_ms: 4_000,
                segments: 2,
                pending: 0,
                text: String::new(),
                error: Some(
                    "Part 2 of 2 could not be transcribed: model exploded. Retry to try again."
                        .to_string(),
                ),
                notice: None,
                model_error: Some(
                    "Could not download the speech model: the connection was reset.".to_string(),
                ),
                download: None,
                library_revision: 0,
                microphone: None,
                learned: vec![],
                partial: "First thought.".to_string(),
                raw_text: None,
                post_processing: false,
                requested_model: None,
                effective_model: SpeechModel::WhisperLargeV3Turbo,
            },
        );
    }

    #[test]
    fn snapshot_downloading_and_paused() {
        round_trip(
            "snapshotDownloading",
            &Snapshot {
                revision: 1,
                phase: Phase::Idle,
                recorded_ms: 0,
                segments: 0,
                pending: 0,
                text: String::new(),
                error: None,
                notice: None,
                model_error: None,
                download: Some(Download {
                    model: SpeechModel::WhisperLargeV3Turbo,
                    received_bytes: 443_190_864,
                    total_bytes: 886_381_728,
                }),
                library_revision: 0,
                microphone: None,
                learned: vec![],
                partial: String::new(),
                raw_text: None,
                post_processing: false,
                requested_model: None,
                effective_model: SpeechModel::WhisperLargeV3Turbo,
            },
        );
        round_trip(
            "snapshotPaused",
            &Snapshot {
                revision: 4,
                phase: Phase::Paused,
                recorded_ms: 3_000,
                segments: 2,
                pending: 1,
                text: String::new(),
                error: None,
                notice: None,
                model_error: None,
                download: None,
                library_revision: 0,
                microphone: None,
                learned: vec![],
                partial: "First thought.".to_string(),
                raw_text: None,
                post_processing: false,
                requested_model: None,
                effective_model: SpeechModel::WhisperLargeV3Turbo,
            },
        );
    }

    #[test]
    fn library_entry_and_settings() {
        round_trip(
            "libraryEntry",
            &LibraryEntry {
                id: "20261026-140309".to_string(),
                title: "2026-10-26 14:03:09".to_string(),
                summary: "A note about the board.".to_string(),
            },
        );
        round_trip(
            "settings",
            &Settings {
                summaries: true,
                library_open: true,
                vocabulary: "/data/vocabulary.txt".to_string(),
                cleanup: true,
                summary_model: "gemma3:4b".to_string(),
                cleanup_model: "qwen3.8:27b-mlx".to_string(),
                library_width: 300,
                input_device: "AirPods Pro".to_string(),
                silence_split_ms: 2_500,
                keep_segments: true,
                learned_vocabulary: "/data/learned.txt".to_string(),
                model_folder: "/data/models".to_string(),
                toggle_shortcut: "Opt+Cmd+D".to_string(),
                pause_shortcut: "Opt+Cmd+P".to_string(),
                copy_sound: true,
                copy_notification: true,
                speech_model: "parakeet-tdt-0.6b-v3".to_string(),
                auto_check_updates: false,
                auto_paste: true,
            },
        );
        round_trip(
            "settingsUnset",
            &Settings {
                summaries: true,
                library_open: true,
                vocabulary: "/data/vocabulary.txt".to_string(),
                cleanup: false,
                summary_model: String::new(),
                cleanup_model: String::new(),
                library_width: 220,
                input_device: String::new(),
                silence_split_ms: 0,
                keep_segments: false,
                learned_vocabulary: "/data/learned.txt".to_string(),
                model_folder: "/data/models".to_string(),
                toggle_shortcut: "Opt+Cmd+D".to_string(),
                pause_shortcut: "Opt+Cmd+P".to_string(),
                copy_sound: true,
                copy_notification: true,
                speech_model: String::new(),
                auto_check_updates: false,
                auto_paste: false,
            },
        );
        let settings = Settings {
            summaries: true,
            library_open: true,
            vocabulary: "/data/vocabulary.txt".to_string(),
            cleanup: true,
            summary_model: "gemma3:4b".to_string(),
            cleanup_model: "qwen3.8:27b-mlx".to_string(),
            library_width: 300,
            input_device: "AirPods Pro".to_string(),
            silence_split_ms: 2_500,
            keep_segments: true,
            learned_vocabulary: "/data/learned.txt".to_string(),
            model_folder: "/data/models".to_string(),
            toggle_shortcut: "Opt+Cmd+D".to_string(),
            pause_shortcut: "Opt+Cmd+P".to_string(),
            copy_sound: true,
            copy_notification: true,
            speech_model: "parakeet-tdt-0.6b-v3".to_string(),
            auto_check_updates: true,
            auto_paste: false,
        };
        assert!(
            serde_json::to_string(&settings)
                .unwrap()
                .ends_with(r#""keepSegments":true,"learnedVocabulary":"/data/learned.txt","modelFolder":"/data/models","toggleShortcut":"Opt+Cmd+D","pauseShortcut":"Opt+Cmd+P","copySound":true,"copyNotification":true,"speechModel":"parakeet-tdt-0.6b-v3","autoCheckUpdates":true,"autoPaste":false}"#),
            "camelCase, last key"
        );
    }

    #[test]
    fn input_devices() {
        round_trip(
            "inputDevices",
            &InputDevices {
                default_device: Some("Jabra Evolve 65".to_string()),
                others: vec![
                    "AirPods Pro".to_string(),
                    "MacBook Pro Microphone".to_string(),
                ],
            },
        );
        round_trip(
            "inputDevicesNone",
            &InputDevices {
                default_device: None,
                others: vec![],
            },
        );
        let (extra, missing) = altered("inputDevices", "others");
        assert!(
            serde_json::from_value::<InputDevices>(extra).is_err(),
            "input devices: unknown field"
        );
        assert!(
            serde_json::from_value::<InputDevices>(missing).is_err(),
            "input devices: missing others"
        );
        let (_, no_default) = altered("inputDevices", "defaultDevice");
        assert_eq!(
            serde_json::from_value::<InputDevices>(no_default)
                .unwrap()
                .default_device,
            None,
            "a missing defaultDevice reads as none"
        );
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn input_devices_are_listed_once_sorted_without_the_default() {
        let jabra = InputDevices::new(
            Some("Jabra Evolve 65".to_string()),
            [
                "MacBook Pro Microphone",
                "Jabra Evolve 65",
                "AirPods Pro",
                "AirPods Pro",
                "",
            ]
            .map(String::from),
        );
        assert_eq!(
            jabra.default_device.as_deref(),
            Some("Jabra Evolve 65"),
            "default kept"
        );
        assert_eq!(
            jabra.others,
            names(&["AirPods Pro", "MacBook Pro Microphone"]),
            "no default, no empty, no duplicate"
        );
        assert_eq!(
            InputDevices::new(None, ["zed", "Apple", "banana"].map(String::from)).others,
            names(&["Apple", "banana", "zed"]),
            "case-insensitive order"
        );
        assert_eq!(
            InputDevices::new(None, ["mic", "Mic", "mic"].map(String::from)).others,
            names(&["Mic", "mic"]),
            "ties by byte order, then once each"
        );
        assert_eq!(
            InputDevices::new(Some(String::new()), ["Mic".to_string()]),
            InputDevices {
                default_device: None,
                others: names(&["Mic"]),
            },
            "an empty default is none"
        );
    }

    /// The fixture's `key` with `extra` added, and with `drop` removed.
    fn altered(key: &str, drop: &str) -> (Value, Value) {
        let mut extra = fixture(key);
        let _: Option<Value> = extra
            .as_object_mut()
            .unwrap()
            .insert("extra".to_string(), json!(1));
        let mut missing = fixture(key);
        let _: Option<Value> = missing.as_object_mut().unwrap().remove(drop);
        (extra, missing)
    }

    #[test]
    fn library_entry_and_settings_refuse_unknown_and_missing_fields() {
        let (extra, missing) = altered("libraryEntry", "summary");
        assert!(
            serde_json::from_value::<LibraryEntry>(extra).is_err(),
            "entry: unknown field"
        );
        assert!(
            serde_json::from_value::<LibraryEntry>(missing).is_err(),
            "entry: missing field"
        );
        let (settings_extra, settings_missing) = altered("settings", "libraryOpen");
        assert!(
            serde_json::from_value::<Settings>(settings_extra).is_err(),
            "settings: unknown field"
        );
        assert!(
            serde_json::from_value::<Settings>(settings_missing).is_err(),
            "settings: missing field"
        );
        let (_, no_vocabulary) = altered("settings", "vocabulary");
        assert!(
            serde_json::from_value::<Settings>(no_vocabulary).is_err(),
            "settings: missing vocabulary"
        );
        let (_, no_cleanup) = altered("settings", "cleanup");
        assert!(
            serde_json::from_value::<Settings>(no_cleanup).is_err(),
            "settings: missing cleanup"
        );
        let (_, no_summary_model) = altered("settings", "summaryModel");
        assert!(
            serde_json::from_value::<Settings>(no_summary_model).is_err(),
            "settings: missing summaryModel"
        );
        let (_, no_cleanup_model) = altered("settings", "cleanupModel");
        assert!(
            serde_json::from_value::<Settings>(no_cleanup_model).is_err(),
            "settings: missing cleanupModel"
        );
        let (_, no_library_width) = altered("settings", "libraryWidth");
        assert!(
            serde_json::from_value::<Settings>(no_library_width).is_err(),
            "settings: missing libraryWidth"
        );
        let (_, no_input_device) = altered("settings", "inputDevice");
        assert!(
            serde_json::from_value::<Settings>(no_input_device).is_err(),
            "settings: missing inputDevice"
        );
        let (_, no_speech_model) = altered("settings", "speechModel");
        assert_eq!(
            serde_json::from_value::<Settings>(no_speech_model)
                .unwrap()
                .speech_model,
            "",
            "settings: omitted speechModel defaults to Automatic"
        );
        let mut no_speech_with_extra = fixture("settings");
        let _: Option<Value> = no_speech_with_extra
            .as_object_mut()
            .unwrap()
            .remove("speechModel");
        let _: Option<Value> = no_speech_with_extra
            .as_object_mut()
            .unwrap()
            .insert("unknownField".to_string(), json!("x"));
        assert!(
            serde_json::from_value::<Settings>(no_speech_with_extra).is_err(),
            "settings: omitting speechModel still refuses unrelated unknown fields"
        );
        for bad in [json!(300.5), json!(-1)] {
            let mut settings = fixture("settings");
            let _: Option<Value> = settings
                .as_object_mut()
                .unwrap()
                .insert("libraryWidth".to_string(), bad.clone());
            assert!(
                serde_json::from_value::<Settings>(settings).is_err(),
                "settings: libraryWidth {bad}"
            );
        }
    }

    #[test]
    fn settings_auto_paste_defaults_on_omission_and_refuses_wrong_types() {
        let (_, omitted) = altered("settings", "autoPaste");
        let defaulted: Settings = serde_json::from_value(omitted).unwrap();
        assert_eq!(serde_json::to_value(defaulted).unwrap()["autoPaste"], false);
        for bad in [json!("true"), json!(1), json!(null), json!([]), json!({})] {
            let mut settings = fixture("settings");
            settings["autoPaste"] = bad;
            assert!(serde_json::from_value::<Settings>(settings).is_err());
        }
    }

    #[test]
    fn settings_auto_check_updates_defaults_on_omission_and_refuses_wrong_types() {
        let (_, no_auto_check) = altered("settings", "autoCheckUpdates");
        assert!(
            !serde_json::from_value::<Settings>(no_auto_check)
                .unwrap()
                .auto_check_updates,
            "settings: omitted autoCheckUpdates defaults to false"
        );
        let mut no_auto_check_with_extra = fixture("settings");
        let _: Option<Value> = no_auto_check_with_extra
            .as_object_mut()
            .unwrap()
            .remove("autoCheckUpdates");
        let _: Option<Value> = no_auto_check_with_extra
            .as_object_mut()
            .unwrap()
            .insert("unknownField".to_string(), json!("x"));
        assert!(
            serde_json::from_value::<Settings>(no_auto_check_with_extra).is_err(),
            "settings: omitting autoCheckUpdates still refuses unrelated unknown fields"
        );
        for bad in [json!("true"), json!(1), json!(null), json!([]), json!({})] {
            let mut settings = fixture("settings");
            let _: Option<Value> = settings
                .as_object_mut()
                .unwrap()
                .insert("autoCheckUpdates".to_string(), bad.clone());
            assert!(
                serde_json::from_value::<Settings>(settings).is_err(),
                "settings: autoCheckUpdates wrong type {bad}"
            );
        }
    }

    #[test]
    fn every_phase_is_its_lowercase_name() {
        for (phase, name) in [
            (Phase::Idle, "idle"),
            (Phase::Ready, "ready"),
            (Phase::Recording, "recording"),
            (Phase::Paused, "paused"),
            (Phase::Transcribing, "transcribing"),
            (Phase::Finished, "finished"),
            (Phase::Failed, "failed"),
        ] {
            assert_eq!(serde_json::to_value(phase).unwrap(), json!(name), "{name}");
        }
    }

    #[test]
    fn every_action_is_its_camel_case_name() {
        for (action, name) in [
            (Action::New, "new"),
            (Action::Record, "record"),
            (Action::Pause, "pause"),
            (Action::Resume, "resume"),
            (Action::Done, "done"),
            (Action::Discard, "discard"),
            (Action::Retry, "retry"),
            (Action::Copy, "copy"),
            (Action::Accept, "accept"),
            (Action::DownloadModel, "downloadModel"),
            (Action::UndoLearn, "undoLearn"),
        ] {
            assert_eq!(serde_json::to_value(action).unwrap(), json!(name), "{name}");
            assert_eq!(
                serde_json::from_value::<Action>(json!(name)).unwrap(),
                action,
                "{name} reads back"
            );
        }
        assert!(
            serde_json::from_value::<Action>(json!("Pause")).is_err(),
            "names are exact"
        );
    }

    #[test]
    fn unknown_fields_are_refused() {
        let mut snapshot = fixture("snapshot");
        let _: Option<Value> = snapshot
            .as_object_mut()
            .unwrap()
            .insert("extra".to_string(), json!(1));
        assert!(
            serde_json::from_value::<Snapshot>(snapshot).is_err(),
            "a field the contract does not name is an error, not dropped"
        );
    }

    #[test]
    fn missing_fields_are_refused() {
        assert!(
            serde_json::from_value::<Snapshot>(json!({ "phase": "idle", "recordedMs": 0 }))
                .is_err(),
            "every field is required"
        );
        let (_, no_partial) = altered("snapshot", "partial");
        assert!(
            serde_json::from_value::<Snapshot>(no_partial).is_err(),
            "a missing partial is refused"
        );
        let (_, no_post) = altered("snapshot", "postProcessing");
        assert!(
            serde_json::from_value::<Snapshot>(no_post).is_err(),
            "a missing postProcessing is refused"
        );
        let (_, no_raw) = altered("snapshot", "rawText");
        assert_eq!(
            serde_json::from_value::<Snapshot>(no_raw).unwrap().raw_text,
            None,
            "a missing rawText reads as none"
        );
        let (_, no_effective) = altered("snapshot", "effectiveModel");
        assert!(
            serde_json::from_value::<Snapshot>(no_effective).is_err(),
            "a missing effectiveModel is refused"
        );
        let (_, no_requested) = altered("snapshot", "requestedModel");
        assert_eq!(
            serde_json::from_value::<Snapshot>(no_requested)
                .unwrap()
                .requested_model,
            None,
            "a missing requestedModel reads as Automatic (None)"
        );
        let mut dl_missing_model = fixture("snapshotDownloading");
        let _: Option<Value> = dl_missing_model
            .get_mut("download")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("model");
        assert!(
            serde_json::from_value::<Snapshot>(dl_missing_model).is_err(),
            "a missing download.model is refused"
        );
        let mut dl_extra_field = fixture("snapshotDownloading");
        let _: Option<Value> = dl_extra_field
            .get_mut("download")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("extra".to_string(), json!(1));
        assert!(
            serde_json::from_value::<Snapshot>(dl_extra_field).is_err(),
            "an unknown field in download is refused"
        );
    }

    #[test]
    fn speech_models_info_fixture_and_round_trip() {
        let json = fixture("speechModelsInfo");
        let models = json.get("models").unwrap().as_array().unwrap();
        assert_eq!(models.len(), 3, "three catalog entries in fixture");
        assert_eq!(
            models[0].get("id"),
            Some(&json!("parakeet-tdt-0.6b-v3")),
            "fixture row 0 id"
        );
        assert_eq!(
            models[0].get("filename"),
            Some(&json!("parakeet-tdt-0.6b-v3-Q8_0.gguf")),
            "fixture row 0 filename"
        );
        assert_eq!(
            models[0].get("bytes"),
            Some(&json!(739_508_576_u64)),
            "fixture row 0 bytes"
        );
        assert_eq!(
            models[0].get("sha256"),
            Some(&json!(
                "5859f77944efcd8eafa23a6350731960b2b55b2203df51f319665c807d802cc7"
            )),
            "fixture row 0 sha256"
        );
        assert_eq!(
            models[1].get("id"),
            Some(&json!("qwen3-asr-1.7b")),
            "fixture row 1 id"
        );
        assert_eq!(
            models[1].get("bytes"),
            Some(&json!(2_185_030_624_u64)),
            "fixture row 1 bytes"
        );
        assert_eq!(
            models[1].get("timing"),
            Some(&json!("untimed")),
            "fixture row 1 timing"
        );
        assert_eq!(
            models[1].get("hints"),
            Some(&json!("vocabularyAndContext")),
            "fixture row 1 hints"
        );
        assert_eq!(
            models[2].get("id"),
            Some(&json!("whisper-large-v3-turbo")),
            "fixture row 2 id"
        );
        assert_eq!(
            models[2].get("filename"),
            Some(&json!("whisper-large-v3-turbo-Q8_0.gguf")),
            "fixture row 2 filename"
        );
        assert_eq!(
            models[2].get("bytes"),
            Some(&json!(886_381_728_u64)),
            "fixture row 2 bytes"
        );
        assert_eq!(
            models[2].get("sha256"),
            Some(&json!(
                "257aa7ec9121c22c167d5e2c49e3e76b4ba0e6e27ebc13074eba0a80f8190220"
            )),
            "fixture row 2 sha256"
        );
        assert_eq!(
            models[2].get("url"),
            Some(&json!(
                "https://huggingface.co/handy-computer/whisper-large-v3-turbo-gguf/resolve/main/whisper-large-v3-turbo-Q8_0.gguf"
            )),
            "fixture row 2 url"
        );
        assert_eq!(
            models[2].get("languages"),
            Some(&json!("99 languages")),
            "fixture row 2 languages"
        );
        assert_eq!(
            models[2].get("licence"),
            Some(&json!("MIT")),
            "fixture row 2 licence"
        );
        assert_eq!(
            json.get("installed"),
            Some(&json!(["parakeet-tdt-0.6b-v3", "whisper-large-v3-turbo"])),
            "fixture verified subset"
        );

        round_trip(
            "speechModelsInfo",
            &SpeechModelsInfo::new([
                SpeechModel::ParakeetTdt06bV3,
                SpeechModel::WhisperLargeV3Turbo,
            ]),
        );
    }

    #[test]
    fn speech_models_info_strict_fields_and_model_ids() {
        let (extra, missing) = altered("speechModelsInfo", "installed");
        assert!(
            serde_json::from_value::<SpeechModelsInfo>(extra).is_err(),
            "speechModelsInfo refuses unknown fields"
        );
        assert!(
            serde_json::from_value::<SpeechModelsInfo>(missing).is_err(),
            "speechModelsInfo refuses missing installed"
        );

        let (_, no_models) = altered("speechModelsInfo", "models");
        assert!(
            serde_json::from_value::<SpeechModelsInfo>(no_models).is_err(),
            "speechModelsInfo refuses missing models"
        );

        for (model, id) in [
            (SpeechModel::ParakeetTdt06bV3, "parakeet-tdt-0.6b-v3"),
            (SpeechModel::Qwen3Asr17b, "qwen3-asr-1.7b"),
            (SpeechModel::WhisperLargeV3Turbo, "whisper-large-v3-turbo"),
        ] {
            assert_eq!(serde_json::to_value(model).unwrap(), json!(id), "{id}");
            assert_eq!(
                serde_json::from_value::<SpeechModel>(json!(id)).unwrap(),
                model,
                "{id} reads back"
            );
        }
        assert!(
            serde_json::from_value::<SpeechModel>(json!("unknown-model")).is_err(),
            "unknown speech model id is refused"
        );
    }

    fn stable_config() -> UpdateConfig {
        UpdateConfig {
            channel: UpdateChannel::Stable,
            installed_version: "0.21.0".to_string(),
            installed_build: "30".to_string(),
        }
    }

    fn preview_config() -> UpdateConfig {
        UpdateConfig {
            channel: UpdateChannel::Preview,
            installed_version: "0.22.0-preview.1".to_string(),
            installed_build: "80".to_string(),
        }
    }

    #[test]
    fn updater_wire_shapes_round_trip_literal_fixtures() {
        round_trip("updateConfig", &stable_config());
        round_trip("updateConfigPreview", &preview_config());
        round_trip("updateStatusUnconfigured", &UpdateStatus::Unconfigured);
        round_trip(
            "updateStatusIdle",
            &UpdateStatus::Idle {
                config: stable_config(),
                last_successful_check: None,
            },
        );
        round_trip(
            "updateStatusChecking",
            &UpdateStatus::Checking {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
            },
        );
        round_trip(
            "updateStatusUpToDate",
            &UpdateStatus::UpToDate {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
            },
        );
        round_trip(
            "updateStatusAvailable",
            &UpdateStatus::Available {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
                version: "0.21.1".to_string(),
                build: "31".to_string(),
                release_notes: Some("Fixes microphone fallback after sleep.".to_string()),
            },
        );
        round_trip(
            "updateStatusAvailableNoNotes",
            &UpdateStatus::Available {
                config: preview_config(),
                last_successful_check: Some(1_776_000_000),
                version: "0.22.0-preview.2".to_string(),
                build: "81".to_string(),
                release_notes: None,
            },
        );
        round_trip(
            "updateStatusDownloading",
            &UpdateStatus::Downloading {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
                bytes_downloaded: 12_582_912,
                bytes_total: Some(52_428_800),
            },
        );
        round_trip(
            "updateStatusDownloadingUnknownTotal",
            &UpdateStatus::Downloading {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
                bytes_downloaded: 12_582_912,
                bytes_total: None,
            },
        );
    }

    #[test]
    fn updater_terminal_and_error_shapes_round_trip_literal_fixtures() {
        round_trip(
            "updateStatusVerifying",
            &UpdateStatus::Verifying {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
            },
        );
        round_trip(
            "updateStatusReadyToRestart",
            &UpdateStatus::ReadyToRestart {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
            },
        );
        round_trip(
            "updateStatusBlocked",
            &UpdateStatus::Blocked {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
                blockers: vec![
                    UpdateBlocker::ActiveRecording,
                    UpdateBlocker::PausedSession,
                    UpdateBlocker::Transcription,
                    UpdateBlocker::SpeechModelDownload,
                    UpdateBlocker::LibraryAudioEncode,
                    UpdateBlocker::LibraryTitleSummary,
                    UpdateBlocker::SpeechModelLifecycle,
                    UpdateBlocker::FlushFailed,
                ],
            },
        );
        round_trip(
            "updateStatusInstalling",
            &UpdateStatus::Installing {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
            },
        );
        round_trip(
            "updateStatusErrorCheckHint",
            &UpdateStatus::Error {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
                kind: UpdateErrorKind::Check,
                local_network_hint_eligible: true,
            },
        );
        round_trip(
            "updateStatusErrorCheckNoHint",
            &UpdateStatus::Error {
                config: stable_config(),
                last_successful_check: None,
                kind: UpdateErrorKind::Check,
                local_network_hint_eligible: false,
            },
        );
        round_trip(
            "updateStatusErrorDownload",
            &UpdateStatus::Error {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
                kind: UpdateErrorKind::Download,
                local_network_hint_eligible: false,
            },
        );
        round_trip(
            "updateStatusErrorVerify",
            &UpdateStatus::Error {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
                kind: UpdateErrorKind::Verify,
                local_network_hint_eligible: false,
            },
        );
        round_trip(
            "updateStatusErrorSwap",
            &UpdateStatus::Error {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
                kind: UpdateErrorKind::Swap,
                local_network_hint_eligible: false,
            },
        );
        round_trip(
            "updateStatusErrorRelaunch",
            &UpdateStatus::Error {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
                kind: UpdateErrorKind::Relaunch,
                local_network_hint_eligible: false,
            },
        );
    }

    #[test]
    fn updater_enums_wire_strings_are_exact() {
        for (channel, wire) in [
            (UpdateChannel::Stable, "stable"),
            (UpdateChannel::Preview, "preview"),
        ] {
            assert_eq!(
                serde_json::to_value(channel).unwrap(),
                json!(wire),
                "{wire}"
            );
            assert_eq!(
                serde_json::from_value::<UpdateChannel>(json!(wire)).unwrap(),
                channel,
                "{wire} reads back"
            );
        }
        assert!(
            serde_json::from_value::<UpdateChannel>(json!("Stable")).is_err(),
            "channel wire strings are exact"
        );

        for (kind, wire) in [
            (UpdateErrorKind::Check, "check"),
            (UpdateErrorKind::Download, "download"),
            (UpdateErrorKind::Verify, "verify"),
            (UpdateErrorKind::Swap, "swap"),
            (UpdateErrorKind::Relaunch, "relaunch"),
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), json!(wire), "{wire}");
            assert_eq!(
                serde_json::from_value::<UpdateErrorKind>(json!(wire)).unwrap(),
                kind,
                "{wire} reads back"
            );
        }
        assert!(
            serde_json::from_value::<UpdateErrorKind>(json!("network")).is_err(),
            "unknown error kind is refused"
        );

        for (blocker, wire) in [
            (UpdateBlocker::ActiveRecording, "activeRecording"),
            (UpdateBlocker::PausedSession, "pausedSession"),
            (UpdateBlocker::Transcription, "transcription"),
            (UpdateBlocker::SpeechModelDownload, "speechModelDownload"),
            (UpdateBlocker::LibraryAudioEncode, "libraryAudioEncode"),
            (UpdateBlocker::LibraryTitleSummary, "libraryTitleSummary"),
            (UpdateBlocker::SpeechModelLifecycle, "speechModelLifecycle"),
            (UpdateBlocker::FlushFailed, "flushFailed"),
        ] {
            assert_eq!(
                serde_json::to_value(blocker).unwrap(),
                json!(wire),
                "{wire}"
            );
            assert_eq!(
                serde_json::from_value::<UpdateBlocker>(json!(wire)).unwrap(),
                blocker,
                "{wire} reads back"
            );
        }
        assert!(
            serde_json::from_value::<UpdateBlocker>(json!("unknownBlocker")).is_err(),
            "unknown blocker is refused"
        );
    }

    #[test]
    fn updater_omitted_nullables_and_safe_integer_boundaries() {
        let (_, idle_no_ts) = altered("updateStatusIdle", "lastSuccessfulCheck");
        let parsed_idle: UpdateStatus = serde_json::from_value(idle_no_ts).unwrap();
        assert_eq!(
            parsed_idle,
            UpdateStatus::Idle {
                config: stable_config(),
                last_successful_check: None,
            },
            "omitted lastSuccessfulCheck reads as None"
        );
        assert_eq!(
            serde_json::to_value(&parsed_idle)
                .unwrap()
                .get("lastSuccessfulCheck"),
            Some(&Value::Null),
            "absent lastSuccessfulCheck emits null"
        );

        let (_, avail_no_notes) = altered("updateStatusAvailableNoNotes", "releaseNotes");
        let parsed_avail: UpdateStatus = serde_json::from_value(avail_no_notes).unwrap();
        assert_eq!(
            parsed_avail,
            UpdateStatus::Available {
                config: preview_config(),
                last_successful_check: Some(1_776_000_000),
                version: "0.22.0-preview.2".to_string(),
                build: "81".to_string(),
                release_notes: None,
            },
            "omitted releaseNotes reads as None"
        );
        assert_eq!(
            serde_json::to_value(&parsed_avail)
                .unwrap()
                .get("releaseNotes"),
            Some(&Value::Null),
            "absent releaseNotes emits null"
        );

        let (_, dl_no_total) = altered("updateStatusDownloadingUnknownTotal", "bytesTotal");
        let parsed_dl: UpdateStatus = serde_json::from_value(dl_no_total).unwrap();
        assert_eq!(
            parsed_dl,
            UpdateStatus::Downloading {
                config: stable_config(),
                last_successful_check: Some(1_776_000_000),
                bytes_downloaded: 12_582_912,
                bytes_total: None,
            },
            "omitted bytesTotal reads as None"
        );
        assert_eq!(
            serde_json::to_value(&parsed_dl).unwrap().get("bytesTotal"),
            Some(&Value::Null),
            "absent bytesTotal emits null"
        );

        assert_eq!(
            MAX_SAFE_JS_INTEGER,
            (1_u64 << 53) - 1,
            "MAX_SAFE_JS_INTEGER"
        );
        let max_safe = MAX_SAFE_JS_INTEGER;
        let big = UpdateStatus::Downloading {
            config: stable_config(),
            last_successful_check: Some(max_safe),
            bytes_downloaded: max_safe,
            bytes_total: Some(max_safe),
        };
        let encoded = serde_json::to_value(&big).unwrap();
        assert_eq!(
            serde_json::from_value::<UpdateStatus>(encoded).unwrap(),
            big,
            "JS MAX_SAFE_INTEGER round-trips losslessly"
        );
        for field in ["lastSuccessfulCheck", "bytesDownloaded", "bytesTotal"] {
            let mut too_big = fixture("updateStatusDownloading");
            let _: Option<Value> = too_big
                .as_object_mut()
                .unwrap()
                .insert(field.to_string(), json!(max_safe + 1));
            assert!(
                serde_json::from_value::<UpdateStatus>(too_big).is_err(),
                "downloading.{field} refuses integer above JS MAX_SAFE_INTEGER"
            );
        }
    }

    #[test]
    fn updater_strict_unknown_missing_and_wrong_type_rejections() {
        for drop in ["channel", "installedVersion", "installedBuild"] {
            let (extra, missing) = altered("updateConfig", drop);
            assert!(
                serde_json::from_value::<UpdateConfig>(extra).is_err(),
                "updateConfig refuses unknown field"
            );
            assert!(
                serde_json::from_value::<UpdateConfig>(missing).is_err(),
                "updateConfig refuses missing {drop}"
            );
        }
        let (unconf_extra, _) = altered("updateStatusUnconfigured", "status");
        assert!(
            serde_json::from_value::<UpdateStatus>(unconf_extra).is_err(),
            "unconfigured refuses unknown fields"
        );
        for (key, required) in [
            ("updateStatusIdle", "config"),
            ("updateStatusChecking", "config"),
            ("updateStatusUpToDate", "config"),
            ("updateStatusAvailable", "version"),
            ("updateStatusAvailable", "build"),
            ("updateStatusDownloading", "bytesDownloaded"),
            ("updateStatusVerifying", "config"),
            ("updateStatusReadyToRestart", "config"),
            ("updateStatusBlocked", "blockers"),
            ("updateStatusInstalling", "config"),
            ("updateStatusErrorCheckHint", "kind"),
            ("updateStatusErrorCheckHint", "localNetworkHintEligible"),
        ] {
            let (extra, missing) = altered(key, required);
            assert!(
                serde_json::from_value::<UpdateStatus>(extra).is_err(),
                "{key} refuses unknown field"
            );
            assert!(
                serde_json::from_value::<UpdateStatus>(missing).is_err(),
                "{key} refuses missing {required}"
            );
        }

        for (key, field, bad) in [
            ("updateStatusChecking", "lastSuccessfulCheck", json!(-1)),
            ("updateStatusChecking", "lastSuccessfulCheck", json!(1.5)),
            (
                "updateStatusChecking",
                "lastSuccessfulCheck",
                json!("1776000000"),
            ),
            ("updateStatusDownloading", "bytesDownloaded", json!(-1)),
            ("updateStatusDownloading", "bytesDownloaded", json!(12.5)),
            ("updateStatusDownloading", "bytesTotal", json!(-5)),
            ("updateStatusDownloading", "bytesTotal", json!("52428800")),
            ("updateStatusAvailable", "build", json!(31)),
            ("updateStatusAvailable", "build", json!("")),
            ("updateStatusAvailable", "build", json!("0")),
            ("updateStatusAvailable", "build", json!("01")),
            ("updateStatusAvailable", "build", json!("31a")),
            ("updateStatusAvailable", "releaseNotes", json!(42)),
            (
                "updateStatusErrorCheckHint",
                "localNetworkHintEligible",
                json!("true"),
            ),
            ("updateStatusBlocked", "blockers", json!("activeRecording")),
        ] {
            let mut value = fixture(key);
            let _: Option<Value> = value
                .as_object_mut()
                .unwrap()
                .insert(field.to_string(), bad.clone());
            assert!(
                serde_json::from_value::<UpdateStatus>(value).is_err(),
                "{key}.{field} refuses {bad}"
            );
        }
        for bad in [json!(30), json!(""), json!("0"), json!("01"), json!("30a")] {
            let mut bad_cfg_build = fixture("updateConfig");
            let _: Option<Value> = bad_cfg_build
                .as_object_mut()
                .unwrap()
                .insert("installedBuild".to_string(), bad.clone());
            assert!(
                serde_json::from_value::<UpdateConfig>(bad_cfg_build).is_err(),
                "updateConfig.installedBuild refuses {bad}"
            );
        }
    }

    #[test]
    fn updater_snapshot_and_action_fixtures_round_trip() {
        let stable_offer = OfferedUpdate {
            version: "0.21.1".to_string(),
            build: "31".to_string(),
            release_notes: Some("Fixes microphone fallback after sleep.".to_string()),
        };
        let preview_offer = OfferedUpdate {
            version: "0.22.0-preview.2".to_string(),
            build: "81".to_string(),
            release_notes: None,
        };

        round_trip(
            "updaterSnapshotUnconfigured",
            &UpdaterSnapshot {
                status: UpdateStatus::Unconfigured,
                offer: None,
            },
        );
        round_trip(
            "updaterSnapshotIdle",
            &UpdaterSnapshot {
                status: UpdateStatus::Idle {
                    config: stable_config(),
                    last_successful_check: None,
                },
                offer: None,
            },
        );
        round_trip(
            "updaterSnapshotAvailable",
            &UpdaterSnapshot {
                status: UpdateStatus::Available {
                    config: stable_config(),
                    last_successful_check: Some(1_776_000_000),
                    version: stable_offer.version.clone(),
                    build: stable_offer.build.clone(),
                    release_notes: stable_offer.release_notes.clone(),
                },
                offer: Some(stable_offer.clone()),
            },
        );
        round_trip(
            "updaterSnapshotAvailableNoNotes",
            &UpdaterSnapshot {
                status: UpdateStatus::Available {
                    config: preview_config(),
                    last_successful_check: Some(1_776_000_000),
                    version: preview_offer.version.clone(),
                    build: preview_offer.build.clone(),
                    release_notes: None,
                },
                offer: Some(preview_offer),
            },
        );
        round_trip(
            "updaterSnapshotDownloading",
            &UpdaterSnapshot {
                status: UpdateStatus::Downloading {
                    config: stable_config(),
                    last_successful_check: Some(1_776_000_000),
                    bytes_downloaded: 12_582_912,
                    bytes_total: Some(52_428_800),
                },
                offer: Some(stable_offer.clone()),
            },
        );
        round_trip(
            "updaterSnapshotReadyToRestart",
            &UpdaterSnapshot {
                status: UpdateStatus::ReadyToRestart {
                    config: stable_config(),
                    last_successful_check: Some(1_776_000_000),
                },
                offer: Some(stable_offer.clone()),
            },
        );
        round_trip(
            "updaterSnapshotErrorRelaunch",
            &UpdaterSnapshot {
                status: UpdateStatus::Error {
                    config: stable_config(),
                    last_successful_check: Some(1_776_000_000),
                    kind: UpdateErrorKind::Relaunch,
                    local_network_hint_eligible: false,
                },
                offer: Some(stable_offer),
            },
        );
        round_trip(
            "updaterActions",
            &vec![
                UpdaterAction::Check,
                UpdaterAction::Download,
                UpdaterAction::Install,
            ],
        );
    }

    #[test]
    fn updater_action_wire_strings_and_rejections() {
        for (action, wire) in [
            (UpdaterAction::Check, "check"),
            (UpdaterAction::Download, "download"),
            (UpdaterAction::Install, "install"),
        ] {
            assert_eq!(serde_json::to_value(action).unwrap(), json!(wire), "{wire}");
            assert_eq!(
                serde_json::from_value::<UpdaterAction>(json!(wire)).unwrap(),
                action,
                "{wire} reads back"
            );
        }
        for bad in [
            json!("Check"),
            json!("checkNow"),
            json!("restart"),
            json!("cancel"),
            json!(""),
            json!(null),
            json!(1),
            json!({}),
        ] {
            assert!(
                serde_json::from_value::<UpdaterAction>(bad.clone()).is_err(),
                "UpdaterAction refuses {bad}"
            );
        }
    }

    #[test]
    fn updater_snapshot_strict_rejections() {
        // Required explicit nulls and unknown/missing fields on UpdaterSnapshot.
        for key in ["updaterSnapshotUnconfigured", "updaterSnapshotAvailable"] {
            let (extra, no_status) = altered(key, "status");
            assert!(
                serde_json::from_value::<UpdaterSnapshot>(extra).is_err(),
                "{key} refuses unknown envelope field"
            );
            assert!(
                serde_json::from_value::<UpdaterSnapshot>(no_status).is_err(),
                "{key} refuses missing status"
            );
            let (_, no_offer) = altered(key, "offer");
            assert!(
                serde_json::from_value::<UpdaterSnapshot>(no_offer).is_err(),
                "{key} refuses omitted offer (explicit null required)"
            );
        }

        // Required explicit null releaseNotes and unknown/missing fields on OfferedUpdate.
        for key in [
            "updaterSnapshotAvailable",
            "updaterSnapshotAvailableNoNotes",
        ] {
            for drop in ["version", "build", "releaseNotes"] {
                let mut missing = fixture(key);
                let _: Option<Value> = missing
                    .get_mut("offer")
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .remove(drop);
                assert!(
                    serde_json::from_value::<UpdaterSnapshot>(missing).is_err(),
                    "{key}.offer refuses missing {drop}"
                );
            }
            let mut extra = fixture(key);
            let _: Option<Value> = extra
                .get_mut("offer")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("extra".to_string(), json!(1));
            assert!(
                serde_json::from_value::<UpdaterSnapshot>(extra).is_err(),
                "{key}.offer refuses unknown field"
            );
        }

        // Nested invalid build values inside offer.
        for bad in [
            json!(31),
            json!(""),
            json!("0"),
            json!("01"),
            json!("31a"),
            json!(null),
        ] {
            let mut bad_offer = fixture("updaterSnapshotAvailable");
            let _: Option<Value> = bad_offer
                .get_mut("offer")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("build".to_string(), bad.clone());
            assert!(
                serde_json::from_value::<UpdaterSnapshot>(bad_offer).is_err(),
                "offer.build refuses {bad}"
            );
        }

        // Wrong wire types for envelope and offer fields.
        for (field, bad) in [
            ("status", json!("idle")),
            ("status", json!(null)),
            ("offer", json!("0.21.1")),
            ("offer", json!([])),
        ] {
            let mut bad_env = fixture("updaterSnapshotAvailable");
            let _: Option<Value> = bad_env
                .as_object_mut()
                .unwrap()
                .insert(field.to_string(), bad.clone());
            assert!(
                serde_json::from_value::<UpdaterSnapshot>(bad_env).is_err(),
                "UpdaterSnapshot.{field} refuses {bad}"
            );
        }
        for (field, bad) in [
            ("version", json!(21)),
            ("version", json!(null)),
            ("releaseNotes", json!(42)),
            ("releaseNotes", json!([])),
        ] {
            let mut bad_offer = fixture("updaterSnapshotAvailable");
            let _: Option<Value> = bad_offer
                .get_mut("offer")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert(field.to_string(), bad.clone());
            assert!(
                serde_json::from_value::<UpdaterSnapshot>(bad_offer).is_err(),
                "OfferedUpdate.{field} refuses {bad}"
            );
        }
    }
}
