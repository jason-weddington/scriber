//! The menu bar's pure decisions: the toggle table, the six items and their
//! flags, the shortcut grammar, the three icons and the busy icon's pulse
//! frames, the notification rule, the start and copy sound rules and the log lines.

#[expect(dead_code, reason = "these tests need only some of the fakes")]
mod common;

#[cfg(test)]
mod tests {
    use scriber_core::dictation::{COPIED, Dictation, DictationError, NOTHING_HEARD};
    use scriber_core::menubar::{
        COPY_SOUND, DEFAULT_PAUSE_SHORTCUT, DEFAULT_SHORTCUT, Icon, Item, Log, PULSE_TICK_MS,
        PasteClipboard, PasteError, PasteReason, PasteState, START_SOUND, START_SOUND_DURATION,
        Sound, Toggle, ToggleFinish, accelerator, accelerator_or_default, icon, icon_at, items,
        notice, paste_checks, paste_log, pause, sound, toggle,
    };
    use scriber_core::model::{Action, Phase, Snapshot};
    use scriber_core::speech::SpeechModel;

    use crate::common::World;

    const PHASES: [Phase; 7] = [
        Phase::Idle,
        Phase::Ready,
        Phase::Recording,
        Phase::Paused,
        Phase::Transcribing,
        Phase::Finished,
        Phase::Failed,
    ];

    /// The dictation tests' driver: a session driven to `phase`.
    fn session(w: &World, phase: Phase) -> Dictation {
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        if phase == Phase::Idle {
            return d;
        }
        d.new_session(&p).unwrap();
        if phase == Phase::Ready {
            return d;
        }
        d.record(&p).unwrap();
        if phase == Phase::Recording {
            return d;
        }
        let job = d.pause(&p).unwrap().unwrap();
        if phase == Phase::Paused {
            return d;
        }
        if phase == Phase::Failed {
            w.transcriber
                .answers
                .borrow_mut()
                .push_back(Err("model exploded".to_string()));
        }
        assert!(d.done(&p).unwrap().is_none(), "nothing was recording");
        if phase == Phase::Transcribing {
            return d;
        }
        let snapshot = d.complete(w.run(&job), &p);
        assert_eq!(snapshot.phase, phase, "reached");
        d
    }

    /// The item with `id` in `phase`.
    fn item(phase: Phase, id: &str) -> Item {
        items(phase)
            .into_iter()
            .find(|item| item.id == id)
            .unwrap_or_else(|| panic!("no item {id}"))
    }

