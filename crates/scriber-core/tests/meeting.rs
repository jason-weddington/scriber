//! Meetings: the microphone and the system audio as two tracks, merged into
//! labelled turns, archived as a meeting entry with notes from the cleanup
//! backend.

#[expect(dead_code, reason = "these tests need only some of the helpers")]
mod common;

#[cfg(test)]
mod tests {
    use scriber_core::audio::{decode_wav, encode_wav};
    use scriber_core::dictation::{Dictation, DictationError};
    use scriber_core::library::{entry_path, list, markdown};
    use scriber_core::meeting::{
        self, AUDIO_CAPTURE_PANE, MEETING_SPLIT_MS, NOT_NOTES, NOTES_FILE, NOTES_LATER, NOTES_NEED,
        NOTES_WRITTEN, OTHERS_SILENT, PROMPT, Part, SAVED, SAVED_WRITING, SECTIONS, SYSTEM_AUDIO,
        Track, WRITING_NOTES,
    };
    use scriber_core::model::{
        Action, EntryKind, EntryState, EntryStatus, Phase, Settings, Snapshot,
    };
    use scriber_core::ports::{Captured, Files as _, Ports};
    use scriber_core::settings;
    use scriber_core::store::{
        MEETING, MICROPHONE_LOG, TRANSCRIPT, clear, others_index, others_path, remove_segments,
        segment_path, stored, stored_others, track_path,
    };
    use serde_json::{Value, json};

    use crate::common::{NOTES, World, captured_speech, speech};

    const ID: &str = "20261026-140309";
    const DICTATION: &str = "20261026-090000";

    fn act(d: &mut Dictation, w: &World, action: Action) -> Result<Snapshot, DictationError> {
        d.apply(action, "", &w.meeting_ports())
    }

    fn act_on(
        d: &mut Dictation,
        p: &Ports<'_>,
        action: Action,
        text: &str,
    ) -> Result<Snapshot, DictationError> {
        d.apply(action, text, p)
    }

    /// Runs every queued job (and the jobs their outcomes queue) in order,
    /// against `p`.
    fn drain(d: &mut Dictation, w: &World, p: &Ports<'_>) -> Snapshot {
        let mut last = d.snapshot(p);
        loop {
            let jobs: Vec<_> = w.queue.jobs.borrow_mut().drain(..).collect();
            if jobs.is_empty() {
                return last;
            }
            for job in jobs {
                last = d.complete(w.run_with(&job, p), p);
            }
        }
    }

    /// A ready meeting session, recording.
    fn recording(w: &World) -> Dictation {
        let mut d = Dictation::recover(&w.meeting_ports());
        let _r1 = act(&mut d, w, Action::New).unwrap();
        let s = act(&mut d, w, Action::RecordMeeting).unwrap();
        assert_eq!(s.phase, Phase::Recording, "recording");
        assert!(s.meeting, "a meeting");
        d
    }

    fn file(w: &World, path: &str) -> Option<Vec<u8>> {
        w.files.files.borrow().get(path).cloned()
    }

    fn text(w: &World, path: &str) -> Option<String> {
        file(w, path).map(|b| String::from_utf8(b).unwrap())
    }

    fn samples(w: &World, path: &str) -> Vec<f32> {
        decode_wav(&file(w, path).unwrap()).unwrap()
    }

