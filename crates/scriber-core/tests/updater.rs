//! Pure timestamp-driven scheduling, safe failure classification, and
//! install-blocker evaluation tests for [`scriber_core::updater`].

#[cfg(test)]
mod tests {
    use scriber_core::model::{Download, Phase, Snapshot};
    use scriber_core::speech::SpeechModel;
    use scriber_core::updater::{
        AUTO_CHECK_INTERVAL_SECS, CheckDecision, CheckDeferReason, CheckFailure, CheckHistoryEntry,
        CheckTrigger, INITIAL_RETRY_DELAY_SECS, InstallFacts, MAX_CHECK_HISTORY,
        MAX_RETRY_DELAY_SECS, UpdateBlocker, UpdateChannel, UpdateConfig, UpdateErrorKind,
        UpdateFailure, UpdateOffer, UpdatePolicy, UpdateStatus, evaluate_blockers,
        retry_delay_secs,
    };

    fn stable_config() -> UpdateConfig {
        UpdateConfig {
            channel: UpdateChannel::Stable,
            installed_version: "0.21.0".to_string(),
            installed_build: "30".to_string(),
        }
    }

    fn base_snapshot(phase: Phase) -> Snapshot {
        Snapshot {
            revision: 1,
            phase,
            recorded_ms: 0,
            segments: 0,
            pending: 0,
            text: String::new(),
            error: None,
            notice: None,
            model_error: None,
            download: None,
            library_revision: 0,
            microphone: None,
            learned: vec![],
            partial: String::new(),
            raw_text: None,
            post_processing: false,
            requested_model: None,
            effective_model: SpeechModel::WhisperLargeV3Turbo,
        }
    }

    #[test]
    fn constants_and_retry_delay_sequence_are_pinned() {
        assert_eq!(AUTO_CHECK_INTERVAL_SECS, 86_400, "24-hour daily interval");
        assert_eq!(INITIAL_RETRY_DELAY_SECS, 300, "5-minute initial retry");
        assert_eq!(MAX_RETRY_DELAY_SECS, 3_600, "1-hour retry cap");
        assert_eq!(MAX_CHECK_HISTORY, 200, "bounded in-memory history");

        assert_eq!(retry_delay_secs(0), 0, "0 failures -> 0 delay");
        assert_eq!(retry_delay_secs(1), 300, "1st failure -> 5 min");
        assert_eq!(retry_delay_secs(2), 600, "2nd failure -> 10 min");
        assert_eq!(retry_delay_secs(3), 1_200, "3rd failure -> 20 min");
        assert_eq!(retry_delay_secs(4), 2_400, "4th failure -> 40 min");
        assert_eq!(retry_delay_secs(5), 3_600, "5th failure -> capped at 1 hr");
        assert_eq!(retry_delay_secs(6), 3_600, "6th failure -> stays at 1 hr");
        assert_eq!(retry_delay_secs(64), 3_600, "shift boundary saturates");
        assert_eq!(retry_delay_secs(65), 3_600, "past shift width saturates");
        assert_eq!(retry_delay_secs(u32::MAX), 3_600, "u32::MAX saturates");
    }