    /// A finished snapshot carrying `notice`.
    fn finished(notice: Option<&str>, revision: u64) -> Snapshot {
        Snapshot {
            revision,
            phase: Phase::Finished,
            recorded_ms: 1_000,
            segments: 1,
            pending: 0,
            text: "First thought.".to_string(),
            error: None,
            notice: notice.map(str::to_string),
            model_error: None,
            download: None,
            library_revision: 1,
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
    fn the_toggle_table_is_pinned() {
        for phase in PHASES {
            let want = match phase {
                Phase::Idle | Phase::Ready | Phase::Finished => Toggle::Record,
                Phase::Recording => Toggle::Act(Action::Done),
                Phase::Paused => Toggle::Act(Action::Resume),
                Phase::Transcribing | Phase::Failed => Toggle::Nothing,
            };
            assert_eq!(toggle(phase), want, "{phase}");
        }
    }

    #[test]
    fn the_pause_table_is_pinned() {
        for phase in PHASES {
            let want = match phase {
                Phase::Recording => Toggle::Act(Action::Pause),
                Phase::Paused => Toggle::Act(Action::Resume),
                Phase::Idle
                | Phase::Ready
                | Phase::Transcribing
                | Phase::Finished
                | Phase::Failed => Toggle::Nothing,
            };
            assert_eq!(pause(phase), want, "{phase}");
            assert_ne!(pause(phase), Toggle::Record, "{phase}: never records");
        }
    }

    #[test]
    fn the_menu_is_six_items_with_show_and_quit_always_enabled() {
        for phase in PHASES {
            let [show, _, _, _, _, quit] = items(phase);
            assert_eq!(
                (show.id, show.label, show.enabled),
                ("show", "Show Scriber", true),
                "{phase}"
            );
            assert_eq!(
                (quit.id, quit.label, quit.enabled),
                ("quit", "Quit", true),
                "{phase}"
            );
            assert_eq!(
                items(phase).map(|item| (item.id, item.label)),
                [
                    ("show", "Show Scriber"),
                    ("record", "Record"),
                    ("pause", "Pause"),
                    ("done", "Done"),
                    ("discard", "Discard"),
                    ("quit", "Quit"),
                ],
                "{phase}: the pinned order"
            );
        }
    }

    #[test]
    fn each_action_item_is_enabled_exactly_when_the_core_allows_it() {
        for phase in PHASES {
            for (id, action) in [
                ("pause", Action::Pause),
                ("done", Action::Done),
                ("discard", Action::Discard),
            ] {
                let w = World::default();
                let p = w.ports();
                let mut d = session(&w, phase);
                let enabled = item(phase, id).enabled;
                let result = d.apply(action, "", &p);
                assert_eq!(result.is_ok(), enabled, "{phase}: {id}");
                if let Err(e) = result {
                    assert!(
                        matches!(e, DictationError::Illegal { .. }),
                        "{phase}: {id}: {e}"
                    );
                }
            }
        }
    }

    #[test]
    fn record_is_enabled_where_engine_record_can_start_a_session() {
        // Engine::record applies Action::New first from idle and finished, so
        // those two phases enable the item as well; Action::Record itself is
        // legal only from ready.
        for phase in PHASES {
            let enabled = item(phase, "record").enabled;
            assert_eq!(
                enabled,
                matches!(phase, Phase::Idle | Phase::Ready | Phase::Finished),
                "{phase}: the flag"
            );
            let w = World::default();
            let p = w.ports();
            let mut d = session(&w, phase);
            assert_eq!(
                d.apply(Action::Record, "", &p).is_ok(),
                phase == Phase::Ready,
                "{phase}: apply(Record)"
            );
        }
    }

    #[test]
    fn the_default_shortcut_is_pinned() {
        assert_eq!(DEFAULT_SHORTCUT, "Opt+Cmd+D", "the default");
    }

    #[test]
    fn the_default_pause_shortcut_is_pinned() {
        assert_eq!(DEFAULT_PAUSE_SHORTCUT, "Opt+Cmd+P", "the default");
        assert_eq!(
            accelerator(DEFAULT_PAUSE_SHORTCUT).as_deref(),
            Some("Alt+Super+KeyP"),
            "the plugin's form"
        );
    }

    #[test]
    fn a_shortcut_in_scriber_form_becomes_the_plugin_form() {
        for (canonical, plugin) in [
            (DEFAULT_SHORTCUT, "Alt+Super+KeyD"),
            ("Opt+Cmd+F", "Alt+Super+KeyF"),
            ("Opt+Cmd+K", "Alt+Super+KeyK"),
            ("Ctrl+Opt+Shift+Cmd+F13", "Control+Alt+Shift+Super+F13"),
            ("Opt+Cmd+Space", "Alt+Super+Space"),
            ("Opt+Shift+Cmd+Tab", "Alt+Shift+Super+Tab"),
            ("Opt+Cmd+Return", "Alt+Super+Enter"),
            ("Opt+F1", "Alt+F1"),
            ("Opt+F19", "Alt+F19"),
            ("Cmd+Escape", "Super+Escape"),
        ] {
            assert_eq!(
                accelerator(canonical),
                Some(plugin.to_string()),
                "{canonical}"
            );
        }
    }

    #[test]
    fn the_default_shortcut_is_answered_when_the_grammar_refuses_one() {
        assert_eq!(
            accelerator_or_default("Opt+Cmd+K"),
            "Alt+Super+KeyK",
            "accepted"
        );
        assert_eq!(
            accelerator_or_default("nonsense"),
            "Alt+Super+KeyD",
            "the default"
        );
    }

    #[test]
    fn anything_outside_the_grammar_is_refused() {
        for bad in [
            "",
            "D",
            "Cmd+Opt",
            "Cmd+Cmd+D",
            "Meta+D",
            "Opt+Cmd+X+",
            "Opt+Cmd+1",
            "Opt+Cmd+F20",
            "opt+cmd+d",
            "Opt+Cmd+KeyD",
            "Opt+Cmd+F0",
            "Opt+Cmd+Fx",
            "Shift+D",
            "Ctrl+D",
            "Opt++D",
            "+Opt+Cmd+D",
        ] {
            assert_eq!(accelerator(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn every_phase_has_its_icon() {
        for phase in PHASES {
            let want = match phase {
                Phase::Recording => Icon::Recording,
                Phase::Transcribing => Icon::Busy,
                Phase::Idle | Phase::Ready | Phase::Paused | Phase::Finished | Phase::Failed => {
                    Icon::Template
                }
            };
            assert_eq!(icon(phase), want, "{phase}");
        }
        assert_ne!(
            icon(Phase::Transcribing),
            icon(Phase::Finished),
            "the exit swap fires for finished"
        );
        assert_ne!(
            icon(Phase::Transcribing),
            icon(Phase::Failed),
            "the exit swap fires for failed"
        );
    }

    #[test]
    fn the_pulse_tick_is_pinned() {
        assert_eq!(PULSE_TICK_MS, 500, "two frames a second");
    }

    #[test]
    fn the_pulse_frames_alternate_only_while_transcribing() {
        assert_eq!(
            icon_at(Phase::Transcribing, 0),
            Some(icon(Phase::Transcribing)),
            "the first frame is the busy icon"
        );
        assert_eq!(
            (0..=7)
                .map(|tick| icon_at(Phase::Transcribing, tick))
                .collect::<Vec<_>>(),
            [
                Some(Icon::Busy),
                Some(Icon::Template),
                Some(Icon::Busy),
                Some(Icon::Template),
                Some(Icon::Busy),
                Some(Icon::Template),
                Some(Icon::Busy),
                Some(Icon::Template),
            ],
            "even ticks busy, odd ticks template"
        );
        for phase in PHASES {
            if phase == Phase::Transcribing {
                continue;
            }
            for tick in 0..=3 {
                assert_eq!(icon_at(phase, tick), None, "{phase}: tick {tick}");
            }
        }
    }

    #[test]
    fn the_copy_sound_path_and_the_icon_rules_are_pinned() {
        assert_eq!(
            COPY_SOUND, "/System/Library/Sounds/Pop.aiff",
            "the soft system sound"
        );
        assert_eq!(
            START_SOUND, "/System/Library/Sounds/Pop.aiff",
            "the first pop of the same sound"
        );
        assert_eq!(
            START_SOUND_DURATION,
            std::time::Duration::from_millis(60),
            "one pop, short of the second"
        );
        for (icon, name, draws_as_template) in [
            (Icon::Template, "template", true),
            (Icon::Recording, "recording", false),
            (Icon::Busy, "busy", true),
        ] {
            assert_eq!(icon.name(), name, "{icon:?}: the log's name");
            assert_eq!(
                icon.draws_as_template(),
                draws_as_template,
                "{icon:?}: tinted by macOS"
            );
        }
    }

    const SHORTCUT_FINISH: ToggleFinish = ToggleFinish {
        auto_paste: true,
        scriber_focused: Some(false),
    };

    #[test]
    fn shortcut_finish_can_paste_immediately_or_after_cleanup() {
        let copied = finished(Some(COPIED), 1);
        let archived = finished(
            Some("Copied to the clipboard. Could not archive the recording."),
            2,
        );
        for now in [&copied, &archived] {
            let mut immediate = PasteState::default();
            immediate.accepted_done(SHORTCUT_FINISH);
            assert_eq!(
                immediate.observe(Phase::Recording, now, true, Some(false)),
                Some(PasteReason::Post)
            );

            let mut delayed = PasteState::default();
            delayed.accepted_done(SHORTCUT_FINISH);
            let mut working = now.clone();
            working.phase = Phase::Transcribing;
            assert_eq!(
                delayed.observe(Phase::Recording, &working, true, None),
                None
            );
            // A no-op shortcut can deliver the same transcribing snapshot.
            assert_eq!(
                delayed.observe(Phase::Transcribing, &working, true, None),
                None
            );
            working.post_processing = true;
            assert_eq!(
                delayed.observe(Phase::Transcribing, &working, true, None),
                None
            );
            // Cleanup can fall back to the original text and still copy it.
            assert_eq!(
                delayed.observe(Phase::Transcribing, now, true, Some(false)),
                Some(PasteReason::Post)
            );
        }
    }

    #[test]
    fn the_first_finished_skip_reason_wins() {
        use PasteReason::{AlreadyFinished, FocusUnknown, Foreground, NotToggle, Off};
        let focused = ToggleFinish {
            scriber_focused: Some(true),
            ..SHORTCUT_FINISH
        };
        let unknown = ToggleFinish {
            scriber_focused: None,
            ..SHORTCUT_FINISH
        };
        let disabled = ToggleFinish {
            auto_paste: false,
            ..SHORTCUT_FINISH
        };
        let copied = finished(Some(COPIED), 1);
        let mut empty = copied.clone();
        empty.text.clear();
        for (previous, now, enabled, press, focus, want) in [
            (Phase::Finished, &empty, false, None, None, AlreadyFinished),
            (Phase::Recording, &empty, false, None, None, Off),
            (
                Phase::Recording,
                &empty,
                false,
                Some(SHORTCUT_FINISH),
                None,
                Off,
            ),
            (Phase::Recording, &empty, true, Some(disabled), None, Off),
            (Phase::Recording, &empty, true, None, None, NotToggle),
            (
                Phase::Recording,
                &empty,
                true,
                Some(unknown),
                Some(true),
                FocusUnknown,
            ),
            (
                Phase::Recording,
                &empty,
                true,
                Some(focused),
                None,
                FocusUnknown,
            ),
            (
                Phase::Recording,
                &empty,
                true,
                Some(focused),
                Some(false),
                Foreground,
            ),
            (
                Phase::Recording,
                &empty,
                true,
                Some(SHORTCUT_FINISH),
                Some(true),
                Foreground,
            ),
        ] {
            let mut state = PasteState::default();
            if let Some(press) = press {
                state.accepted_done(press);
            }
            assert_eq!(
                state.observe(previous, now, enabled, focus),
                Some(want),
                "{want:?}"
            );
        }
    }

    #[test]
    fn paste_requires_nonempty_successfully_copied_text() {
        let copied = finished(Some(COPIED), 1);
        let mut empty = copied.clone();
        empty.text.clear();
        for (snapshot, want) in [
            (empty, PasteReason::NotCopied),
            (
                finished(Some("Could not copy to the clipboard."), 1),
                PasteReason::NotCopied,
            ),
            (finished(None, 1), PasteReason::NotCopied),
            (copied, PasteReason::Post),
        ] {
            let mut state = PasteState::default();
            state.accepted_done(SHORTCUT_FINISH);
            assert_eq!(
                state.observe(Phase::Recording, &snapshot, true, Some(false)),
                Some(want)
            );
        }
    }

    #[test]
    fn platform_access_and_clipboard_checks_are_ordered() {
        use PasteClipboard::{Changed, Matches, Unreadable};
        for (supported, trusted, clipboard, want) in [
            (false, false, Unreadable, PasteReason::Unsupported),
            (false, true, Matches, PasteReason::Unsupported),
            (true, false, Changed, PasteReason::MissingAccess),
            (true, true, Unreadable, PasteReason::ClipboardUnreadable),
            (true, true, Changed, PasteReason::ClipboardChanged),
            (true, true, Matches, PasteReason::Post),
        ] {
            assert_eq!(paste_checks(supported, trusted, clipboard), want);
        }
    }

    #[test]
    fn only_the_first_finish_of_the_attributed_session_can_paste() {
        let copied = finished(Some(COPIED), 2);
        for phase in [
            Phase::Failed,
            Phase::Idle,
            Phase::Ready,
            Phase::Recording,
            Phase::Paused,
        ] {
            let mut state = PasteState::default();
            state.accepted_done(SHORTCUT_FINISH);
            let mut interrupted = copied.clone();
            interrupted.phase = phase;
            assert_eq!(
                state.observe(Phase::Transcribing, &interrupted, true, None),
                None
            );
            interrupted.phase = Phase::Transcribing;
            assert_eq!(state.observe(phase, &interrupted, true, None), None);
            assert_eq!(
                state.observe(Phase::Transcribing, &copied, true, Some(false)),
                Some(PasteReason::NotToggle),
                "retry or replacement after {phase}"
            );
        }
        for (enabled, want) in [(false, PasteReason::Off), (true, PasteReason::Post)] {
            let mut state = PasteState::default();
            state.accepted_done(SHORTCUT_FINISH);
            assert_eq!(
                state.observe(Phase::Recording, &copied, enabled, Some(false)),
                Some(want)
            );
            assert_eq!(
                state.observe(Phase::Finished, &copied, true, Some(false)),
                Some(PasteReason::AlreadyFinished),
                "later Copy after a skip or even a failed post"
            );
            assert_eq!(
                state.observe(Phase::Recording, &copied, true, Some(false)),
                Some(PasteReason::NotToggle),
                "first finish consumed the marker"
            );
        }
    }

    #[test]
    fn paste_and_sound_are_independent() {
        let mut state = PasteState::default();
        let copied = finished(Some(COPIED), 1);
        assert_eq!(
            state.observe(Phase::Recording, &copied, true, Some(false)),
            Some(PasteReason::NotToggle)
        );
        assert_eq!(sound(Phase::Recording, &copied, true), Sound::Play);
        state.accepted_done(SHORTCUT_FINISH);
        assert_eq!(
            state.observe(Phase::Recording, &copied, true, Some(false)),
            Some(PasteReason::Post)
        );
        assert_eq!(sound(Phase::Recording, &copied, false), Sound::Off);
    }

    #[test]
    fn paste_log_contains_only_typed_decisions_and_submission_outcomes() {
        use PasteError::{EventCreation, EventDispatch};
        use PasteReason::{AlreadyFinished, MissingAccess, Post};
        for (previous, opt_in, reason, post, json) in [
            (
                Phase::Transcribing,
                true,
                MissingAccess,
                Err(EventCreation),
                r#"{"event":"paste","phase":"finished","previous":"transcribing","auto_paste":true,"reason":"missing_access","outcome":"skipped","error":null}"#,
            ),
            (
                Phase::Finished,
                false,
                AlreadyFinished,
                Ok(()),
                r#"{"event":"paste","phase":"finished","previous":"finished","auto_paste":false,"reason":"already_finished","outcome":"skipped","error":null}"#,
            ),
            (
                Phase::Recording,
                true,
                Post,
                Ok(()),
                r#"{"event":"paste","phase":"finished","previous":"recording","auto_paste":true,"reason":"post","outcome":"posted","error":null}"#,
            ),
            (
                Phase::Recording,
                true,
                Post,
                Err(EventCreation),
                r#"{"event":"paste","phase":"finished","previous":"recording","auto_paste":true,"reason":"post","outcome":"failed","error":"event_creation"}"#,
            ),
            (
                Phase::Transcribing,
                true,
                Post,
                Err(EventDispatch),
                r#"{"event":"paste","phase":"finished","previous":"transcribing","auto_paste":true,"reason":"post","outcome":"failed","error":"event_dispatch"}"#,
            ),
        ] {
            assert_eq!(
                serde_json::to_string(&paste_log(previous, opt_in, reason, post)).unwrap(),
                json
            );
        }
    }

    #[test]
    fn the_copy_sound_rule_is_pinned() {
        let mut failed = finished(Some(COPIED), 7);
        failed.phase = Phase::Failed;
        for (previous, snapshot, copy_sound, want) in [
            (
                Phase::Recording,
                finished(Some(COPIED), 1),
                true,
                Sound::Play,
            ),
            (
                Phase::Recording,
                finished(
                    Some(
                        "Copied to the clipboard. Could not keep the exact audio of the parts: nope.",
                    ),
                    2,
                ),
                true,
                Sound::Play,
            ),
            (
                Phase::Recording,
                finished(Some(NOTHING_HEARD), 3),
                true,
                Sound::Notice,
            ),
            (
                Phase::Recording,
                finished(
                    Some("Could not copy to the clipboard: nope. Use Copy to try again."),
                    4,
                ),
                true,
                Sound::Notice,
            ),
            (Phase::Recording, finished(None, 5), true, Sound::Notice),
            (
                Phase::Finished,
                finished(Some(COPIED), 6),
                true,
                Sound::AlreadyFinished,
            ),
            (Phase::Recording, failed, true, Sound::NotFinished),
            (
                Phase::Recording,
                finished(Some(COPIED), 8),
                false,
                Sound::Off,
            ),
        ] {
            assert_eq!(
                sound(previous, &snapshot, copy_sound),
                want,
                "{previous} -> {}: copy_sound {copy_sound}",
                snapshot.phase
            );
        }
    }

    #[test]
    fn the_start_sound_rule_is_pinned() {
        let mut recording = finished(None, 1);
        recording.phase = Phase::Recording;
        for previous in PHASES {
            let want = match previous {
                Phase::Idle | Phase::Ready | Phase::Finished => Sound::Start,
                Phase::Recording | Phase::Paused | Phase::Transcribing | Phase::Failed => {
                    Sound::NotFinished
                }
            };
            assert_eq!(
                sound(previous, &recording, true),
                want,
                "{previous} -> recording with copy_sound on"
            );
            let want_off = if matches!(previous, Phase::Idle | Phase::Ready | Phase::Finished) {
                Sound::Off
            } else {
                Sound::NotFinished
            };
            assert_eq!(
                sound(previous, &recording, false),
                want_off,
                "{previous} -> recording with copy_sound off"
            );
        }
    }

    #[test]
    fn the_sound_reasons_are_pinned() {
        for (sound, want) in [
            (Sound::Play, "play"),
            (Sound::Off, "off"),
            (Sound::NotFinished, "not_finished"),
            (Sound::AlreadyFinished, "already_finished"),
            (Sound::Notice, "notice"),
            (Sound::Start, "start"),
        ] {
            assert_eq!(sound.reason(), want, "{sound:?}");
        }
    }

    #[test]
    fn the_notice_is_the_transition_into_finished() {
        assert_eq!(
            notice(Phase::Recording, &finished(Some(COPIED), 1), true),
            Some(COPIED),
            "recording to finished"
        );
        assert_eq!(
            notice(Phase::Paused, &finished(Some(COPIED), 2), true),
            Some(COPIED),
            "paused to finished"
        );
        assert_eq!(
            notice(Phase::Finished, &finished(Some(COPIED), 3), true),
            None,
            "a later encode or summary job's snapshot"
        );
        let mut failed = finished(Some(COPIED), 4);
        failed.phase = Phase::Failed;
        assert_eq!(notice(Phase::Recording, &failed, true), None, "failed");
        assert_eq!(
            notice(Phase::Recording, &finished(None, 5), true),
            None,
            "no notice"
        );
    }

    #[test]
    fn copy_notification_off_drops_only_the_exact_copied_notice() {
        let suffixed = format!("{COPIED} Could not archive the recording.");
        assert_eq!(
            notice(Phase::Recording, &finished(Some(COPIED), 1), false),
            None,
            "exactly copied"
        );
        for kept in [
            suffixed.as_str(),
            NOTHING_HEARD,
            "Could not copy to the clipboard.",
        ] {
            for on in [false, true] {
                assert_eq!(
                    notice(Phase::Recording, &finished(Some(kept), 2), on),
                    Some(kept),
                    "{kept}, {on}"
                );
                assert_eq!(
                    notice(Phase::Finished, &finished(Some(kept), 3), on),
                    None,
                    "{kept}, {on}: not a transition"
                );
            }
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one literal and one expected line per variant, kept side by side"
    )]
    fn each_log_variant_serializes_compact_and_snake_case() {
        let lines = [
            Log::Toggle {
                phase: "recording",
                toggle: "act",
                action: Some("done"),
                outcome: "ok",
                error: None,
                phase_after: "transcribing",
            },
            Log::Pause {
                phase: "recording",
                action: Some("pause"),
                outcome: "ok",
                error: None,
                phase_after: "paused",
            },
            Log::Menu {
                id: "pause",
                phase: "recording",
                outcome: "ok",
                error: None,
            },
            Log::Shortcut {
                chord: "toggle",
                trigger: "launch",
                accelerator: "Alt+Super+KeyD",
                outcome: "registered",
                error: None,
            },
            Log::Shortcut {
                chord: "pause",
                trigger: "launch",
                accelerator: "",
                outcome: "skipped",
                error: None,
            },
            Log::Notify {
                phase: "finished",
                visible: false,
                notice: Some(COPIED),
                outcome: "shown",
                error: None,
            },
            Log::Notify {
                phase: "finished",
                visible: false,
                notice: Some(COPIED),
                outcome: "off",
                error: None,
            },
            Log::Sound {
                trigger: "finish",
                phase: "finished",
                previous: Some("recording"),
                copy_sound: true,
                reason: "play",
                outcome: "played",
                error: None,
            },
            Log::Sound {
                trigger: "start",
                phase: "recording",
                previous: Some("idle"),
                copy_sound: true,
                reason: "start",
                outcome: "played",
                error: None,
            },
            Log::Sound {
                trigger: "settings",
                phase: "idle",
                previous: None,
                copy_sound: false,
                reason: "cached",
                outcome: "cached",
                error: None,
            },
            Log::Pulse {
                phase: "transcribing",
                tick_ms: PULSE_TICK_MS,
                frames: 0,
                last: "busy",
                outcome: "started",
                error: None,
            },
            Log::Pulse {
                phase: "finished",
                tick_ms: PULSE_TICK_MS,
                frames: 7,
                last: "template",
                outcome: "stopped",
                error: None,
            },
        ];
        let want = [
            r#"{"event":"toggle","phase":"recording","toggle":"act","action":"done","outcome":"ok","error":null,"phase_after":"transcribing"}"#,
            r#"{"event":"pause","phase":"recording","action":"pause","outcome":"ok","error":null,"phase_after":"paused"}"#,
            r#"{"event":"menu","id":"pause","phase":"recording","outcome":"ok","error":null}"#,
            r#"{"event":"shortcut","chord":"toggle","trigger":"launch","accelerator":"Alt+Super+KeyD","outcome":"registered","error":null}"#,
            r#"{"event":"shortcut","chord":"pause","trigger":"launch","accelerator":"","outcome":"skipped","error":null}"#,
            r#"{"event":"notify","phase":"finished","visible":false,"notice":"Copied to the clipboard.","outcome":"shown","error":null}"#,
            r#"{"event":"notify","phase":"finished","visible":false,"notice":"Copied to the clipboard.","outcome":"off","error":null}"#,
            r#"{"event":"sound","trigger":"finish","phase":"finished","previous":"recording","copy_sound":true,"reason":"play","outcome":"played","error":null}"#,
            r#"{"event":"sound","trigger":"start","phase":"recording","previous":"idle","copy_sound":true,"reason":"start","outcome":"played","error":null}"#,
            r#"{"event":"sound","trigger":"settings","phase":"idle","previous":null,"copy_sound":false,"reason":"cached","outcome":"cached","error":null}"#,
            r#"{"event":"pulse","phase":"transcribing","tick_ms":500,"frames":0,"last":"busy","outcome":"started","error":null}"#,
            r#"{"event":"pulse","phase":"finished","tick_ms":500,"frames":7,"last":"template","outcome":"stopped","error":null}"#,
        ];
        for (line, expected) in lines.iter().zip(want) {
            let json = serde_json::to_string(line).unwrap();
            assert_eq!(json, expected, "{line:?}");
            assert!(json.ends_with(expected), "compact");
        }
        // The failure side of each variant carries its sentence.
        let refused = serde_json::to_string(&Log::Menu {
            id: "done",
            phase: "idle",
            outcome: "refused",
            error: Some("Cannot done while idle."),
        })
        .unwrap();
        assert_eq!(
            refused,
            r#"{"event":"menu","id":"done","phase":"idle","outcome":"refused","error":"Cannot done while idle."}"#,
            "an error sentence"
        );
    }
}

#[cfg(test)]
mod start_sound {
    use super::common::FakeFiles;
    use scriber_core::audio::trim_aiff;
    use scriber_core::menubar::{START_SOUND_DURATION, StartSound, sound_outcome};
    use scriber_core::ports::Files;
    use scriber_core::store::START_SOUND_FILE;

    /// Spoils the fake so one step of the preparation fails.
    type Breakage = fn(&FakeFiles);

    const SOURCE: &str = "/sounds/Pop.aiff";

    /// Mono 8-bit, 1 kHz, 100 frames: 60 of them are kept.
    fn source() -> Vec<u8> {
        let mut bytes = b"FORM\0\0\0\x92AIFFCOMM\0\0\0\x12".to_vec();
        bytes.extend_from_slice(&[0, 1, 0, 0, 0, 100, 0, 8]);
        bytes.extend_from_slice(&[0x40, 0x08, 0xFA, 0, 0, 0, 0, 0, 0, 0]);
        bytes.extend_from_slice(b"SSND\0\0\0\x6C\0\0\0\0\0\0\0\0");
        bytes.extend(0..100);
        bytes
    }

    fn files() -> FakeFiles {
        let files = FakeFiles::default();
        files.write(SOURCE, &source()).unwrap();
        files
    }

    /// One start: the line's outcome and error, and what was played.
    fn start(
        sound: &StartSound,
        files: &FakeFiles,
        play: Result<(), String>,
    ) -> ((&'static str, Option<String>), Vec<Vec<u8>>) {
        let mut played = Vec::new();
        let file = sound
            .prepare(files, SOURCE)
            .map(|()| START_SOUND_FILE.to_string());
        let line = sound_outcome(file, |file| {
            played.push(files.read(file).unwrap());
            play
        });
        (line, played)
    }

    #[test]
    fn the_cut_is_written_once_a_launch_and_reused() {
        let files = files();
        let sound = StartSound::default();
        let cut = trim_aiff(&source(), START_SOUND_DURATION).unwrap();
        assert_ne!(cut, source());
        for _ in 0..3 {
            assert_eq!(
                start(&sound, &files, Ok(())),
                (("played", None), vec![cut.clone()])
            );
        }
        let reads = files.reads.borrow().clone();
        assert_eq!(reads.iter().filter(|path| *path == SOURCE).count(), 1);
        let partial = format!("{START_SOUND_FILE}.partial");
        assert!(files.read(&partial).is_err(), "renamed into place");
    }

    #[test]
    fn a_failed_preparation_plays_nothing_and_says_why() {
        let cases: [(&str, Breakage); 4] = [
            ("read: permission denied", |f| f.fail_read.set(true)),
            ("cut: not an AIFF file", |f| {
                f.write(SOURCE, b"nope").unwrap();
            }),
            ("write: disk full", |f| f.fail_write.set(true)),
            ("write: ", |f| f.fail_rename.set(true)),
        ];
        for (reason, break_it) in cases {
            let files = files();
            break_it(&files);
            let sound = StartSound::default();
            for _ in 0..2 {
                let mut played = 0;
                let file = sound
                    .prepare(&files, SOURCE)
                    .map(|()| START_SOUND_FILE.to_string());
                let (outcome, error) = sound_outcome(file, |_| {
                    played += 1;
                    Ok(())
                });
                assert_eq!((outcome, played), ("failed", 0), "{reason}");
                assert!(error.unwrap().starts_with(reason), "{reason}");
            }
        }
    }

    #[test]
    fn a_player_that_fails_says_why() {
        let (line, _) = start(
            &StartSound::default(),
            &files(),
            Err("no device".to_string()),
        );
        assert_eq!(line, ("failed", Some("no device".to_string())));
    }
}