    fn log(w: &World) -> Vec<Value> {
        text(w, MICROPHONE_LOG)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "compared with the snapshot's optional status"
    )]
    fn status(id: &str, state: EntryState, text: &str) -> Option<EntryStatus> {
        Some(EntryStatus {
            id: id.to_string(),
            state,
            text: text.to_string(),
        })
    }

    fn put(w: &World, path: &str, bytes: &[u8]) {
        w.files.write(path, bytes).unwrap();
    }

    /// A library entry `id` with `transcript`; a meeting when `meeting`.
    fn put_entry(w: &World, id: &str, transcript: &str, meeting: bool) {
        let mut json =
            json!({"title": "2026-10-26 09:00:00", "summary": "an excerpt", "duration_ms": 1000});
        if meeting {
            json["kind"] = json!("meeting");
        }
        put(
            w,
            &entry_path(id, "entry.json"),
            json.to_string().as_bytes(),
        );
        put(w, &entry_path(id, "transcript.txt"), transcript.as_bytes());
    }

    fn quiet(seconds: usize) -> Captured {
        Captured::new(vec![0.0; seconds.saturating_mul(16_000)], 1, 16_000)
    }

    // The pure rules.

    #[test]
    fn the_split_is_the_setting_or_a_second() {
        assert_eq!(MEETING_SPLIT_MS, 1_000, "pinned");
        assert_eq!(meeting::split_ms(0), 1_000, "off means a second");
        assert_eq!(meeting::split_ms(2_500), 2_500, "the setting");
    }

    #[test]
    fn the_labels_and_sentences_are_pinned() {
        assert_eq!(Track::You.label(), "You", "you");
        assert_eq!(Track::Others.label(), "Others", "others");
        assert_eq!(
            AUDIO_CAPTURE_PANE,
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
            "pane"
        );
        assert_eq!(
            meeting::others_not_captured("no output device"),
            "Others' voices are not being captured: no output device. Only your microphone is recording.",
            "not captured"
        );
        assert_eq!(
            NOTES_NEED, "Notes need the local AI (Ollama) or Claude; the transcript is saved.",
            "need"
        );
        assert_eq!(
            meeting::notes_failed("timed out"),
            "Could not write the notes: timed out. Notes need the local AI (Ollama) or Claude; the transcript is saved.",
            "failed"
        );
        assert_eq!(SAVED, "Meeting saved.", "saved");
        assert_eq!(
            SAVED_WRITING, "Meeting saved. Writing the notes…",
            "writing"
        );
        assert_eq!(WRITING_NOTES, "Writing the meeting notes…", "status");
        assert_eq!(NOTES_WRITTEN, "Notes written.", "written");
        assert_eq!(
            NOTES_LATER, "Write its notes once the other recording is done.",
            "later"
        );
        assert_eq!(SYSTEM_AUDIO, "System audio", "source");
        assert_eq!(NOTES_FILE, "notes.md", "file");
        assert_eq!(
            SECTIONS,
            ["Summary", "Decisions", "Action items", "Open questions"],
            "sections"
        );
        for section in SECTIONS {
            assert!(PROMPT.contains(&format!("## {section}")), "{section}");
        }
        assert!(PROMPT.contains("\"You:\""), "names the labels");
        assert_eq!(NOT_NOTES, "the reply was not meeting notes", "not notes");
        assert!(
            OTHERS_SILENT.starts_with("Others' voices were not captured"),
            "silent"
        );
    }

    #[test]
    fn the_transcript_orders_and_joins_turns() {
        let parts = vec![
            Part {
                track: Track::Others,
                start_ms: 3_000,
                text: " see you ",
            },
            Part {
                track: Track::You,
                start_ms: 0,
                text: "hello",
            },
            Part {
                track: Track::Others,
                start_ms: 0,
                text: "hi",
            },
            Part {
                track: Track::Others,
                start_ms: 1_000,
                text: "  ",
            },
            Part {
                track: Track::Others,
                start_ms: 2_000,
                text: "there",
            },
            Part {
                track: Track::You,
                start_ms: 4_000,
                text: "bye",
            },
            Part {
                track: Track::You,
                start_ms: 5_000,
                text: "now",
            },
        ];
        assert_eq!(
            meeting::transcript(parts),
            "You: hello\n\nOthers: hi there see you\n\nYou: bye now",
            "a tie goes to you; empty parts dropped; a track's parts join"
        );
        assert_eq!(meeting::transcript(Vec::new()), "", "nothing");
    }

    #[test]
    fn the_mix_sums_clamps_and_runs_to_the_longer_track() {
        assert_eq!(
            meeting::mix(&[0.25, 0.75, -0.75], &[0.25, 0.5]),
            [0.5, 1.0, -0.75],
            "you longer"
        );
        assert_eq!(
            meeting::mix(&[-0.75], &[-0.5, 0.125]),
            [-1.0, 0.125],
            "others longer"
        );
        assert!(meeting::mix(&[], &[]).is_empty(), "nothing");
    }

    #[test]
    fn a_reply_is_notes_only_with_a_summary_heading() {
        assert_eq!(
            meeting::accept("\r\n## Summary\r\nWe met.\r\n\r\n"),
            Ok("## Summary\nWe met.\n".to_string()),
            "trimmed, LF, one newline"
        );
        assert_eq!(
            meeting::accept("```markdown\n# summary\nok\n```\n"),
            Ok("# summary\nok\n".to_string()),
            "a fence with a tag, any level and case"
        );
        assert_eq!(
            meeting::accept("```\n### Summary  \nok\n```"),
            Ok("### Summary  \nok\n".to_string()),
            "a bare fence"
        );
        assert_eq!(
            meeting::accept("``` MD \n## Summary\n```"),
            Ok("## Summary\n".to_string()),
            "md, padded"
        );
        assert_eq!(
            meeting::accept("```rust\n## Summary\n```"),
            Ok("```rust\n## Summary\n```\n".to_string()),
            "another fence stays"
        );
        assert_eq!(
            meeting::accept("```\n## Summary\nno closing"),
            Ok("```\n## Summary\nno closing\n".to_string()),
            "an unclosed fence stays"
        );
        assert_eq!(meeting::accept("```"), Err(NOT_NOTES), "a fence alone");
        assert_eq!(
            meeting::accept("Summary\nWe met."),
            Err(NOT_NOTES),
            "no heading"
        );
        assert_eq!(
            meeting::accept("## Summary of the call"),
            Err(NOT_NOTES),
            "another heading"
        );
        assert_eq!(
            meeting::accept("## Decisions"),
            Err(NOT_NOTES),
            "no summary"
        );
    }

    // The data folder.

    #[test]
    fn others_segments_have_their_own_files() {
        assert_eq!(others_path(7), "segments/others-0007.wav", "path");
        assert_eq!(
            track_path(Track::You, 3),
            "segments/segment-0003.wav",
            "you"
        );
        assert_eq!(
            track_path(Track::Others, 3),
            "segments/others-0003.wav",
            "others"
        );
        assert_eq!(others_index("others-0012.wav"), Some(12), "index");
        assert_eq!(
            others_index("segment-0012.wav"),
            None,
            "a microphone segment"
        );
        assert_eq!(others_index("others-x.wav"), None, "not a number");
        assert_eq!(MEETING, "segments/meeting.txt", "mark");
        let w = World::default();
        put(&w, &others_path(2), b"b");
        put(&w, &others_path(0), b"a");
        put(&w, &segment_path(1), b"c");
        put(&w, MEETING, b"meeting\n");
        put(&w, TRANSCRIPT, b"t");
        assert_eq!(stored_others(&w.files).unwrap(), [0, 2], "ascending");
        assert_eq!(stored(&w.files).unwrap(), [1], "apart");
        remove_segments(&w.files);
        assert_eq!(
            stored_others(&w.files).unwrap(),
            Vec::<u32>::new(),
            "removed"
        );
        assert!(file(&w, MEETING).is_some(), "the mark stays");
        assert!(file(&w, TRANSCRIPT).is_some(), "the transcript stays");
        put(&w, &others_path(4), b"d");
        clear(&w.files).unwrap();
        assert!(w.files.files.borrow().is_empty(), "all of it cleared");
        w.files.fail_list.set(true);
        assert!(stored_others(&w.files).is_err(), "unreadable folder");
    }

    // The session.

    #[test]
    fn a_meeting_needs_the_system_audio_and_a_ready_session() {
        let w = World::default();
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        assert_eq!(
            act_on(&mut d, &p, Action::RecordMeeting, ""),
            Err(DictationError::Illegal {
                action: Action::RecordMeeting,
                phase: Phase::Idle
            }),
            "not ready"
        );
        let _r2 = act_on(&mut d, &p, Action::New, "").unwrap();
        let refused = act_on(&mut d, &p, Action::RecordMeeting, "");
        assert_eq!(refused, Err(DictationError::NoMeetings), "no system audio");
        assert_eq!(
            DictationError::NoMeetings.to_string(),
            "Meetings need the Scriber app on the Mac, which can hear other apps.",
            "sentence"
        );
        let s = d.snapshot(&p);
        assert_eq!((s.phase, s.meeting), (Phase::Ready, false), "unchanged");
        assert!(w.recorder.calls.borrow().is_empty(), "no microphone");
        assert!(file(&w, MEETING).is_none(), "not marked");
    }

    #[test]
    fn a_microphone_that_will_not_start_is_no_meeting() {
        let w = World::default();
        *w.recorder.start_error.borrow_mut() = Some("busy".to_string());
        let mut d = Dictation::recover(&w.meeting_ports());
        let _r3 = act(&mut d, &w, Action::New).unwrap();
        assert!(act(&mut d, &w, Action::RecordMeeting).is_err(), "refused");
        let s = d.snapshot(&w.meeting_ports());
        assert_eq!((s.phase, s.meeting), (Phase::Ready, false), "still ready");
        assert!(w.system.calls.borrow().is_empty(), "no system audio");
        assert!(file(&w, MEETING).is_none(), "not marked");
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one meeting, end to end")]
    fn a_meeting_records_two_tracks_into_labelled_turns() {
        let w = World::default();
        let mut d = recording(&w);
        assert_eq!(
            *w.recorder.splits.borrow(),
            [1_000],
            "the microphone splits"
        );
        assert_eq!(
            *w.system.splits.borrow(),
            [1_000],
            "so does the system audio"
        );
        assert_eq!(*w.system.opened.borrow(), [""], "the default output");
        assert_eq!(text(&w, MEETING).as_deref(), Some("meeting\n"), "marked");
        let s = d.snapshot(&w.meeting_ports());
        assert_eq!(s.others_error, None, "captured");
        assert_eq!(s.archived, None, "not yet");
        let lines = log(&w);
        assert_eq!(lines[0]["action"], "meeting", "the start line");
        assert_eq!(
            lines[1],
            json!({"event": "others", "started": "2026-10-26 14:03:09", "outcome": "opened", "error": null}),
            "the system audio's line"
        );
        // A silence on each track while it records.
        w.recorder.closed.borrow_mut().push_back(captured_speech(2));
        w.system.closed.borrow_mut().push_back(captured_speech(1));
        let split = d.split(&w.meeting_ports()).unwrap();
        assert_eq!((split.segments, split.pending), (2, 2), "two parts");
        assert_eq!(split.recorded_ms, 2_000, "the microphone keeps the time");
        assert!(file(&w, &others_path(1)).is_some(), "others to disk");
        assert!(file(&w, &segment_path(0)).is_some(), "you to disk");
        let segment = &log(&w)[3];
        assert_eq!(segment["track"], "Others", "labelled");
        assert_eq!(segment["device"], "System audio", "its source");
        assert_eq!(log(&w)[2]["track"], "You", "the microphone's");
        let s2 = act(&mut d, &w, Action::Done).unwrap();
        assert_eq!(s2.phase, Phase::Transcribing, "transcribing");
        assert_eq!(
            *w.system.calls.borrow(),
            ["start", "take_closed", "stop"],
            "stopped"
        );
        settings::save(
            &w.files,
            &Settings {
                cleanup: true,
                ..settings::load(&w.files)
            },
        )
        .unwrap();
        // The queue: you 0, others 1, then Done's2 others 3 and you 2.
        let jobs: Vec<_> = w.queue.jobs.borrow_mut().drain(..).collect();
        assert_eq!(jobs.len(), 4, "four parts");
        let p = w.meeting_ports();
        for job in &jobs {
            let _r4 = d.complete(w.run(job), &p);
        }
        let s3 = d.snapshot(&p);
        assert_eq!(s3.phase, Phase::Finished, "finished");
        assert_eq!(
            s3.text, "You: segment 0\n\nOthers: segment 1 segment 2\n\nYou: segment 3",
            "in time order"
        );
        assert!(w.cleaner.calls.borrow().is_empty(), "never cleaned up");
        assert!(w.clipboard.writes.borrow().is_empty(), "never copied");
        assert_eq!(s3.notice.as_deref(), Some(SAVED_WRITING), "notes coming");
        assert_eq!(s3.archived.as_deref(), Some(ID), "kept");
        assert_eq!(s3.others_error, None, "the others were heard");
        assert_eq!(
            s3.entry_status,
            status(ID, EntryState::Working, WRITING_NOTES),
            "writing"
        );
        let entry: Value =
            serde_json::from_slice(&file(&w, &entry_path(ID, "entry.json")).unwrap()).unwrap();
        assert_eq!(entry["kind"], "meeting", "a meeting");
        assert_eq!(entry["duration_ms"], 3_000, "the longer track");
        assert_eq!(samples(&w, &entry_path(ID, "you.wav")).len(), 48_000, "you");
        assert_eq!(
            samples(&w, &entry_path(ID, "others.wav")).len(),
            32_000,
            "others"
        );
        let mixed = samples(&w, &entry_path(ID, "audio.wav"));
        assert_eq!(mixed.len(), 48_000, "mixed");
        assert!(stored(&w.files).unwrap().is_empty(), "segments gone");
        assert!(stored_others(&w.files).unwrap().is_empty(), "both tracks");
        let revision = s3.library_revision;
        let s4 = drain(&mut d, &w, &p);
        let wavs: Vec<String> = w
            .encoder
            .calls
            .borrow()
            .iter()
            .map(|(wav, _)| wav.clone())
            .collect();
        assert_eq!(
            wavs,
            [
                entry_path(ID, "audio.wav"),
                entry_path(ID, "you.wav"),
                entry_path(ID, "others.wav")
            ],
            "each encoded"
        );
        assert_eq!(w.summarizer.transcripts.borrow().len(), 1, "summarized");
        assert_eq!(
            *w.cleaner.notes_calls.borrow(),
            [(String::new(), PROMPT.to_string(), s4.text.clone())],
            "the notes asked for"
        );
        assert_eq!(
            text(&w, &entry_path(ID, NOTES_FILE)).as_deref(),
            Some(NOTES),
            "notes"
        );
        assert_eq!(
            s4.entry_status,
            status(ID, EntryState::Done, NOTES_WRITTEN),
            "done"
        );
        assert!(s4.library_revision > revision, "the library changed");
        let listed = list(&w.files);
        assert_eq!(listed[0].kind, EntryKind::Meeting, "listed as a meeting");
        assert_eq!(listed[0].notes.as_deref(), Some(NOTES), "with its notes");
        assert_eq!(
            markdown(&w.files, ID).unwrap(),
            format!(
                "# {}\n\n{}\n\n## Transcript\n\n{}\n",
                listed[0].summary,
                NOTES.trim_end(),
                s4.text
            ),
            "exported with its notes"
        );
        // New empties the meeting.
        let s5 = act(&mut d, &w, Action::New).unwrap();
        assert_eq!((s5.meeting, s5.archived), (false, None), "a fresh session");
        assert!(file(&w, MEETING).is_none(), "unmarked");
    }

    #[test]
    fn the_saved_split_is_kept_for_a_meeting() {
        let w = World::default();
        settings::save(
            &w.files,
            &Settings {
                silence_split_ms: 2_000,
                ..settings::load(&w.files)
            },
        )
        .unwrap();
        let _d = recording(&w);
        assert_eq!(*w.recorder.splits.borrow(), [2_000], "microphone");
        assert_eq!(*w.system.splits.borrow(), [2_000], "system audio");
    }

    #[test]
    fn a_dictation_logs_no_track_and_never_splits_unasked() {
        let w = World::default();
        let p = w.meeting_ports();
        let mut d = Dictation::recover(&p);
        let _r5 = act(&mut d, &w, Action::New).unwrap();
        let _r6 = act(&mut d, &w, Action::Record).unwrap();
        assert_eq!(*w.recorder.splits.borrow(), [0], "split off");
        w.recorder.closed.borrow_mut().push_back(captured_speech(1));
        w.system.closed.borrow_mut().push_back(captured_speech(1));
        let s = d.split(&p).unwrap();
        assert_eq!(s.segments, 1, "the microphone's only");
        assert!(w.system.calls.borrow().is_empty(), "no system audio");
        let lines = log(&w);
        assert_eq!(lines[0]["action"], "record", "a dictation");
        assert!(lines[1].get("track").is_none(), "no track");
        let _r7 = act(&mut d, &w, Action::Done).unwrap();
        let s2 = drain(&mut d, &w, &p);
        assert!(!s2.meeting, "a dictation");
        assert_eq!(s2.archived.as_deref(), Some(ID), "kept");
        assert!(w.cleaner.notes_calls.borrow().is_empty(), "no notes");
        assert_eq!(list(&w.files)[0].kind, EntryKind::Dictation, "a dictation");
        let entry = text(&w, &entry_path(ID, "entry.json")).unwrap();
        assert!(!entry.contains("kind"), "no kind written");
    }

    #[test]
    fn system_audio_that_will_not_start_leaves_the_microphone() {
        let w = World::default();
        *w.system.start_error.borrow_mut() = Some("no output device".to_string());
        let mut d = recording(&w);
        let s = d.snapshot(&w.meeting_ports());
        let why = meeting::others_not_captured("no output device");
        assert_eq!(s.others_error.as_deref(), Some(why.as_str()), "says why");
        assert_eq!(
            log(&w)[1],
            json!({"event": "others", "started": "2026-10-26 14:03:09", "outcome": "failed", "error": "no output device"}),
            "logged"
        );
        w.system.closed.borrow_mut().push_back(captured_speech(1));
        assert!(d.split(&w.meeting_ports()).is_none(), "not asked");
        let _r8 = act(&mut d, &w, Action::Done).unwrap();
        assert_eq!(*w.system.calls.borrow(), ["start"], "never stopped");
        let s2 = drain(&mut d, &w, &w.meeting_ports());
        assert_eq!(s2.text, "You: segment 0", "only you");
        assert_eq!(s2.others_error.as_deref(), Some(why.as_str()), "kept");
        assert!(
            !w.encoder
                .calls
                .borrow()
                .iter()
                .any(|(wav, _)| wav.ends_with("/others.wav")),
            "no others track"
        );
        assert!(
            w.encoder
                .calls
                .borrow()
                .iter()
                .any(|(wav, _)| wav.ends_with("/you.wav")),
            "you"
        );
    }

    #[test]
    fn a_failed_stop_loses_the_others_part_and_says_so() {
        let w = World::default();
        w.system
            .captures
            .borrow_mut()
            .push_back(Err("device gone".to_string()));
        let mut d = recording(&w);
        let s = act(&mut d, &w, Action::Pause).unwrap();
        let why = meeting::others_not_captured("device gone");
        assert_eq!(s.others_error.as_deref(), Some(why.as_str()), "says so");
        assert_eq!(s.segments, 1, "only the microphone's part");
    }

    #[test]
    fn a_failed_microphone_still_stops_the_system_audio() {
        let w = World::default();
        w.recorder
            .captures
            .borrow_mut()
            .push_back(Err("unplugged".to_string()));
        let mut d = recording(&w);
        let s = act(&mut d, &w, Action::Pause).unwrap();
        assert_eq!(*w.system.calls.borrow(), ["start", "stop"], "stopped");
        assert_eq!(s.segments, 1, "the others' part");
        let s2 = act(&mut d, &w, Action::Resume).unwrap();
        assert_eq!(s2.phase, Phase::Recording, "again");
        assert_eq!(
            *w.system.calls.borrow(),
            ["start", "stop", "start"],
            "restarted"
        );
    }

    #[test]
    fn resuming_puts_the_others_at_the_microphones_time() {
        let w = World::default();
        let mut d = recording(&w);
        w.recorder
            .captures
            .borrow_mut()
            .push_back(Ok(captured_speech(2)));
        let _r9 = act(&mut d, &w, Action::Pause).unwrap();
        let _r10 = act(&mut d, &w, Action::Resume).unwrap();
        let _r11 = act(&mut d, &w, Action::Done).unwrap();
        // Queue: others 1 (pause), you 0, others 3 (done), you 2.
        let p = w.meeting_ports();
        let jobs: Vec<_> = w.queue.jobs.borrow_mut().drain(..).collect();
        for job in &jobs {
            let _r12 = d.complete(w.run(job), &p);
        }
        let s = d.snapshot(&p);
        assert_eq!(
            s.text, "You: segment 1\n\nOthers: segment 0\n\nYou: segment 3\n\nOthers: segment 2",
            "the second others part starts at two seconds"
        );
        let others = samples(&w, &entry_path(ID, "others.wav"));
        assert_eq!(others.len(), 48_000, "padded to the microphone's time");
        assert!(
            others[16_000..32_000].iter().all(|x| *x == 0.0),
            "silence between"
        );
        assert!(others[..16_000].iter().all(|x| *x != 0.0), "the first part");
        assert!(
            others[32_000..].iter().all(|x| *x != 0.0),
            "the second part"
        );
        assert_eq!(samples(&w, &entry_path(ID, "you.wav")).len(), 48_000, "you");
    }

    #[test]
    fn system_audio_of_only_zeros_says_the_others_were_not_captured() {
        let w = World::default();
        w.system.captures.borrow_mut().push_back(Ok(quiet(1)));
        let mut d = recording(&w);
        let _r13 = act(&mut d, &w, Action::Done).unwrap();
        let s = drain(&mut d, &w, &w.meeting_ports());
        assert_eq!(s.others_error.as_deref(), Some(OTHERS_SILENT), "says so");
        assert_eq!(s.text, "You: segment 0", "you alone");
    }

    #[test]
    fn one_sound_from_the_others_is_enough() {
        let w = World::default();
        let mut almost = vec![0.0; 16_000];
        almost[100] = 0.001;
        w.system
            .closed
            .borrow_mut()
            .push_back(Captured::new(almost, 1, 16_000));
        w.system.captures.borrow_mut().push_back(Ok(quiet(1)));
        let mut d = recording(&w);
        let _r14 = d.split(&w.meeting_ports());
        let _r15 = act(&mut d, &w, Action::Done).unwrap();
        let s = drain(&mut d, &w, &w.meeting_ports());
        assert_eq!(s.others_error, None, "heard");
    }

    #[test]
    fn discarding_a_meeting_stops_both_tracks() {
        let w = World::default();
        let mut d = recording(&w);
        let s = act(&mut d, &w, Action::Discard).unwrap();
        assert_eq!(*w.system.calls.borrow(), ["start", "stop"], "stopped");
        assert!(!s.meeting, "gone");
        assert!(file(&w, MEETING).is_none(), "unmarked");
        let mut d2 = recording(&w);
        let _r16 = act(&mut d2, &w, Action::Pause).unwrap();
        let calls = w.system.calls.borrow().len();
        let _r17 = act(&mut d2, &w, Action::Discard).unwrap();
        assert_eq!(
            w.system.calls.borrow().len(),
            calls,
            "paused: nothing to stop"
        );
        let mut d3 = recording(&w);
        *w.system.start_error.borrow_mut() = Some("no".to_string());
        let _r18 = act(&mut d3, &w, Action::Pause).unwrap();
        let _r19 = act(&mut d3, &w, Action::Resume).unwrap();
        let calls2 = w.system.calls.borrow().len();
        let _r20 = act(&mut d3, &w, Action::Discard).unwrap();
        assert_eq!(
            w.system.calls.borrow().len(),
            calls2,
            "never started: nothing to stop"
        );
    }

    #[test]
    fn a_track_that_cannot_be_written_keeps_the_segments() {
        let w = World::default();
        *w.files.fail_write_suffix.borrow_mut() = Some("/others.wav".to_string());
        let mut d = recording(&w);
        let _done = act(&mut d, &w, Action::Done).unwrap();
        let s = drain(&mut d, &w, &w.meeting_ports());
        assert_eq!((s.phase, s.archived), (Phase::Finished, None), "not kept");
        assert!(list(&w.files).is_empty(), "no entry");
        assert_eq!(
            stored_others(&w.files).unwrap(),
            [1],
            "the others' part stays"
        );
        assert_eq!(stored(&w.files).unwrap(), [0], "and yours");
        assert!(w.cleaner.notes_calls.borrow().is_empty(), "no notes");
    }

    #[test]
    fn kept_segments_keep_both_tracks() {
        let w = World::default();
        settings::save(
            &w.files,
            &Settings {
                keep_segments: true,
                ..settings::load(&w.files)
            },
        )
        .unwrap();
        let mut d = recording(&w);
        let _r21 = act(&mut d, &w, Action::Done).unwrap();
        let _r22 = drain(&mut d, &w, &w.meeting_ports());
        assert!(
            file(&w, &entry_path(ID, "segments/segment-0000.wav")).is_some(),
            "you"
        );
        assert!(
            file(&w, &entry_path(ID, "segments/others-0001.wav")).is_some(),
            "others"
        );
    }

    #[test]
    fn a_relaunch_finds_the_meetings_tracks() {
        let w = World::default();
        put(&w, MEETING, b"meeting\n");
        put(&w, &segment_path(0), &encode_wav(&speech(32_000)));
        put(&w, &others_path(1), &encode_wav(&speech(16_000)));
        put(&w, &others_path(2), &encode_wav(&speech(16_000)));
        put(&w, &segment_path(3), &encode_wav(&speech(16_000)));
        let p = w.meeting_ports();
        let mut d = Dictation::recover(&p);
        let s = d.snapshot(&p);
        assert_eq!(
            (s.phase, s.meeting, s.segments),
            (Phase::Failed, true, 4),
            "for Retry"
        );
        let jobs = d.retry(&p).unwrap();
        assert_eq!(jobs.len(), 4, "each part read back");
        for job in &jobs {
            let _r23 = d.complete(w.run(job), &p);
        }
        let s2 = d.snapshot(&p);
        assert_eq!(
            s2.text, "You: segment 0\n\nOthers: segment 1 segment 2\n\nYou: segment 3",
            "the turns in order"
        );
        assert_eq!(s2.others_error, None, "a relaunch cannot tell silence");
    }

    #[test]
    fn a_relaunch_counts_an_unreadable_part_as_empty() {
        let w = World::default();
        put(&w, MEETING, b"meeting\n");
        put(&w, &segment_path(0), b"not a wav");
        put(&w, &others_path(1), &encode_wav(&speech(16_000)));
        put(&w, &segment_path(2), &encode_wav(&speech(16_000)));
        put(&w, TRANSCRIPT, b"kept");
        let p = w.meeting_ports();
        let d = Dictation::recover(&p);
        let s = d.snapshot(&p);
        assert_eq!(
            (s.phase, s.meeting, s.text.as_str()),
            (Phase::Finished, true, "kept"),
            "finished"
        );
        let w2 = World::default();
        put(&w2, MEETING, b"meeting\n");
        put(&w2, &segment_path(0), b"not a wav");
        put(&w2, &others_path(1), &encode_wav(&speech(16_000)));
        put(&w2, &segment_path(2), &encode_wav(&speech(16_000)));
        let p2 = w2.meeting_ports();
        let mut d2 = Dictation::recover(&p2);
        let jobs = d2.retry(&p2).unwrap();
        assert_eq!(jobs.len(), 2, "the unreadable part fails again");
        for job in &jobs {
            let _r24 = d2.complete(w2.run(job), &p2);
        }
        // Part 2 starts at 0 because part 0 was unreadable: before others 1.
        assert!(d2.snapshot(&p2).error.is_some(), "part 0 failed");
    }

    // Notes.

    #[test]
    fn with_no_cleanup_backend_the_transcript_is_saved_without_notes() {
        let w = World::default();
        let p = w.library_ports().with_system_audio(&w.system);
        let mut d = Dictation::recover(&p);
        let _r25 = act_on(&mut d, &p, Action::New, "").unwrap();
        let _r26 = act_on(&mut d, &p, Action::RecordMeeting, "").unwrap();
        let _r27 = act_on(&mut d, &p, Action::Done, "").unwrap();
        let s = drain(&mut d, &w, &p);
        assert_eq!(
            s.notice.as_deref(),
            Some(
                "Meeting saved. Notes need the local AI (Ollama) or Claude; the transcript is saved."
            ),
            "says why"
        );
        assert_eq!(
            s.entry_status,
            status(ID, EntryState::Failed, NOTES_NEED),
            "status"
        );
        assert!(file(&w, &entry_path(ID, NOTES_FILE)).is_none(), "no notes");
        assert_eq!(
            act_on(&mut d, &p, Action::WriteNotes, ID),
            Err(DictationError::NoNotesBackend),
            "write again needs one"
        );
        assert_eq!(
            DictationError::NoNotesBackend.to_string(),
            NOTES_NEED,
            "sentence"
        );
    }

    #[test]
    fn notes_wait_for_a_running_redo() {
        let w = World::default();
        put_entry(&w, DICTATION, "an old note", false);
        let mut d = recording(&w);
        let _r28 = act(&mut d, &w, Action::Done).unwrap();
        let p = w.meeting_ports();
        let jobs: Vec<_> = w.queue.jobs.borrow_mut().drain(..).collect();
        let first = d.complete(w.run(&jobs[0]), &p);
        assert_eq!(first.phase, Phase::Transcribing, "one part left");
        let s = d.complete(w.run(&jobs[1]), &p);
        assert_eq!(s.phase, Phase::Finished, "done");
        // The meeting's own notes are the running redo now.
        let busy = act_on(&mut d, &p, Action::WriteNotes, ID);
        assert_eq!(busy, Err(DictationError::EntryBusy), "the notes run");
        let w2 = World::default();
        put_entry(&w2, DICTATION, "an old note", false);
        let p2 = w2.meeting_ports();
        let mut d2 = Dictation::recover(&p2);
        let _r29 = act_on(&mut d2, &p2, Action::CleanEntry, DICTATION).unwrap();
        let _r30 = act_on(&mut d2, &p2, Action::New, "").unwrap();
        let _r31 = act_on(&mut d2, &p2, Action::RecordMeeting, "").unwrap();
        let _r32 = act_on(&mut d2, &p2, Action::Done, "").unwrap();
        let jobs2: Vec<_> = w2.queue.jobs.borrow_mut().drain(..).collect();
        // The cleanup redo's job first, left unrun; then the two parts.
        for job in &jobs2[1..] {
            let _r33 = d2.complete(w2.run(job), &p2);
        }
        let s2 = d2.snapshot(&p2);
        assert_eq!(s2.phase, Phase::Finished, "finished");
        assert_eq!(
            s2.notice.as_deref(),
            Some("Meeting saved. Write its notes once the other recording is done."),
            "later"
        );
        assert!(w2.cleaner.notes_calls.borrow().is_empty(), "no notes yet");
    }

    fn finished_meeting(w: &World) -> Dictation {
        let mut d = recording(w);
        let _r34 = act(&mut d, w, Action::Done).unwrap();
        let p = w.meeting_ports();
        let jobs: Vec<_> = w.queue.jobs.borrow_mut().drain(..).collect();
        for job in &jobs {
            let _r35 = d.complete(w.run(job), &p);
        }
        assert_eq!(d.snapshot(&p).archived.as_deref(), Some(ID), "archived");
        d
    }

    #[test]
    fn notes_that_fail_keep_the_transcript_and_say_why() {
        let w = World::default();
        w.cleaner
            .notes_answers
            .borrow_mut()
            .push_back(Err("Ollama is not running".to_string()));
        let mut d = finished_meeting(&w);
        let p = w.meeting_ports();
        let s = drain(&mut d, &w, &p);
        assert_eq!(
            s.entry_status,
            status(
                ID,
                EntryState::Failed,
                &meeting::notes_failed("Ollama is not running")
            ),
            "says why"
        );
        assert!(file(&w, &entry_path(ID, NOTES_FILE)).is_none(), "no notes");
        assert!(
            file(&w, &entry_path(ID, "transcript.txt")).is_some(),
            "the transcript"
        );
        assert_eq!(list(&w.files)[0].notes, None, "none listed");
        // Write notes again.
        w.cleaner
            .notes_answers
            .borrow_mut()
            .push_back(Ok("I cannot help with that.".to_string()));
        let s2 = act_on(&mut d, &p, Action::WriteNotes, ID).unwrap();
        assert_eq!(
            s2.entry_status,
            status(ID, EntryState::Working, WRITING_NOTES),
            "working"
        );
        let s3 = drain(&mut d, &w, &p);
        assert_eq!(
            s3.entry_status,
            status(ID, EntryState::Failed, &meeting::notes_failed(NOT_NOTES)),
            "not notes"
        );
        let revision = s3.library_revision;
        let _r36 = act_on(&mut d, &p, Action::WriteNotes, ID).unwrap();
        let s4 = drain(&mut d, &w, &p);
        assert_eq!(
            s4.entry_status,
            status(ID, EntryState::Done, NOTES_WRITTEN),
            "written"
        );
        assert!(s4.library_revision > revision, "bumped");
        let transcript = text(&w, &entry_path(ID, "transcript.txt")).unwrap();
        assert_eq!(
            w.cleaner.notes_calls.borrow().last().unwrap().2,
            transcript,
            "from the saved transcript"
        );
    }

    #[test]
    fn notes_that_cannot_be_written_say_so() {
        let w = World::default();
        let mut d = finished_meeting(&w);
        *w.files.fail_write_suffix.borrow_mut() = Some("notes.md.partial".to_string());
        let s = drain(&mut d, &w, &w.meeting_ports());
        let state = s.entry_status.unwrap();
        assert_eq!(state.state, EntryState::Failed, "failed");
        assert!(
            state.text.starts_with("Could not write the notes: "),
            "{}",
            state.text
        );
        assert!(state.text.ends_with(NOTES_NEED), "{}", state.text);
    }

    #[test]
    fn notes_for_an_entry_that_went_are_dropped() {
        let w = World::default();
        let mut d = finished_meeting(&w);
        let p = w.meeting_ports();
        let jobs: Vec<_> = w.queue.jobs.borrow_mut().drain(..).collect();
        let _r37 = w.files.remove(&entry_path(ID, "entry.json"));
        for job in &jobs {
            let _r38 = d.complete(w.run_with(job, &p), &p);
        }
        let s = d.snapshot(&p);
        assert_eq!(
            s.entry_status,
            status(
                ID,
                EntryState::Failed,
                &DictationError::NotInLibrary.to_string()
            ),
            "gone"
        );
        assert!(
            file(&w, &entry_path(ID, NOTES_FILE)).is_none(),
            "not written"
        );
    }

    #[test]
    fn notes_are_only_for_a_listed_meeting_outside_dictation() {
        let w = World::default();
        put_entry(&w, DICTATION, "a note", false);
        put_entry(&w, ID, "You: hi", true);
        let p = w.meeting_ports();
        let mut d = Dictation::recover(&p);
        assert_eq!(
            act_on(&mut d, &p, Action::WriteNotes, DICTATION),
            Err(DictationError::NotAMeeting),
            "a dictation"
        );
        assert_eq!(
            DictationError::NotAMeeting.to_string(),
            "Only a meeting has notes.",
            "sentence"
        );
        assert_eq!(
            act_on(&mut d, &p, Action::WriteNotes, "20261026-000000"),
            Err(DictationError::NotInLibrary),
            "no such entry"
        );
        *w.files.fail_read_suffix.borrow_mut() = Some(format!("{ID}/transcript.txt"));
        assert_eq!(
            act_on(&mut d, &p, Action::WriteNotes, ID),
            Err(DictationError::NotInLibrary),
            "unreadable transcript"
        );
        *w.files.fail_read_suffix.borrow_mut() = None;
        let _r39 = act_on(&mut d, &p, Action::New, "").unwrap();
        let _r40 = act_on(&mut d, &p, Action::Record, "").unwrap();
        assert_eq!(
            act_on(&mut d, &p, Action::WriteNotes, ID),
            Err(DictationError::Dictating(Action::WriteNotes)),
            "while dictating"
        );
        assert!(w.cleaner.notes_calls.borrow().is_empty(), "never asked");
    }

    #[test]
    fn a_meeting_is_never_cleaned_up_or_transcribed_again() {
        let w = World::default();
        put_entry(&w, ID, "You: hi", true);
        put(
            &w,
            &entry_path(ID, "audio.wav"),
            &encode_wav(&speech(16_000)),
        );
        let p = w.meeting_ports();
        let mut d = Dictation::recover(&p);
        for action in [Action::CleanEntry, Action::TranscribeEntry] {
            assert_eq!(
                act_on(&mut d, &p, action, ID),
                Err(DictationError::MeetingEntry),
                "{action}"
            );
        }
        assert_eq!(
            DictationError::MeetingEntry.to_string(),
            "A meeting keeps its transcript as it was heard: only a dictation is cleaned up or transcribed again.",
            "sentence"
        );
        assert!(w.queue.jobs.borrow().is_empty(), "no job");
    }

    #[test]
    fn copy_notes_puts_them_on_the_clipboard() {
        let w = World::default();
        put_entry(&w, ID, "You: hi", true);
        put_entry(&w, DICTATION, "a note", false);
        put(
            &w,
            &entry_path(DICTATION, NOTES_FILE),
            b"## Summary\nstray\n",
        );
        let p = w.meeting_ports();
        let mut d = Dictation::recover(&p);
        assert_eq!(
            act_on(&mut d, &p, Action::CopyNotes, ID),
            Err(DictationError::NoNotes),
            "none yet"
        );
        assert_eq!(
            DictationError::NoNotes.to_string(),
            "This meeting has no notes yet.",
            "sentence"
        );
        assert_eq!(
            act_on(&mut d, &p, Action::CopyNotes, DICTATION),
            Err(DictationError::NoNotes),
            "a dictation has none"
        );
        put(&w, &entry_path(ID, NOTES_FILE), b"## Summary\nWe met.\n");
        let before = d.snapshot(&p).revision;
        let s = act_on(&mut d, &p, Action::CopyNotes, ID).unwrap();
        assert_eq!(
            *w.clipboard.writes.borrow(),
            ["## Summary\nWe met.\n"],
            "copied"
        );
        assert!(s.revision > before, "answered");
        w.clipboard.fail.set(true);
        assert!(
            matches!(
                act_on(&mut d, &p, Action::CopyNotes, ID),
                Err(DictationError::Clipboard(_))
            ),
            "the clipboard"
        );
        assert_eq!(
            act_on(&mut d, &p, Action::CopyNotes, "nope"),
            Err(DictationError::NotInLibrary),
            "no such entry"
        );
        let plain = w.ports();
        assert_eq!(
            d.apply(Action::CopyNotes, ID, &plain),
            Err(DictationError::NotInLibrary),
            "the library off"
        );
    }

    #[test]
    fn open_audio_capture_opens_system_settings() {
        let w = World::default();
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        let _r41 = d.apply(Action::OpenAudioCapture, "", &p).unwrap();
        assert_eq!(
            *w.files.opened_urls.borrow(),
            [AUDIO_CAPTURE_PANE],
            "opened"
        );
        w.files.fail_open_url.set(true);
        assert!(
            matches!(
                d.apply(Action::OpenAudioCapture, "", &p),
                Err(DictationError::OpenSettings(_))
            ),
            "refused"
        );
    }

    #[test]
    fn the_actions_read_as_sentences() {
        assert_eq!(
            Action::RecordMeeting.to_string(),
            "record a meeting",
            "record"
        );
        assert_eq!(Action::WriteNotes.to_string(), "write the notes", "write");
        assert_eq!(Action::CopyNotes.to_string(), "copy the notes", "copy");
        assert_eq!(
            Action::OpenAudioCapture.to_string(),
            "open System Settings",
            "open"
        );
    }

    #[test]
    fn a_dictation_without_the_library_is_not_archived() {
        let w = World::default();
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        let _r42 = d.apply(Action::New, "", &p).unwrap();
        let _r43 = d.apply(Action::Record, "", &p).unwrap();
        let _r44 = d.apply(Action::Done, "", &p).unwrap();
        let s = drain(&mut d, &w, &p);
        assert_eq!((s.phase, s.archived), (Phase::Finished, None), "not kept");
    }
}