    #[test]
    fn unconfigured_build_defers_every_trigger_and_stays_unconfigured() {
        let mut policy = UpdatePolicy::new(None);
        assert_eq!(
            policy.status(),
            &UpdateStatus::Unconfigured,
            "initial status"
        );
        assert_eq!(policy.config(), None, "no config");
        assert!(!policy.check_in_flight(), "not in flight");
        assert_eq!(policy.last_successful_check(), None, "no last check");
        assert_eq!(policy.next_auto_check_at(), None, "no next deadline");
        assert_eq!(policy.consecutive_failures(), 0, "no failures");

        for trigger in [
            CheckTrigger::Timer,
            CheckTrigger::Launch,
            CheckTrigger::Wake,
            CheckTrigger::Foreground,
            CheckTrigger::Manual,
        ] {
            for auto_opt_in in [false, true] {
                assert_eq!(
                    policy.request_check(trigger, 1_000, auto_opt_in),
                    CheckDecision::Defer(CheckDeferReason::Unconfigured),
                    "{trigger:?} opt-in={auto_opt_in} defers as Unconfigured"
                );
            }
        }
        assert!(!policy.check_in_flight(), "still not in flight");
        assert_eq!(
            policy.record_up_to_date(1_000),
            UpdateStatus::Unconfigured,
            "record_up_to_date stays Unconfigured"
        );
        assert_eq!(
            policy.record_available(
                1_000,
                UpdateOffer {
                    version: "0.21.1".to_string(),
                    build: "31".to_string(),
                    release_notes: None,
                },
            ),
            UpdateStatus::Unconfigured,
            "record_available stays Unconfigured"
        );
        assert_eq!(
            policy.record_check_failure(1_000, CheckFailure::UnreachablePrivateFeed),
            UpdateStatus::Unconfigured,
            "record_check_failure stays Unconfigured"
        );
        assert_eq!(
            policy.check_history().len(),
            10,
            "all 10 defer decisions recorded"
        );
        assert_eq!(
            policy.check_history()[0],
            CheckHistoryEntry {
                trigger: CheckTrigger::Timer,
                at_secs: 1_000,
                auto_check_updates: false,
                decision: CheckDecision::Defer(CheckDeferReason::Unconfigured),
                last_successful_check: None,
                next_auto_check_at: None,
                consecutive_failures: 0,
            },
            "history records safe decision and timing facts"
        );
    }

    #[test]
    fn configured_opt_out_defers_automatic_while_manual_works_and_coalesces() {
        let cfg = stable_config();
        let mut policy = UpdatePolicy::new(Some(cfg.clone()));
        assert_eq!(policy.config(), Some(&cfg), "config stored");
        assert_eq!(
            policy.status(),
            &UpdateStatus::Idle {
                config: cfg.clone(),
                last_successful_check: None,
            },
            "configured starts Idle"
        );

        for trigger in [
            CheckTrigger::Timer,
            CheckTrigger::Launch,
            CheckTrigger::Wake,
            CheckTrigger::Foreground,
        ] {
            assert_eq!(
                policy.request_check(trigger, 500, false),
                CheckDecision::Defer(CheckDeferReason::AutoCheckDisabled),
                "{trigger:?} defers when opted out"
            );
        }
        assert!(!policy.check_in_flight(), "no check started");

        // Manual bypasses opt-in and timing; concurrent manual coalesces;
        // automatic triggers while opted out still defer as AutoCheckDisabled.
        assert_eq!(
            policy.request_check(CheckTrigger::Manual, 500, false),
            CheckDecision::Start,
            "manual starts when opted out"
        );
        assert!(policy.check_in_flight(), "check now in flight");
        assert_eq!(
            policy.status(),
            &UpdateStatus::Checking {
                config: cfg.clone(),
                last_successful_check: None,
            },
            "status becomes Checking"
        );
        assert_eq!(
            policy.request_check(CheckTrigger::Manual, 501, false),
            CheckDecision::Coalesce,
            "second manual coalesces"
        );
        assert_eq!(
            policy.request_check(CheckTrigger::Wake, 502, false),
            CheckDecision::Defer(CheckDeferReason::AutoCheckDisabled),
            "opted-out wake still defers even while manual check is in flight"
        );

        let available = policy.record_available(
            510,
            UpdateOffer {
                version: "0.21.1".to_string(),
                build: "31".to_string(),
                release_notes: Some("Bug fixes.".to_string()),
            },
        );
        assert_eq!(
            available,
            UpdateStatus::Available {
                config: cfg.clone(),
                last_successful_check: Some(510),
                version: "0.21.1".to_string(),
                build: "31".to_string(),
                release_notes: Some("Bug fixes.".to_string()),
            },
            "available status recorded"
        );
        assert!(!policy.check_in_flight(), "check finished");
        assert_eq!(policy.last_successful_check(), Some(510), "last success");
        assert_eq!(
            policy.next_auto_check_at(),
            Some(510 + AUTO_CHECK_INTERVAL_SECS),
            "daily deadline set"
        );

        // Manual bypasses the daily deadline too.
        assert_eq!(
            policy.request_check(CheckTrigger::Manual, 511, false),
            CheckDecision::Start,
            "manual bypasses daily deadline"
        );
        assert_eq!(
            policy.status(),
            &UpdateStatus::Checking {
                config: cfg,
                last_successful_check: Some(510),
            },
            "Checking preserves last_successful_check"
        );
    }

