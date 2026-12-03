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
        Action, Change, ChangeKind, Changes, Download, EntryEdit, EntryExport, EntryKind,
        EntryRename, EntryState, EntryStatus, InputDevices, LibraryEntry, Phase, Settings,
        Snapshot, TermAdd, TermList, TermRemove, VocabularyTerm, VocabularyView,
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
                entry_status: None,
                changes: None,
                vocabulary_view: None,
                meeting: false,
                others_error: None,
                archived: None,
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
                entry_status: Some(EntryStatus {
                    id: "20261026-140309".to_string(),
                    state: EntryState::Done,
                    text: "Saved. Learned: Tightbeam.".to_string(),
                }),
                changes: Some(Changes {
                    id: "session".to_string(),
                    parts: vec![
                        Change {
                            kind: ChangeKind::Same,
                            text: "First thought.\n\n".to_string(),
                        },
                        Change {
                            kind: ChangeKind::Deleted,
                            text: "second thought ".to_string(),
                        },
                        Change {
                            kind: ChangeKind::Inserted,
                            text: "Second thought.".to_string(),
                        },
                    ],
                }),
                vocabulary_view: Some(VocabularyView {
                    vocabulary: vec![
                        VocabularyTerm {
                            term: "Tauri".to_string(),
                            spoken: None,
                        },
                        VocabularyTerm {
                            term: "SQL".to_string(),
                            spoken: Some("sequel".to_string()),
                        },
                    ],
                    learned: vec!["tightbeam".to_string()],
                }),
                meeting: false,
                others_error: None,
                archived: Some("20261026-140309".to_string()),
            },
        );
    }

    #[test]
    fn term_edits() {
        round_trip(
            "termAdd",
            &TermAdd {
                list: TermList::Vocabulary,
                term: "SQL".to_string(),
                spoken: "sequel".to_string(),
            },
        );
        round_trip(
            "termRemove",
            &TermRemove {
                list: TermList::Learned,
                term: "tightbeam".to_string(),
            },
        );
        let (extra, missing) = altered("termAdd", "spoken");
        assert!(serde_json::from_value::<TermAdd>(extra).is_err(), "extra");
        assert!(
            serde_json::from_value::<TermAdd>(missing).is_err(),
            "spoken is required"
        );
        let (extra_term, missing_term) = altered("termRemove", "term");
        assert!(
            serde_json::from_value::<TermRemove>(extra_term).is_err(),
            "extra"
        );
        assert!(
            serde_json::from_value::<TermRemove>(missing_term).is_err(),
            "missing"
        );
        let mut view = fixture("snapshot");
        let terms = view.pointer_mut("/vocabularyView/vocabulary/0").unwrap();
        let _: Option<Value> = terms.as_object_mut().unwrap().remove("spoken");
        let read: Snapshot = serde_json::from_value(view).unwrap();
        assert_eq!(
            read.vocabulary_view.unwrap().vocabulary[0].spoken,
            None,
            "a missing spoken reads as none"
        );
        assert!(
            serde_json::from_value::<TermList>(json!("glossary")).is_err(),
            "two lists"
        );
        assert_eq!(TermList::Vocabulary.to_string(), "vocabulary");
        assert_eq!(TermList::Learned.to_string(), "learned vocabulary");
    }

    #[test]
    fn snapshot_failed_downloading_and_paused() {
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
                entry_status: None,
                changes: None,
                vocabulary_view: None,
                meeting: false,
                others_error: None,
                archived: None,
            },
        );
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
                    received_bytes: 812_277_637,
                    total_bytes: 1_624_555_275,
                }),
                library_revision: 0,
                microphone: None,
                learned: vec![],
                partial: String::new(),
                raw_text: None,
                post_processing: false,
                entry_status: None,
                changes: None,
                vocabulary_view: None,
                meeting: false,
                others_error: None,
                archived: None,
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
                entry_status: None,
                changes: None,
                vocabulary_view: None,
                meeting: true,
                others_error: Some(
                    "Others' voices are not being captured: there is no output device. Only your microphone is recording."
                        .to_string(),
                ),
                archived: None,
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
                audio: Some("audio.m4a".to_string()),
                raw: true,
                kind: EntryKind::Meeting,
                notes: Some("## Summary\nWe met.\n".to_string()),
            },
        );
    }

    #[test]
    fn a_dictation_entry() {
        round_trip(
            "libraryEntryDictation",
            &LibraryEntry {
                id: "20261026-090000".to_string(),
                title: "2026-10-26 09:00:00".to_string(),
                summary: "A dictated note.".to_string(),
                audio: None,
                raw: false,
                kind: EntryKind::Dictation,
                notes: None,
            },
        );
    }

    #[test]
    fn settings_shape() {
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
                trash_after_days: 90,
                paste_into_app: true,
                paste_permission: true,
                cleanup_backend: scriber_core::model::CleanupBackend::Claude,
                meeting_consent: true,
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
            trash_after_days: 0,
            paste_into_app: false,
            paste_permission: false,
            cleanup_backend: scriber_core::model::CleanupBackend::Ollama,
            meeting_consent: false,
        };
        assert!(
            serde_json::to_string(&settings)
                .unwrap()
                .ends_with(r#""keepSegments":true,"learnedVocabulary":"/data/learned.txt","modelFolder":"/data/models","toggleShortcut":"Opt+Cmd+D","pauseShortcut":"Opt+Cmd+P","copySound":true,"trashAfterDays":0,"pasteIntoApp":false,"pastePermission":false,"cleanupBackend":"ollama","meetingConsent":false}"#),
            "camelCase, last key"
        );
        let (_, no_trash_after) = altered("settings", "trashAfterDays");
        assert_eq!(
            serde_json::from_value::<Settings>(no_trash_after)
                .unwrap()
                .trash_after_days,
            0,
            "a client that leaves trashAfterDays out means off"
        );
        let (_, no_backend) = altered("settings", "cleanupBackend");
        assert_eq!(
            serde_json::from_value::<Settings>(no_backend)
                .unwrap()
                .cleanup_backend,
            scriber_core::model::CleanupBackend::Ollama,
            "a client that leaves cleanupBackend out means the local model"
        );
        let mut other = serde_json::to_value(&settings).unwrap();
        other["cleanupBackend"] = serde_json::json!("gpt");
        assert!(
            serde_json::from_value::<Settings>(other).is_err(),
            "the bridge refuses a backend it does not know"
        );
        for key in ["pasteIntoApp", "pastePermission"] {
            let (_, left_out) = altered("settings", key);
            let read = serde_json::from_value::<Settings>(left_out).unwrap();
            assert_eq!(
                (read.paste_into_app, read.paste_permission),
                (key != "pasteIntoApp", key != "pastePermission"),
                "a client that leaves {key} out means false"
            );
        }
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
    fn entry_rename_and_export_requests() {
        round_trip(
            "entryRename",
            &EntryRename {
                id: "20261026-140309".to_string(),
                name: "Board notes".to_string(),
            },
        );
        round_trip(
            "entryExport",
            &EntryExport {
                id: "20261026-140309".to_string(),
                path: "/Users/me/Documents/Board notes.md".to_string(),
            },
        );
        round_trip(
            "entryEdit",
            &EntryEdit {
                id: "20261026-140309".to_string(),
                text: "First thought.\n\nSecond thought.".to_string(),
            },
        );
        let (edit_extra, edit_missing) = altered("entryEdit", "text");
        assert!(
            serde_json::from_value::<EntryEdit>(edit_extra).is_err(),
            "edit: unknown field"
        );
        assert!(
            serde_json::from_value::<EntryEdit>(edit_missing).is_err(),
            "edit: missing field"
        );
        let (extra, missing) = altered("entryRename", "name");
        assert!(
            serde_json::from_value::<EntryRename>(extra).is_err(),
            "rename: unknown field"
        );
        assert!(
            serde_json::from_value::<EntryRename>(missing).is_err(),
            "rename: missing field"
        );
        let (export_extra, export_missing) = altered("entryExport", "path");
        assert!(
            serde_json::from_value::<EntryExport>(export_extra).is_err(),
            "export: unknown field"
        );
        assert!(
            serde_json::from_value::<EntryExport>(export_missing).is_err(),
            "export: missing field"
        );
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
            (Action::DeleteEntry, "deleteEntry"),
            (Action::DeleteEntries, "deleteEntries"),
            (Action::UndoDelete, "undoDelete"),
            (Action::FinishDelete, "finishDelete"),
            (Action::ShowEntry, "showEntry"),
            (Action::RenameEntry, "renameEntry"),
            (Action::ExportEntry, "exportEntry"),
            (Action::RevealEntry, "revealEntry"),
            (Action::EditEntry, "editEntry"),
            (Action::CleanEntry, "cleanEntry"),
            (Action::TranscribeEntry, "transcribeEntry"),
            (Action::ShowChanges, "showChanges"),
            (Action::OpenVocabulary, "openVocabulary"),
            (Action::CloseVocabulary, "closeVocabulary"),
            (Action::AddTerm, "addTerm"),
            (Action::RemoveTerm, "removeTerm"),
            (Action::PromoteTerm, "promoteTerm"),
            (Action::OpenAccessibility, "openAccessibility"),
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
        let (_, no_status) = altered("snapshot", "entryStatus");
        assert_eq!(
            serde_json::from_value::<Snapshot>(no_status)
                .unwrap()
                .entry_status,
            None,
            "a missing entryStatus reads as none"
        );
        let (_, no_changes) = altered("snapshot", "changes");
        assert_eq!(
            serde_json::from_value::<Snapshot>(no_changes)
                .unwrap()
                .changes,
            None,
            "a missing changes reads as none"
        );
        let (_, no_entry_raw) = altered("libraryEntry", "raw");
        assert!(
            serde_json::from_value::<LibraryEntry>(no_entry_raw).is_err(),
            "a library entry without raw is refused"
        );
        for (state, name) in [
            (EntryState::Working, "working"),
            (EntryState::Done, "done"),
            (EntryState::Failed, "failed"),
        ] {
            assert_eq!(serde_json::to_value(state).unwrap(), json!(name), "{name}");
        }
        for (kind, name) in [
            (ChangeKind::Same, "same"),
            (ChangeKind::Inserted, "inserted"),
            (ChangeKind::Deleted, "deleted"),
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), json!(name), "{name}");
        }
        let (_, no_raw) = altered("snapshot", "rawText");
        assert_eq!(
            serde_json::from_value::<Snapshot>(no_raw).unwrap().raw_text,
            None,
            "a missing rawText reads as none"
        );
    }
}