    #[test]
    fn burst_of_catchup_triggers_starts_once_and_respects_inclusive_daily_boundary() {
        let cfg = stable_config();
        let mut policy = UpdatePolicy::new(Some(cfg.clone()));

        // Initially due: a burst of Launch, Wake, Foreground, Timer, Manual starts exactly once.
        let initial_burst = [
            CheckTrigger::Launch,
            CheckTrigger::Wake,
            CheckTrigger::Foreground,
            CheckTrigger::Timer,
            CheckTrigger::Manual,
        ];
        let decisions: Vec<CheckDecision> = initial_burst
            .into_iter()
            .map(|t| policy.request_check(t, 1_000, true))
            .collect();
        assert_eq!(
            decisions,
            vec![
                CheckDecision::Start,
                CheckDecision::Coalesce,
                CheckDecision::Coalesce,
                CheckDecision::Coalesce,
                CheckDecision::Coalesce,
            ],
            "initial burst starts once and coalesces the rest"
        );
        assert_eq!(
            decisions
                .iter()
                .filter(|d| **d == CheckDecision::Start)
                .count(),
            1,
            "exact start count = 1"
        );

        let up_to_date = policy.record_up_to_date(1_010);
        assert_eq!(
            up_to_date,
            UpdateStatus::UpToDate {
                config: cfg,
                last_successful_check: Some(1_010),
            },
            "up to date recorded"
        );
        let due_at = 1_010 + AUTO_CHECK_INTERVAL_SECS;
        assert_eq!(policy.next_auto_check_at(), Some(due_at), "due at +86400");

        // Immediately after completion and 1 second before the daily deadline,
        // every automatic trigger defers with DailyDeadline.
        for t in [1_010, 1_011, due_at - 1] {
            for trigger in [
                CheckTrigger::Launch,
                CheckTrigger::Wake,
                CheckTrigger::Foreground,
                CheckTrigger::Timer,
            ] {
                assert_eq!(
                    policy.request_check(trigger, t, true),
                    CheckDecision::Defer(CheckDeferReason::DailyDeadline),
                    "{trigger:?} at {t} defers before daily deadline {due_at}"
                );
            }
        }

        // At exact due_at (inclusive boundary), a burst of catch-up triggers starts once.
        let mut starts = 0_u32;
        for trigger in [
            CheckTrigger::Wake,
            CheckTrigger::Foreground,
            CheckTrigger::Launch,
            CheckTrigger::Timer,
        ] {
            if policy.request_check(trigger, due_at, true) == CheckDecision::Start {
                starts += 1;
            }
        }
        assert_eq!(starts, 1, "inclusive boundary burst starts exactly once");
        let _done = policy.record_up_to_date(due_at + 5);
        for trigger in [
            CheckTrigger::Wake,
            CheckTrigger::Foreground,
            CheckTrigger::Launch,
        ] {
            assert_eq!(
                policy.request_check(trigger, due_at + 6, true),
                CheckDecision::Defer(CheckDeferReason::DailyDeadline),
                "post-catch-up {trigger:?} defers until next day"
            );
        }
    }

    #[test]
    fn capped_geometric_retry_sequence_preserves_last_success_and_recovers_to_daily_deadline() {
        let cfg = stable_config();
        let mut policy = UpdatePolicy::new(Some(cfg.clone()));

        // First establish a last successful check.
        assert_eq!(
            policy.request_check(CheckTrigger::Launch, 10_000, true),
            CheckDecision::Start,
            "initial start"
        );
        let _ok = policy.record_up_to_date(10_000);
        assert_eq!(policy.last_successful_check(), Some(10_000), "baseline ok");

        // Walk through 6 consecutive failures: 300, 600, 1200, 2400, 3600, 3600.
        let expected_delays = [300_u64, 600, 1_200, 2_400, 3_600, 3_600];
        let mut now = 10_000 + AUTO_CHECK_INTERVAL_SECS;

        for (index, expected_delay) in expected_delays.into_iter().enumerate() {
            assert_eq!(
                policy.request_check(CheckTrigger::Foreground, now, true),
                CheckDecision::Start,
                "attempt {} starts at {now}",
                index + 1
            );
            let failure = if index % 2 == 0 {
                CheckFailure::UnreachablePrivateFeed
            } else {
                CheckFailure::Other
            };
            let status = policy.record_check_failure(now, failure);
            assert_eq!(
                status,
                UpdateStatus::Error {
                    config: cfg.clone(),
                    last_successful_check: Some(10_000),
                    kind: UpdateErrorKind::Check,
                    local_network_hint_eligible: failure == CheckFailure::UnreachablePrivateFeed,
                },
                "failure {} returns Error and preserves last_successful_check",
                index + 1
            );
            assert_eq!(
                policy.consecutive_failures(),
                u32::try_from(index + 1).unwrap(),
                "failure streak count"
            );
            let retry_at = now + expected_delay;
            assert_eq!(
                policy.next_auto_check_at(),
                Some(retry_at),
                "retry deadline for failure {}",
                index + 1
            );

            // Just before retry deadline: automatic triggers defer with RetryDeadline.
            assert_eq!(
                policy.request_check(CheckTrigger::Wake, retry_at - 1, true),
                CheckDecision::Defer(CheckDeferReason::RetryDeadline),
                "1s before retry deadline defers as RetryDeadline"
            );
            // Manual still bypasses retry deadline; test once mid-sequence without mutating streak.
            now = retry_at;
        }

        // Manual check before a retry deadline still starts; after a failure,
        // recovery via success resets consecutive_failures and restores the 24h daily deadline.
        assert_eq!(
            policy.request_check(CheckTrigger::Timer, now, true),
            CheckDecision::Start,
            "recovery check starts at retry deadline"
        );
        let recovered_at = now + 2;
        let recovered = policy.record_up_to_date(recovered_at);
        assert_eq!(
            recovered,
            UpdateStatus::UpToDate {
                config: cfg,
                last_successful_check: Some(recovered_at),
            },
            "recovery succeeds as UpToDate"
        );
        assert_eq!(policy.consecutive_failures(), 0, "streak reset on success");
        assert_eq!(
            policy.next_auto_check_at(),
            Some(recovered_at + AUTO_CHECK_INTERVAL_SECS),
            "daily deadline restored"
        );
        assert_eq!(
            policy.request_check(CheckTrigger::Wake, recovered_at + 300, true),
            CheckDecision::Defer(CheckDeferReason::DailyDeadline),
            "after recovery, defer reason is DailyDeadline (not RetryDeadline)"
        );
        assert_eq!(
            policy.request_check(
                CheckTrigger::Wake,
                recovered_at + AUTO_CHECK_INTERVAL_SECS,
                true
            ),
            CheckDecision::Start,
            "starts again at restored daily deadline"
        );
    }

    #[test]
    fn failure_without_prior_success_and_manual_bypass_and_saturation_and_history_cap() {
        let cfg = stable_config();
        let mut policy = UpdatePolicy::new(Some(cfg.clone()));

        // Failure before any prior success keeps last_successful_check as None.
        assert_eq!(
            policy.request_check(CheckTrigger::Launch, 100, true),
            CheckDecision::Start,
            "initial check starts"
        );
        let err = policy.record_check_failure(100, CheckFailure::Other);
        assert_eq!(
            err,
            UpdateStatus::Error {
                config: cfg,
                last_successful_check: None,
                kind: UpdateErrorKind::Check,
                local_network_hint_eligible: false,
            },
            "first failure preserves None and never reports UpToDate"
        );
        // Manual bypasses retry deadline.
        assert_eq!(
            policy.request_check(CheckTrigger::Manual, 150, true),
            CheckDecision::Start,
            "manual bypasses retry deadline"
        );
        let _ok = policy.record_available(
            160,
            UpdateOffer {
                version: "0.21.1".to_string(),
                build: "31".to_string(),
                release_notes: None,
            },
        );
        assert_eq!(policy.consecutive_failures(), 0, "available resets streak");

        // Timestamp saturation near u64::MAX does not overflow on success or failure.
        let near_max = u64::MAX - 10;
        assert_eq!(
            policy.request_check(CheckTrigger::Manual, near_max, true),
            CheckDecision::Start,
            "manual at near_max"
        );
        let _ok_max = policy.record_up_to_date(near_max);
        assert_eq!(
            policy.next_auto_check_at(),
            Some(u64::MAX),
            "daily deadline saturates at u64::MAX"
        );
        assert_eq!(
            policy.request_check(CheckTrigger::Timer, u64::MAX - 1, true),
            CheckDecision::Defer(CheckDeferReason::DailyDeadline),
            "before saturated daily deadline defers"
        );
        assert_eq!(
            policy.request_check(CheckTrigger::Timer, u64::MAX, true),
            CheckDecision::Start,
            "at saturated daily deadline starts (inclusive)"
        );
        let _fail_max = policy.record_check_failure(near_max, CheckFailure::Other);
        assert_eq!(
            policy.next_auto_check_at(),
            Some(u64::MAX),
            "retry deadline saturates at u64::MAX"
        );
        assert_eq!(
            policy.request_check(CheckTrigger::Timer, u64::MAX - 1, true),
            CheckDecision::Defer(CheckDeferReason::RetryDeadline),
            "before saturated retry deadline defers"
        );

        // In-memory history is bounded to MAX_CHECK_HISTORY, retaining the newest entries.
        let mut bounded = UpdatePolicy::new(Some(stable_config()));
        let total = u64::try_from(MAX_CHECK_HISTORY + 5).unwrap();
        for ts in 0..total {
            let _decision = bounded.request_check(CheckTrigger::Timer, ts, false);
        }
        let history = bounded.check_history();
        assert_eq!(history.len(), MAX_CHECK_HISTORY, "history capped at 200");
        assert_eq!(history[0].at_secs, 5, "oldest 5 entries evicted");
        assert_eq!(
            history[MAX_CHECK_HISTORY - 1].at_secs,
            total - 1,
            "newest entry kept"
        );
    }

    #[test]
    fn failure_classification_only_enables_local_network_hint_for_unreachable_private_feed_check() {
        let cases = [
            (
                UpdateFailure::Check(CheckFailure::UnreachablePrivateFeed),
                UpdateErrorKind::Check,
                true,
            ),
            (
                UpdateFailure::Check(CheckFailure::Other),
                UpdateErrorKind::Check,
                false,
            ),
            (UpdateFailure::Download, UpdateErrorKind::Download, false),
            (UpdateFailure::Verify, UpdateErrorKind::Verify, false),
            (UpdateFailure::Swap, UpdateErrorKind::Swap, false),
            (UpdateFailure::Relaunch, UpdateErrorKind::Relaunch, false),
        ];
        for (failure, want_kind, want_hint) in cases {
            assert_eq!(failure.kind(), want_kind, "{failure:?} kind");
            assert_eq!(
                failure.local_network_hint_eligible(),
                want_hint,
                "{failure:?} hint"
            );
            assert_eq!(
                UpdateStatus::error(stable_config(), Some(42), failure),
                UpdateStatus::Error {
                    config: stable_config(),
                    last_successful_check: Some(42),
                    kind: want_kind,
                    local_network_hint_eligible: want_hint,
                },
                "{failure:?} status constructor"
            );
        }
    }

    #[test]
    fn blocker_evaluation_emits_each_applicable_blocker_once_in_canonical_order() {
        // Non-blocking phases with no active work yield an empty list.
        for phase in [Phase::Idle, Phase::Ready, Phase::Finished, Phase::Failed] {
            let facts = InstallFacts {
                phase,
                ..InstallFacts::default()
            };
            assert_eq!(evaluate_blockers(&facts), vec![], "{phase} is not blocked");
        }

        let check = |label: &str, edit: fn(&mut InstallFacts), want: UpdateBlocker| {
            let mut f = InstallFacts::default();
            edit(&mut f);
            assert_eq!(evaluate_blockers(&f), vec![want], "{label}");
        };
        check(
            "recording",
            |f| f.phase = Phase::Recording,
            UpdateBlocker::ActiveRecording,
        );
        check(
            "paused",
            |f| f.phase = Phase::Paused,
            UpdateBlocker::PausedSession,
        );
        check(
            "transcribing phase",
            |f| f.phase = Phase::Transcribing,
            UpdateBlocker::Transcription,
        );
        check(
            "pending transcriptions",
            |f| f.pending_transcriptions = 1,
            UpdateBlocker::Transcription,
        );
        check(
            "post_processing",
            |f| f.post_processing = true,
            UpdateBlocker::Transcription,
        );
        check(
            "speech model download",
            |f| f.speech_model_download = true,
            UpdateBlocker::SpeechModelDownload,
        );
        check(
            "library audio encode",
            |f| f.library_audio_encodes = 1,
            UpdateBlocker::LibraryAudioEncode,
        );
        check(
            "library title summary",
            |f| f.library_title_summaries = 1,
            UpdateBlocker::LibraryTitleSummary,
        );
        check(
            "speech model loading",
            |f| f.speech_model_loading = true,
            UpdateBlocker::SpeechModelLifecycle,
        );
        check(
            "speech model unloading",
            |f| f.speech_model_unloading = true,
            UpdateBlocker::SpeechModelLifecycle,
        );
        check(
            "speech model switching",
            |f| f.speech_model_switching = true,
            UpdateBlocker::SpeechModelLifecycle,
        );
        check(
            "flush failed",
            |f| f.flush_failed = true,
            UpdateBlocker::FlushFailed,
        );
    }

    #[test]
    fn blocker_evaluation_deduplicates_overlapping_facts_and_reads_snapshots() {
        let recording_all = InstallFacts {
            phase: Phase::Recording,
            pending_transcriptions: 2,
            post_processing: true,
            speech_model_download: true,
            library_audio_encodes: 3,
            library_title_summaries: 2,
            speech_model_loading: true,
            speech_model_unloading: true,
            speech_model_switching: true,
            flush_failed: true,
        };
        assert_eq!(
            evaluate_blockers(&recording_all),
            vec![
                UpdateBlocker::ActiveRecording,
                UpdateBlocker::Transcription,
                UpdateBlocker::SpeechModelDownload,
                UpdateBlocker::LibraryAudioEncode,
                UpdateBlocker::LibraryTitleSummary,
                UpdateBlocker::SpeechModelLifecycle,
                UpdateBlocker::FlushFailed,
            ],
            "recording + all overlapping facts deduplicated in canonical order"
        );

        let paused_all = InstallFacts {
            phase: Phase::Paused,
            ..recording_all
        };
        assert_eq!(
            evaluate_blockers(&paused_all),
            vec![
                UpdateBlocker::PausedSession,
                UpdateBlocker::Transcription,
                UpdateBlocker::SpeechModelDownload,
                UpdateBlocker::LibraryAudioEncode,
                UpdateBlocker::LibraryTitleSummary,
                UpdateBlocker::SpeechModelLifecycle,
                UpdateBlocker::FlushFailed,
            ],
            "paused + all overlapping facts deduplicated in canonical order"
        );

        let transcribing_overlap = InstallFacts {
            phase: Phase::Transcribing,
            pending_transcriptions: 3,
            post_processing: true,
            ..InstallFacts::default()
        };
        assert_eq!(
            evaluate_blockers(&transcribing_overlap),
            vec![UpdateBlocker::Transcription],
            "phase + pending + post_processing emits Transcription exactly once"
        );

        // InstallFacts::from_snapshot maps session fields accurately.
        let mut snap = base_snapshot(Phase::Paused);
        snap.pending = 2;
        snap.post_processing = true;
        snap.download = Some(Download {
            model: SpeechModel::WhisperLargeV3Turbo,
            received_bytes: 100,
            total_bytes: 200,
        });
        let from_snap = InstallFacts::from_snapshot(&snap);
        assert_eq!(
            from_snap,
            InstallFacts {
                phase: Phase::Paused,
                pending_transcriptions: 2,
                post_processing: true,
                speech_model_download: true,
                library_audio_encodes: 0,
                library_title_summaries: 0,
                speech_model_loading: false,
                speech_model_unloading: false,
                speech_model_switching: false,
                flush_failed: false,
            },
            "from_snapshot populates session fields only"
        );
        assert_eq!(
            evaluate_blockers(&from_snap),
            vec![
                UpdateBlocker::PausedSession,
                UpdateBlocker::Transcription,
                UpdateBlocker::SpeechModelDownload,
            ],
            "blockers from snapshot"
        );
    }
}
