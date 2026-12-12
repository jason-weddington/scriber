//! The dictation session's state machine, against fake ports.

mod common;

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use scriber_core::app_terms::RankedTerm;
    use scriber_core::audio::{decode_wav, encode_wav};
    use scriber_core::dictation::{
        COPIED, Dictation, DictationError, Job, NOTHING_HEARD, input_fallback, model_missing,
    };
    use scriber_core::model::{Action, Phase, Snapshot};
    use scriber_core::ports::{Captured, Phrase, PortError, TranscribeHint, Transcription};
    use scriber_core::vocabulary::{MAX_PROMPT_CHARS, STYLE, VocabularyOrder};

    use scriber_core::library::{entry_path, list};
    use scriber_core::ports::Files as _;
    use scriber_core::ports::Transcriber as _;
    use scriber_core::store::{LEARNED, LEARNING_LOG, MICROPHONE_LOG, STARTED, TRANSCRIPT};

    use scriber_core::cleanup::PROMPT;
    use scriber_core::ports::Ports;
    use scriber_core::settings::SETTINGS;
    use scriber_core::speech::SpeechModel;
    use serde_json::{Value, json};

    use crate::common::{World, at as time, captured_speech, speech};

    fn idle(w: &World) -> Dictation {
        Dictation::recover(&w.ports())
    }

    fn snap(d: &Dictation, w: &World) -> Snapshot {
        d.snapshot(&w.ports())
    }

    /// Transcribes `job` with the world's transcriber and hands the result back.
    fn finish(d: &mut Dictation, w: &World, job: &Job) {
        let snapshot = d.complete(w.run(job), &w.ports());
        assert_eq!(snapshot, snap(d, w), "complete answers with the snapshot");
    }

    /// A session driven to `phase`. Returns the jobs it made that are still
    /// pending (only `Transcribing` leaves one).
    fn at(w: &World, phase: Phase) -> (Dictation, Vec<Job>) {
        let p = w.ports();
        let mut d = idle(w);
        if phase == Phase::Idle {
            return (d, vec![]);
        }
        d.new_session(&p).unwrap();
        if phase == Phase::Ready {
            return (d, vec![]);
        }
        d.record(&p).unwrap();
        if phase == Phase::Recording {
            return (d, vec![]);
        }
        let job = d.pause(&p).unwrap().unwrap();
        if phase == Phase::Paused {
            return (d, vec![job]);
        }
        if phase == Phase::Failed {
            w.transcriber
                .answers
                .borrow_mut()
                .push_back(Err("model exploded".to_string()));
        }
        assert!(d.done(&p).unwrap().is_none(), "nothing was recording");
        if phase == Phase::Transcribing {
            return (d, vec![job]);
        }
        finish(&mut d, w, &job);
        assert_eq!(d.snapshot(&p).phase, phase, "reached");
        (d, vec![])
    }

    const PHASES: [Phase; 7] = [
        Phase::Idle,
        Phase::Ready,
        Phase::Recording,
        Phase::Paused,
        Phase::Transcribing,
        Phase::Finished,
        Phase::Failed,
    ];

    const ACTIONS: [Action; 10] = [
        Action::New,
        Action::Record,
        Action::Pause,
        Action::Resume,
        Action::Done,
        Action::Discard,
        Action::Retry,
        Action::Copy,
        Action::Accept,
        Action::UndoLearn,
    ];

    fn act(d: &mut Dictation, w: &World, action: Action) -> Result<(), DictationError> {
        d.apply(action, "edited", &w.ports()).map(drop)
    }

    /// The legal actions per phase (docs/design.md, "States").
    fn legal(phase: Phase, action: Action) -> bool {
        use Action as A;
        match phase {
            Phase::Idle => matches!(action, A::New),
            Phase::Ready => matches!(action, A::Record | A::Discard),
            Phase::Recording => matches!(action, A::Pause | A::Done | A::Discard),
            Phase::Paused => matches!(action, A::Resume | A::Done | A::Discard),
            Phase::Transcribing => false,
            Phase::Finished => matches!(
                action,
                A::New | A::Discard | A::Copy | A::Accept | A::UndoLearn
            ),
            Phase::Failed => matches!(action, A::New | A::Discard | A::Retry),
        }
    }

    #[test]
    fn every_illegal_action_is_refused_and_changes_nothing() {
        for phase in PHASES {
            for action in ACTIONS {
                let w = World::default();
                let (mut d, _jobs) = at(&w, phase);
                let before = snap(&d, &w);
                let result = act(&mut d, &w, action);
                if legal(phase, action) {
                    assert!(
                        result.is_ok(),
                        "{action:?} from {phase:?} is legal: {result:?}"
                    );
                } else {
                    assert_eq!(
                        result,
                        Err(DictationError::Illegal { action, phase }),
                        "{action:?} from {phase:?}"
                    );
                    assert_eq!(
                        snap(&d, &w),
                        before,
                        "{action:?} from {phase:?} changed the session"
                    );
                }
            }
        }
    }

    #[test]
    fn refusals_read_as_sentences() {
        let names: Vec<String> = ACTIONS.iter().map(ToString::to_string).collect();
        assert_eq!(
            names,
            [
                "start a new session",
                "record",
                "pause",
                "resume",
                "finish",
                "discard",
                "retry",
                "copy",
                "accept",
                "undo learning"
            ],
            "action names"
        );
        let phases: Vec<String> = PHASES.iter().map(ToString::to_string).collect();
        assert_eq!(
            phases,
            [
                "idle",
                "ready",
                "recording",
                "paused",
                "transcribing",
                "finished",
                "failed"
            ],
            "phase names"
        );
        let e = DictationError::Illegal {
            action: Action::Pause,
            phase: Phase::Ready,
        };
        assert_eq!(e.to_string(), "Cannot pause while ready.", "sentence");
    }

    #[test]
    fn a_fresh_app_is_idle_and_empty() {
        let w = World::default();
        assert_eq!(
            snap(&idle(&w), &w),
            Snapshot {
                revision: 0,
                phase: Phase::Idle,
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
            },
            "idle"
        );
    }

    #[test]
    fn the_whole_flow_copies_the_transcript_in_paragraphs() {
        let w = World::default();
        let p = w.ports();
        let mut d = idle(&w);
        d.new_session(&p).unwrap();
        assert_eq!(snap(&d, &w).phase, Phase::Ready, "new");
        d.record(&p).unwrap();
        let first = d.pause(&p).unwrap().unwrap();
        finish(&mut d, &w, &first);
        assert_eq!(
            snap(&d, &w).phase,
            Phase::Paused,
            "a completed segment does not finish a paused session"
        );
        d.resume(&p).unwrap();
        let second = d.done(&p).unwrap().unwrap();
        assert_eq!(
            snap(&d, &w).phase,
            Phase::Transcribing,
            "waits for the last segment"
        );
        assert!(w.clipboard.writes.borrow().is_empty(), "nothing copied yet");
        finish(&mut d, &w, &second);
        let s = snap(&d, &w);
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, "segment 0\n\nsegment 1", "trimmed, joined in order");
        assert_eq!(s.recorded_ms, 2_000, "two seconds of audio");
        assert_eq!((s.segments, s.pending), (2, 0), "counts");
        assert_eq!(s.notice.as_deref(), Some(COPIED), "copied");
        assert_eq!(
            *w.clipboard.writes.borrow(),
            vec![s.text.clone()],
            "the clipboard holds it"
        );
        assert_eq!(
            *w.recorder.calls.borrow(),
            ["start", "stop", "start", "stop"],
            "recorder calls"
        );
    }

    #[test]
    fn the_recorded_time_is_the_length_of_the_audio_kept() {
        let w = World::default();
        {
            let mut captures = w.recorder.captures.borrow_mut();
            captures.push_back(Ok(Captured {
                samples: speech(24_000),
                channels: 1,
                sample_rate: 16_000,
            }));
            captures.push_back(Err("unplugged".to_string()));
            captures.push_back(Ok(Captured {
                samples: speech(48_000),
                channels: 2,
                sample_rate: 48_000,
            }));
        }
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Ready);
        d.record(&p).unwrap();
        assert_eq!(snap(&d, &w).recorded_ms, 0, "nothing closed yet");
        let _first = d.pause(&p).unwrap();
        assert_eq!(snap(&d, &w).recorded_ms, 1_500, "1.5 s at 16 kHz");
        d.resume(&p).unwrap();
        let _lost = d.pause(&p).unwrap();
        assert_eq!(snap(&d, &w).recorded_ms, 1_500, "a lost part adds nothing");
        d.resume(&p).unwrap();
        let _third = d.pause(&p).unwrap();
        assert_eq!(snap(&d, &w).recorded_ms, 2_000, "0.5 s of 48 kHz stereo");
    }

    #[test]
    fn segments_finishing_out_of_order_still_join_in_recording_order() {
        let w = World::default();
        let p = w.ports();
        let (mut d, mut jobs) = at(&w, Phase::Paused);
        d.resume(&p).unwrap();
        jobs.push(d.pause(&p).unwrap().unwrap());
        d.resume(&p).unwrap();
        jobs.push(d.done(&p).unwrap().unwrap());
        let outcomes: Vec<_> = jobs.iter().map(|j| w.run(j)).collect();
        for o in outcomes.into_iter().rev() {
            let _snapshot = d.complete(o, &p);
        }
        assert_eq!(
            snap(&d, &w).text,
            "segment 0\n\nsegment 1\n\nsegment 2",
            "recording order"
        );
    }

    #[test]
    fn pending_counts_follow_the_transcriptions() {
        let w = World::default();
        let p = w.ports();
        let (mut d, mut jobs) = at(&w, Phase::Paused);
        d.resume(&p).unwrap();
        jobs.push(d.pause(&p).unwrap().unwrap());
        let before = snap(&d, &w);
        assert_eq!((before.segments, before.pending), (2, 2), "both in flight");
        finish(&mut d, &w, &jobs[1]);
        let after = snap(&d, &w);
        assert_eq!((after.segments, after.pending), (2, 1), "one back");
    }

    #[test]
    fn done_while_paused_with_everything_transcribed_finishes_at_once() {
        let w = World::default();
        let p = w.ports();
        let (mut d, jobs) = at(&w, Phase::Paused);
        finish(&mut d, &w, &jobs[0]);
        assert!(d.done(&p).unwrap().is_none(), "no new segment");
        assert_eq!(snap(&d, &w).phase, Phase::Finished, "nothing to wait for");
        assert_eq!(
            *w.recorder.calls.borrow(),
            ["start", "stop"],
            "the paused recorder is not stopped again"
        );
    }

    #[test]
    fn a_silent_segment_is_never_sent_to_the_transcriber() {
        let w = World::default();
        w.recorder.captures.borrow_mut().push_back(Ok(Captured {
            samples: vec![0.0; 32_000],
            channels: 1,
            sample_rate: 16_000,
        }));
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Recording);
        let job = d.done(&p).unwrap().unwrap();
        finish(&mut d, &w, &job);
        assert!(w.transcriber.calls.borrow().is_empty(), "not transcribed");
        let s = snap(&d, &w);
        assert_eq!(
            (s.phase, s.text.as_str()),
            (Phase::Finished, ""),
            "finished, empty"
        );
        assert_eq!(
            s.notice.as_deref(),
            Some(NOTHING_HEARD),
            "says nothing was heard"
        );
        assert!(
            w.clipboard.writes.borrow().is_empty(),
            "an empty transcript is not copied"
        );
    }

    #[test]
    fn trailing_silence_is_trimmed_for_the_transcriber_but_not_the_saved_audio() {
        let w = World::default();
        let long = [speech(16_000), vec![0.0; 48_000]].concat();
        w.recorder
            .captures
            .borrow_mut()
            .push_back(Ok(Captured::new(long, 1, 16_000)));
        let (_d, jobs) = at(&w, Phase::Paused);
        assert_eq!(
            decode_wav(&w.files.segment(0).unwrap()).unwrap().len(),
            64_000,
            "saved whole"
        );
        let _o = w.run(&jobs[0]);
        assert_eq!(w.transcriber.calls.borrow()[0].0, 24_000, "heard trimmed");
        assert_eq!(
            decode_wav(&w.files.segment(0).unwrap()).unwrap().len(),
            64_000,
            "still saved whole"
        );
    }

    /// Ten seconds of speech and two of silence, transcribed as "Hello."
    /// up to `split` and "Thank you." from there to the end of the trimmed
    /// audio; returns the transcript and the transcribed length.
    fn hello_then_thanks(split: usize) -> (String, usize) {
        let w = World::default();
        w.recorder.captures.borrow_mut().push_back(Ok(Captured::new(
            [speech(320_000), vec![0.0; 32_000]].concat(),
            1,
            16_000,
        )));
        w.transcriber.phrases.borrow_mut().push_back(vec![
            Phrase {
                text: " Hello.".into(),
                start: 0,
                end: split,
            },
            Phrase {
                text: " Thank you.".into(),
                start: split,
                end: 328_000,
            },
        ]);
        let p = w.ports();
        let (mut d, jobs) = at(&w, Phase::Paused);
        let _none = d.done(&p).unwrap();
        finish(&mut d, &w, &jobs[0]);
        let heard = w.transcriber.calls.borrow()[0].0;
        (snap(&d, &w).text, heard)
    }

    #[test]
    fn a_phantom_last_phrase_over_silence_is_dropped() {
        let (text, heard) = hello_then_thanks(320_000);
        assert_eq!(heard, 328_000, "trimmed to the padding");
        assert_eq!(text, "Hello.", "dropped");
    }

    #[test]
    fn a_spoken_last_thank_you_is_kept() {
        let (text, heard) = hello_then_thanks(300_000);
        assert_eq!(heard, 328_000, "trimmed to the padding");
        assert_eq!(text, "Hello. Thank you.", "kept");
    }

    /// Twenty seconds of speech and two of silence, transcribed as "Hello."
    /// up to `split` and "Okay." from there to the end of the trimmed audio;
    /// returns the finished snapshot, the transcriber call count and the
    /// transcribed sample count.
    fn hello_then_okay(split: usize) -> (Snapshot, usize, usize) {
        let w = World::default();
        w.recorder.captures.borrow_mut().push_back(Ok(Captured::new(
            [speech(320_000), vec![0.0; 32_000]].concat(),
            1,
            16_000,
        )));
        w.transcriber.phrases.borrow_mut().push_back(vec![
            Phrase {
                text: " Hello.".into(),
                start: 0,
                end: split,
            },
            Phrase {
                text: " Okay.".into(),
                start: split,
                end: 328_000,
            },
        ]);
        let p = w.ports();
        let (mut d, jobs) = at(&w, Phase::Paused);
        let _none = d.done(&p).unwrap();
        finish(&mut d, &w, &jobs[0]);
        let calls = w.transcriber.calls.borrow();
        (snap(&d, &w), calls.len(), calls[0].0)
    }

    #[test]
    fn a_phantom_last_okay_over_quiet_padding_is_dropped() {
        let (split, end) = (320_000, 328_000);
        let (s, calls, heard) = hello_then_okay(split);
        assert_eq!(calls, 1, "one transcription call");
        assert_eq!(heard, 328_000, "trimmed to the retained padding");
        assert!(split < end && end <= heard, "nonempty span inside input");
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, "Hello.", "dropped");
    }

    #[test]
    fn a_spoken_last_okay_overlapping_speech_is_kept() {
        let (split, end) = (300_000, 328_000);
        let (s, calls, heard) = hello_then_okay(split);
        assert_eq!(calls, 1, "one transcription call");
        assert_eq!(heard, 328_000, "trimmed to the retained padding");
        assert!(split < end && end <= heard, "nonempty span inside input");
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, "Hello. Okay.", "kept");
    }

    #[test]
    fn a_short_spoken_standalone_okay_is_kept() {
        let w = World::default();
        let len = 16_000;
        assert!(
            len < scriber_core::transcript::SHORT_SEGMENT,
            "shorter than SHORT_SEGMENT"
        );
        w.recorder
            .captures
            .borrow_mut()
            .push_back(Ok(Captured::new(speech(len), 1, 16_000)));
        w.transcriber.phrases.borrow_mut().push_back(vec![Phrase {
            text: " Okay.".into(),
            start: 0,
            end: len,
        }]);
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Recording);
        let job = d.done(&p).unwrap().unwrap();
        finish(&mut d, &w, &job);
        let calls = w.transcriber.calls.borrow();
        assert_eq!(calls.len(), 1, "one transcription call");
        assert_eq!(calls[0].0, len, "voiced short reply");
        let s = snap(&d, &w);
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, "Okay.", "kept");
    }

    #[test]
    fn a_long_segment_of_mostly_room_tone_drops_its_hallucination() {
        let w = World::default();
        {
            let mut answers = w.transcriber.answers.borrow_mut();
            answers.push_back(Ok("Hello.".to_string()));
            answers.push_back(Ok(" Thank you. ".to_string()));
            answers.push_back(Ok("Goodbye.".to_string()));
            let mut captures = w.recorder.captures.borrow_mut();
            captures.push_back(Ok(captured_speech(1)));
            // 240_000 samples is >= SHORT_SEGMENT, so without the trim
            // "Thank you." would have been kept.
            captures.push_back(Ok(Captured::new(
                [speech(16_000), vec![0.0; 224_000]].concat(),
                1,
                16_000,
            )));
            captures.push_back(Ok(captured_speech(1)));
        }
        let p = w.ports();
        let (mut d, mut jobs) = at(&w, Phase::Paused);
        for _ in 0..2 {
            d.resume(&p).unwrap();
            jobs.push(d.pause(&p).unwrap().unwrap());
        }
        let _none = d.done(&p).unwrap();
        for job in &jobs {
            finish(&mut d, &w, job);
        }
        assert_eq!(snap(&d, &w).text, "Hello.\n\nGoodbye.", "dropped");
        assert_eq!(w.transcriber.calls.borrow()[1].0, 24_000, "trimmed");
    }

    #[test]
    fn retry_transcribes_the_trimmed_saved_audio() {
        let w = World::default();
        let long = [speech(16_000), vec![0.0; 48_000]].concat();
        w.recorder
            .captures
            .borrow_mut()
            .push_back(Ok(Captured::new(long, 1, 16_000)));
        let (mut d, _) = at(&w, Phase::Failed);
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok("Hello.".to_string()));
        let retried = d.retry(&w.ports()).unwrap();
        finish(&mut d, &w, &retried[0]);
        assert_eq!(w.transcriber.calls.borrow().len(), 2, "twice");
        assert_eq!(w.transcriber.calls.borrow()[1].0, 24_000, "trimmed");
        assert_eq!(snap(&d, &w).text, "Hello.", "kept");
    }

    #[test]
    fn a_hallucinated_segment_leaves_no_trace_in_the_transcript() {
        let w = World::default();
        {
            let mut answers = w.transcriber.answers.borrow_mut();
            answers.push_back(Ok("Hello.".to_string()));
            answers.push_back(Ok(" Thank you. ".to_string()));
            answers.push_back(Ok("Goodbye.".to_string()));
        }
        let p = w.ports();
        let (mut d, mut jobs) = at(&w, Phase::Paused);
        for _ in 0..2 {
            d.resume(&p).unwrap();
            jobs.push(d.pause(&p).unwrap().unwrap());
        }
        let _none = d.done(&p).unwrap();
        for job in &jobs {
            finish(&mut d, &w, job);
        }
        assert_eq!(
            snap(&d, &w).text,
            "Hello.\n\nGoodbye.",
            "dropped without an empty paragraph"
        );
    }

    #[test]
    fn a_punctuation_only_segment_leaves_no_paragraph() {
        let w = World::default();
        {
            let mut answers = w.transcriber.answers.borrow_mut();
            answers.push_back(Ok("Hello.".to_string()));
            answers.push_back(Ok(" . ".to_string()));
            answers.push_back(Ok("Goodbye.".to_string()));
        }
        let p = w.ports();
        let (mut d, mut jobs) = at(&w, Phase::Paused);
        for _ in 0..2 {
            d.resume(&p).unwrap();
            jobs.push(d.pause(&p).unwrap().unwrap());
        }
        let _none = d.done(&p).unwrap();
        for job in &jobs {
            finish(&mut d, &w, job);
        }
        assert_eq!(
            snap(&d, &w).text,
            "Hello.\n\nGoodbye.",
            "the punctuation-only segment leaves no paragraph"
        );
    }

    #[test]
    fn the_glossary_becomes_the_prompt_and_is_reread_for_each_session() {
        let w = World::default();
        w.files.set_vocabulary(Some("talos\nagent-gtd\n"));
        let p = w.ports();
        let (mut d, jobs) = at(&w, Phase::Paused);
        let _first = w.run(&jobs[0]);
        w.files.set_vocabulary(None);
        d.discard(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        let _second = w.run(&job);
        assert_eq!(
            *w.transcriber.calls.borrow(),
            [
                (16_000, Some(format!("{STYLE} Glossary: talos, agent-gtd."))),
                (16_000, Some(STYLE.to_string())),
            ],
            "samples and prompt per call"
        );
    }

    #[test]
    fn the_glossary_is_read_from_the_path_in_the_settings() {
        let w = World::default();
        w.files.set_vocabulary(Some("ignored"));
        w.files
            .write("settings.json", br#"{"vocabulary":"/elsewhere/terms.txt"}"#)
            .unwrap();
        w.files.write("/elsewhere/terms.txt", b"talos\n").unwrap();
        let (_d, jobs) = at(&w, Phase::Paused);
        let _first = w.run(&jobs[0]);
        assert_eq!(
            *w.transcriber.calls.borrow(),
            [(16_000, Some(format!("{STYLE} Glossary: talos.")))],
            "the configured glossary, not vocabulary.txt"
        );
    }

    #[test]
    fn a_missing_model_is_reported_and_refuses_to_record() {
        let w = World::default();
        *w.transcriber.missing.borrow_mut() = Some("/data/models/ggml.bin".to_string());
        let p = w.ports();
        let want = "The speech model is missing from /data/models/ggml.bin.";
        assert_eq!(model_missing("/data/models/ggml.bin"), want, "sentence");
        let mut d = idle(&w);
        assert_eq!(
            snap(&d, &w).model_error.as_deref(),
            Some(want),
            "shown while idle"
        );
        d.new_session(&p).unwrap();
        let e = d.record(&p).unwrap_err();
        assert_eq!(
            e,
            DictationError::ModelMissing(want.to_string()),
            "record refused"
        );
        assert_eq!(e.to_string(), want, "as the sentence");
        assert!(
            w.recorder.calls.borrow().is_empty(),
            "the microphone never started"
        );
        assert_eq!(snap(&d, &w).phase, Phase::Ready, "still ready");
    }

    #[test]
    fn a_microphone_that_will_not_start_leaves_the_session_where_it_was() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Ready);
        *w.recorder.start_error.borrow_mut() = Some("no input device".to_string());
        assert_eq!(
            d.record(&p).unwrap_err().to_string(),
            "Could not start recording: no input device",
            "sentence"
        );
        let after = snap(&d, &w);
        assert_eq!(
            (after.phase, after.recorded_ms),
            (Phase::Ready, 0),
            "not recording"
        );
    }

    #[test]
    fn a_microphone_that_will_not_resume_leaves_the_session_paused() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Paused);
        *w.recorder.start_error.borrow_mut() = Some("no input device".to_string());
        assert_eq!(
            d.resume(&p),
            Err(DictationError::Recorder(PortError(
                "no input device".to_string()
            ))),
            "resume"
        );
        assert_eq!(snap(&d, &w).phase, Phase::Paused, "still paused");
    }

    #[test]
    fn a_microphone_that_fails_while_recording_loses_only_that_part() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Recording);
        w.recorder
            .captures
            .borrow_mut()
            .push_back(Err("device unplugged".to_string()));
        assert!(d.pause(&p).unwrap().is_none(), "no segment");
        let s = snap(&d, &w);
        assert_eq!(
            (s.phase, s.segments),
            (Phase::Paused, 0),
            "paused with nothing"
        );
        assert_eq!(
            s.notice.as_deref(),
            Some("The microphone stopped: device unplugged. The last part was not recorded."),
            "said so"
        );
        d.resume(&p).unwrap();
        assert_eq!(
            snap(&d, &w).notice,
            None,
            "the next action clears the notice"
        );
    }

    #[test]
    fn each_segment_is_kept_as_a_16k_mono_wav() {
        let w = World::default();
        // Both channels of each frame agree, so the mono mix stays loud.
        let stereo: Vec<f32> = speech(48_000).into_iter().flat_map(|s| [s, s]).collect();
        w.recorder.captures.borrow_mut().push_back(Ok(Captured {
            samples: stereo,
            channels: 2,
            sample_rate: 48_000,
        }));
        let (_d, jobs) = at(&w, Phase::Paused);
        let stored = decode_wav(&w.files.segment(0).unwrap()).unwrap();
        assert_eq!(stored.len(), 16_000, "one second at 16 kHz");
        let _outcome = w.run(&jobs[0]);
        assert_eq!(
            w.transcriber.calls.borrow()[0].0,
            16_000,
            "the job carries the same audio"
        );
    }

    #[test]
    fn a_segment_whose_audio_cannot_be_kept_still_transcribes() {
        let w = World::default();
        w.files.fail_write.set(true);
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Recording);
        let job = d.done(&p).unwrap().unwrap();
        assert_eq!(
            snap(&d, &w).notice.as_deref(),
            Some("Could not keep this part's audio for Retry: disk full."),
            "said so"
        );
        finish(&mut d, &w, &job);
        assert_eq!(snap(&d, &w).text, "segment 0", "transcribed anyway");
    }

    #[test]
    fn a_failed_segment_fails_the_session_and_retry_redoes_only_it() {
        let w = World::default();
        let p = w.ports();
        let (mut d, mut jobs) = at(&w, Phase::Paused);
        d.resume(&p).unwrap();
        jobs.push(d.done(&p).unwrap().unwrap());
        finish(&mut d, &w, &jobs[0]);
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Err("model exploded".to_string()));
        finish(&mut d, &w, &jobs[1]);
        let s = snap(&d, &w);
        assert_eq!(s.phase, Phase::Failed, "failed");
        assert_eq!(
            s.error.as_deref(),
            Some("Part 2 of 2 could not be transcribed: model exploded. Retry to try again."),
            "which part and why"
        );
        assert_eq!(s.text, "", "never a partial transcript");
        assert!(w.clipboard.writes.borrow().is_empty(), "nothing copied");

        let retried = d.retry(&p).unwrap();
        assert_eq!(retried.len(), 1, "only the failed part");
        let retrying = snap(&d, &w);
        assert_eq!(
            (retrying.phase, retrying.error, retrying.pending),
            (Phase::Transcribing, None, 1),
            "retrying"
        );
        finish(&mut d, &w, &retried[0]);
        assert_eq!(
            snap(&d, &w).text,
            "segment 0\n\nsegment 2",
            "the first part kept, the second redone"
        );
        assert_eq!(
            w.transcriber.calls.borrow()[2].0,
            16_000,
            "from the saved audio"
        );
    }

    #[test]
    fn retry_fails_again_when_the_saved_audio_is_gone_or_damaged() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Failed);
        w.files.fail_read.set(true);
        assert!(d.retry(&p).unwrap().is_empty(), "nothing to transcribe");
        let s = snap(&d, &w);
        assert_eq!(s.phase, Phase::Failed, "failed again");
        assert_eq!(
            s.error.as_deref(),
            Some(
                "Part 1 of 1 could not be transcribed: its audio could not be read: permission denied. Retry to try again."
            ),
            "why"
        );
        w.files.fail_read.set(false);
        w.files.put_segment(0, b"garbage".to_vec());
        assert!(d.retry(&p).unwrap().is_empty(), "nothing to transcribe");
        assert!(
            snap(&d, &w)
                .error
                .unwrap()
                .contains("its audio could not be read: not a WAV file"),
            "a damaged file"
        );
    }

    #[test]
    fn the_first_failure_is_the_one_reported() {
        let w = World::default();
        {
            let mut answers = w.transcriber.answers.borrow_mut();
            answers.push_back(Ok("fine".to_string()));
            answers.push_back(Err("first".to_string()));
            answers.push_back(Err("second".to_string()));
        }
        let p = w.ports();
        let (mut d, mut jobs) = at(&w, Phase::Paused);
        for _ in 0..2 {
            d.resume(&p).unwrap();
            jobs.push(d.pause(&p).unwrap().unwrap());
        }
        let _none = d.done(&p).unwrap();
        for job in &jobs {
            finish(&mut d, &w, job);
        }
        assert_eq!(
            snap(&d, &w).error.as_deref(),
            Some("Part 2 of 3 could not be transcribed: first. Retry to try again."),
            "the earliest failed part"
        );
    }

    #[test]
    fn late_duplicate_and_unknown_outcomes_are_ignored() {
        let w = World::default();
        let p = w.ports();
        let (mut d, old) = at(&w, Phase::Paused);
        let stale = w.run(&old[0]);
        d.discard(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.done(&p).unwrap().unwrap();
        let _stale = d.complete(stale, &p);
        assert_eq!(
            snap(&d, &w).pending,
            1,
            "an outcome from a discarded session changes nothing"
        );

        let first = w.run(&job);
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Err("late".to_string()));
        let duplicate = w.run(&job);
        let _first = d.complete(first, &p);
        let _duplicate = d.complete(duplicate, &p);
        let s = snap(&d, &w);
        assert_eq!(
            (s.phase, s.text.as_str()),
            (Phase::Finished, "segment 1"),
            "the first answer stands"
        );
    }

    #[test]
    fn an_outcome_for_a_segment_that_does_not_exist_is_ignored() {
        let w = World::default();
        let p = w.ports();
        let (mut d, jobs) = at(&w, Phase::Paused);
        let outcome = w.run(&jobs[0]);
        d.discard(&p).unwrap();
        // A second dictation reaches the same session number with no
        // segment 0 yet.
        let mut other = idle(&w);
        other.new_session(&p).unwrap();
        let _unknown = other.complete(outcome, &p);
        assert_eq!(snap(&other, &w).segments, 0, "no segment appears");
    }

    #[test]
    fn discard_stops_a_recording_and_empties_everything() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Paused);
        d.resume(&p).unwrap();
        assert_eq!(w.files.segments(), 1, "a segment on disk");
        d.discard(&p).unwrap();
        assert_eq!(
            *w.recorder.calls.borrow(),
            ["start", "stop", "start", "stop"],
            "stopped"
        );
        assert!(w.files.segments() == 0, "audio deleted");
        let s = snap(&d, &w);
        assert_eq!(
            (s.phase, s.recorded_ms, s.segments, s.notice),
            (Phase::Ready, 0, 0, None),
            "an empty session"
        );
    }

    #[test]
    fn discard_while_paused_does_not_touch_the_microphone() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Paused);
        d.discard(&p).unwrap();
        assert_eq!(
            *w.recorder.calls.borrow(),
            ["start", "stop"],
            "no second stop"
        );
    }

    #[test]
    fn audio_that_cannot_be_deleted_blocks_new_and_discard() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Recording);
        w.files.fail_list.set(true);
        let e = d.discard(&p).unwrap_err();
        assert_eq!(
            e.to_string(),
            "Could not clear the last session's audio: permission denied",
            "sentence"
        );
        assert_eq!(snap(&d, &w).phase, Phase::Recording, "still recording");
        assert_eq!(
            *w.recorder.calls.borrow(),
            ["start"],
            "the recorder kept going"
        );
        let mut fresh = idle(&w);
        assert_eq!(
            fresh.new_session(&p),
            Err(DictationError::Store(PortError(
                "permission denied".to_string()
            ))),
            "new"
        );
        assert_eq!(snap(&fresh, &w).phase, Phase::Idle, "still idle");
    }

    #[test]
    fn new_deletes_the_last_sessions_audio() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Finished);
        assert_eq!(w.files.segments(), 1, "kept until the next session");
        d.new_session(&p).unwrap();
        assert!(w.files.segments() == 0, "gone");
        let s = snap(&d, &w);
        assert_eq!(
            (s.phase, s.text.as_str(), s.notice),
            (Phase::Ready, "", None),
            "empty and ready"
        );
    }

    #[test]
    fn a_clipboard_failure_is_reported_and_copy_tries_again_with_the_edits() {
        let w = World::default();
        w.clipboard.fail.set(true);
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Finished);
        let shown = snap(&d, &w);
        assert_eq!(shown.text, "segment 0", "the transcript is shown anyway");
        assert_eq!(
            shown.notice.as_deref(),
            Some("Could not copy to the clipboard: pasteboard unavailable. Use Copy to try again."),
            "said so"
        );
        assert_eq!(
            d.copy("segment zero", &p).unwrap_err().to_string(),
            "Could not copy to the clipboard: pasteboard unavailable",
            "copy fails too"
        );
        assert_eq!(snap(&d, &w).text, "segment 0", "unchanged");

        w.clipboard.fail.set(false);
        d.copy("segment zero", &p).unwrap();
        assert_eq!(
            *w.clipboard.writes.borrow(),
            ["segment zero"],
            "the edited text"
        );
        let copied = snap(&d, &w);
        assert_eq!(
            (copied.text.as_str(), copied.notice.as_deref()),
            ("segment zero", Some(COPIED)),
            "kept"
        );
    }

    #[test]
    fn launch_offers_retry_for_a_session_that_never_finished() {
        let w = World::default();
        w.files.set_vocabulary(Some("talos"));
        for i in [0u32, 2] {
            w.files.put_segment(i, encode_wav(&speech(1_600)));
        }
        let p = w.ports();
        let mut d = idle(&w);
        let s = snap(&d, &w);
        assert_eq!(
            (s.phase, s.segments),
            (Phase::Failed, 2),
            "failed, with both parts"
        );
        assert_eq!(
            s.error.as_deref(),
            Some(
                "The last session was not transcribed. Retry to transcribe its 2 recorded parts, or start a new session."
            ),
            "what to do"
        );
        let jobs = d.retry(&p).unwrap();
        assert_eq!(jobs.len(), 2, "both");
        for job in &jobs {
            finish(&mut d, &w, job);
        }
        assert_eq!(
            snap(&d, &w).text,
            "segment 0\n\nsegment 1",
            "transcribed in order"
        );
        assert_eq!(
            w.transcriber.calls.borrow()[0].1.as_deref(),
            Some(format!("{STYLE} Glossary: talos.").as_str()),
            "with the glossary"
        );
    }

    #[test]
    fn a_recovered_session_without_a_glossary_still_gets_the_style_sentence() {
        let w = World::default();
        w.files.set_vocabulary(None);
        for i in [0u32, 2] {
            w.files.put_segment(i, encode_wav(&speech(1_600)));
        }
        let p = w.ports();
        let mut d = idle(&w);
        let jobs = d.retry(&p).unwrap();
        for job in &jobs {
            finish(&mut d, &w, job);
        }
        assert_eq!(
            w.transcriber.calls.borrow()[0].1.as_deref(),
            Some(STYLE),
            "the style sentence alone"
        );
    }

    #[test]
    fn launch_names_a_single_leftover_part_in_the_singular() {
        let w = World::default();
        w.files.put_segment(0, encode_wav(&speech(10)));
        assert!(
            snap(&idle(&w), &w)
                .error
                .unwrap()
                .contains("its 1 recorded part,"),
            "singular"
        );
    }

    #[test]
    fn launch_with_an_unreadable_store_is_idle() {
        let w = World::default();
        w.files.put_segment(0, encode_wav(&speech(10)));
        w.files.fail_list.set(true);
        assert_eq!(snap(&idle(&w), &w).phase, Phase::Idle, "nothing to offer");
    }

    #[test]
    fn done_after_losing_the_only_part_says_nothing_was_heard() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Failed);
        d.discard(&p).unwrap();
        d.record(&p).unwrap();
        w.recorder
            .captures
            .borrow_mut()
            .push_back(Err("unplugged".to_string()));
        assert!(d.pause(&p).unwrap().is_none(), "lost");
        assert!(snap(&d, &w).notice.is_some(), "a notice");
        let _none = d.done(&p).unwrap();
        assert_eq!(
            snap(&d, &w).notice.as_deref(),
            Some(NOTHING_HEARD),
            "done replaces it"
        );
    }

    #[test]
    fn apply_queues_the_segments_an_action_closes_and_answers_with_the_snapshot() {
        let w = World::default();
        let p = w.ports();
        let mut d = idle(&w);
        let ready = d.apply(Action::New, "", &p).unwrap();
        assert_eq!(ready.phase, Phase::Ready, "the snapshot after the action");
        let _recording = d.apply(Action::Record, "", &p).unwrap();
        let paused = d.apply(Action::Pause, "", &p).unwrap();
        assert_eq!(
            (paused.phase, paused.pending),
            (Phase::Paused, 1),
            "paused, one in flight"
        );
        let _again = d.apply(Action::Resume, "", &p).unwrap();
        let waiting = d.apply(Action::Done, "", &p).unwrap();
        assert_eq!(waiting.phase, Phase::Transcribing, "waiting");
        let queued: Vec<_> = w.queue.jobs.borrow_mut().drain(..).collect();
        assert_eq!(queued.len(), 2, "both segments queued");
        for job in &queued {
            finish(&mut d, &w, job);
        }
        let copied = d.apply(Action::Copy, "my edit", &p).unwrap();
        assert_eq!(copied.text, "my edit", "copy takes the text");
        assert_eq!(
            d.apply(Action::Retry, "", &p),
            Err(DictationError::Illegal {
                action: Action::Retry,
                phase: Phase::Finished
            }),
            "errors pass through"
        );
    }

    #[test]
    fn a_segment_the_queue_refuses_fails_at_once_and_can_be_retried() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Recording);
        w.queue.fail.set(true);
        let failed = d.apply(Action::Done, "", &p).unwrap();
        assert_eq!(
            failed.phase,
            Phase::Failed,
            "nothing is left waiting forever"
        );
        assert_eq!(
            failed.error.as_deref(),
            Some(
                "Part 1 of 1 could not be transcribed: it could not be queued: the worker stopped. Retry to try again."
            ),
            "why"
        );
        w.queue.fail.set(false);
        let retrying = d.apply(Action::Retry, "", &p).unwrap();
        assert_eq!(
            (retrying.phase, retrying.pending),
            (Phase::Transcribing, 1),
            "queued again"
        );
        assert_eq!(w.queue.jobs.borrow().len(), 1, "on the queue");
    }

    #[test]
    fn the_revision_grows_with_every_change_and_only_then() {
        let w = World::default();
        let p = w.ports();
        let mut d = idle(&w);
        let ready = d.apply(Action::New, "", &p).unwrap();
        assert_eq!(ready.revision, 1, "an applied action");
        assert!(d.apply(Action::Pause, "", &p).is_err(), "refused");
        assert_eq!(snap(&d, &w).revision, 1, "a refused action changes nothing");
        let _recording = d.apply(Action::Record, "", &p).unwrap();
        let done = d.apply(Action::Done, "", &p).unwrap();
        assert_eq!(done.revision, 3, "one per action");
        let job = w.queue.jobs.borrow_mut().remove(0);
        let outcome = w.run(&job);
        let finished = d.complete(outcome.clone(), &p);
        assert_eq!(finished.revision, 4, "an accepted result");
        assert_eq!(
            d.complete(outcome, &p).revision,
            4,
            "an ignored result changes nothing"
        );
    }

    #[test]
    fn a_relaunch_after_a_finished_session_shows_its_transcript() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Finished);
        d.copy("edited", &p).unwrap();
        let relaunched = snap(&idle(&w), &w);
        assert_eq!(
            (
                relaunched.phase,
                relaunched.text.as_str(),
                relaunched.segments,
                relaunched.error
            ),
            (Phase::Finished, "edited", 1, None),
            "finished with the last (edited) text, not offered for Retry"
        );
        d.new_session(&p).unwrap();
        assert_eq!(snap(&idle(&w), &w).phase, Phase::Idle, "New deletes it");
    }

    #[test]
    fn a_silent_session_is_kept_as_finished_too() {
        let w = World::default();
        w.recorder
            .captures
            .borrow_mut()
            .push_back(Ok(Captured::new(vec![0.0; 1_600], 1, 16_000)));
        let p = w.ports();
        let (mut d, _) = at(&w, Phase::Recording);
        let job = d.done(&p).unwrap().unwrap();
        finish(&mut d, &w, &job);
        assert_eq!(
            snap(&idle(&w), &w).phase,
            Phase::Finished,
            "nothing to retry"
        );
    }

    /// New, Record, Pause, then Resume and Pause for each further part,
    /// Done, and every segment transcribed, all with the library on.
    fn library_session(w: &World, d: &mut Dictation, parts: usize) -> Snapshot {
        let p = w.library_ports();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let mut jobs = vec![d.pause(&p).unwrap().unwrap()];
        for _ in 1..parts {
            d.resume(&p).unwrap();
            jobs.push(d.pause(&p).unwrap().unwrap());
        }
        assert!(d.done(&p).unwrap().is_none(), "paused");
        for job in &jobs {
            let _: Snapshot = d.complete(w.run(job), &p);
        }
        d.snapshot(&p)
    }

    fn library_ids(w: &World) -> Vec<String> {
        list(&w.files).into_iter().map(|e| e.id).collect()
    }

    #[test]
    fn with_the_library_off_nothing_is_kept_for_it() {
        let w = World::default();
        let p = w.ports();
        let mut d = idle(&w);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        let s = d.complete(w.run(&job), &p);
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.library_revision, 0, "no library change");
        let files = w.files.files.borrow();
        assert!(
            files.keys().all(|k| !k.starts_with("library/")),
            "nothing under library/"
        );
        assert!(!files.contains_key(STARTED), "no started.txt");
        assert!(w.queue.jobs.borrow().is_empty(), "no library job");
        assert_eq!(w.files.segments(), 1, "the segment stays");
    }

    #[test]
    fn the_entry_is_titled_by_the_first_record() {
        let w = World::default();
        w.clock
            .script(&[time(9, 0, 0), time(9, 5, 0), time(9, 10, 0)]);
        let mut d = idle(&w);
        let _: Snapshot = library_session(&w, &mut d, 2);
        assert_eq!(library_ids(&w), ["20261026-090000"], "T1");
        assert_eq!(
            list(&w.files).first().unwrap().title,
            "2026-10-26 09:00:00",
            "titled T1"
        );
        assert_eq!(
            w.files.read(STARTED).unwrap(),
            b"2026-10-26 09:00:00",
            "kept for a relaunch"
        );
    }

    #[test]
    fn discard_forgets_the_sessions_start() {
        let w = World::default();
        w.clock.script(&[time(9, 0, 0), time(9, 5, 0)]);
        let p = w.library_ports();
        let mut d = idle(&w);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        d.discard(&p).unwrap();
        assert!(w.files.read(STARTED).is_err(), "started.txt is cleared");
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        let _: Snapshot = d.complete(w.run(&job), &p);
        assert_eq!(library_ids(&w), ["20261026-090500"], "the new start");
    }

    #[test]
    fn a_session_start_that_cannot_be_kept_still_titles_the_entry() {
        let w = World::default();
        w.clock.script(&[time(9, 0, 0), time(9, 5, 0)]);
        let p = w.library_ports();
        let mut d = idle(&w);
        d.new_session(&p).unwrap();
        w.files.fail_write.set(true);
        d.record(&p).unwrap();
        w.files.fail_write.set(false);
        assert!(w.files.read(STARTED).is_err(), "not kept");
        let job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        let _: Snapshot = d.complete(w.run(&job), &p);
        assert_eq!(library_ids(&w), ["20261026-090000"], "still T1");
    }

    /// A failed session from a previous run, with `started` in started.txt.
    fn leftover(w: &World, started: Option<&[u8]>) -> Dictation {
        w.files.put_segment(0, encode_wav(&speech(16_000)));
        w.files.put_segment(1, encode_wav(&speech(8_000)));
        if let Some(bytes) = started {
            w.files.write(STARTED, bytes).unwrap();
        }
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        let jobs = d.retry(&p).unwrap();
        for job in &jobs {
            let _: Snapshot = d.complete(w.run(job), &p);
        }
        d
    }

    #[test]
    fn a_recovered_session_is_titled_by_its_kept_start() {
        let w = World::default();
        w.clock.script(&[time(14, 0, 0)]);
        let d = leftover(&w, Some(b" 2026-10-26 08:00:00\n"));
        assert_eq!(library_ids(&w), ["20261026-080000"], "the kept start");
        let s = d.snapshot(&w.library_ports());
        assert_eq!(s.library_revision, 1, "archived once");
        let audio = decode_wav(
            &w.files
                .read(&entry_path("20261026-080000", "audio.wav"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(audio.len(), 24_000, "both parts");
    }

    #[test]
    fn a_damaged_or_missing_start_titles_by_the_clock() {
        for started in [
            None,
            Some(&b"garbage"[..]),
            Some(b"2026-10-26 08:00:0"),
            Some(b"2026-10-26 08:00:000"),
            Some(b"2026-10-26T08:00:00"),
            Some(b"2026-1a-26 08:00:00"),
            Some(&[0xff, 0xfe]),
        ] {
            let w = World::default();
            w.clock.script(&[time(14, 0, 0)]);
            let _: Dictation = leftover(&w, started);
            assert_eq!(
                library_ids(&w),
                ["20261026-140000"],
                "{started:?}: the time at archive"
            );
        }
    }

    #[test]
    fn the_library_revision_outlives_new() {
        let w = World::default();
        let mut d = idle(&w);
        assert_eq!(library_session(&w, &mut d, 1).library_revision, 1, "one");
        let s = library_session(&w, &mut d, 1);
        assert_eq!(s.library_revision, 2, "two");
        assert_eq!(library_ids(&w).len(), 2, "two entries");
    }

    #[test]
    fn a_relaunch_after_an_archive_is_finished_with_no_parts() {
        let w = World::default();
        let mut d = idle(&w);
        let done = library_session(&w, &mut d, 2);
        let p = w.library_ports();
        let again = Dictation::recover(&p);
        let s = again.snapshot(&p);
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, done.text, "the transcript");
        assert_eq!(s.segments, 0, "no parts left");
        assert_eq!(s.library_revision, 0, "a fresh count");
        assert_eq!(library_ids(&w).len(), 1, "not archived again");
    }

    #[test]
    fn a_queue_that_refuses_the_library_jobs_still_archives() {
        let w = World::default();
        let mut d = idle(&w);
        let p = w.library_ports();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.queue.fail.set(true);
        let s = d.complete(w.run(&job), &p);
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.notice.as_deref(), Some(COPIED), "copied");
        assert_eq!(s.library_revision, 1, "archived");
        assert_eq!(
            list(&w.files).first().unwrap().summary,
            "segment 0",
            "with the excerpt"
        );
        assert!(
            w.files
                .read(&entry_path("20261026-140309", "audio.wav"))
                .is_ok(),
            "and its audio"
        );
        assert!(w.queue.jobs.borrow().is_empty(), "nothing queued");
    }

    const CID: &str = "20261026-140309";

    const CLAWED: &str = "Ask Clawed to check the board.";

    const CLAUDE: &str = "Ask Claude to check the board.";

    fn cleanup_on(w: &World) {
        w.files.write(SETTINGS, br#"{"cleanup":true}"#).unwrap();
    }

    /// A one-part session heard as `heard`, driven through Done and its
    /// transcription with `p`, so that the cleanup job (if any) is queued.
    fn heard_with(w: &World, p: &Ports<'_>, heard: &str) -> (Dictation, Snapshot) {
        let mut d = idle(w);
        d.new_session(p).unwrap();
        d.record(p).unwrap();
        let job = d.pause(p).unwrap().unwrap();
        assert!(d.done(p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(heard.to_string()));
        let s = d.complete(w.run(&job), p);
        (d, s)
    }

    /// With cleanup and the library on, a session heard as `heard` up to its
    /// queued cleanup job, which is taken off the queue.
    fn to_cleanup(w: &World, heard: &str) -> (Dictation, Job) {
        cleanup_on(w);
        let (d, s) = heard_with(w, &w.library_cleaner_ports(), heard);
        assert_eq!(s.phase, Phase::Transcribing, "waiting for the cleanup");
        let job = w.queue.jobs.borrow_mut().pop().unwrap();
        assert!(format!("{job:?}").contains("Cleanup"), "{job:?}");
        (d, job)
    }

    /// With cleanup and the library on and the embedder's `turns` set before
    /// the session, a session heard as `heard` up to its queued cleanup job,
    /// which is taken off the queue.
    fn to_cleanup_with(w: &World, turns: &[&str], heard: &str) -> (Dictation, Job) {
        cleanup_on(w);
        let p = w.context_ports();
        let mut d = idle(w);
        d.set_context(strings(turns));
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let segment = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(heard.to_string()));
        let s = d.complete(w.run(&segment), &p);
        assert_eq!(s.phase, Phase::Transcribing, "waiting for the cleanup");
        let job = w.queue.jobs.borrow_mut().pop().unwrap();
        assert!(format!("{job:?}").contains("Cleanup"), "{job:?}");
        (d, job)
    }

    /// The glossary block of the first cleanup `request` (the terms between
    /// `Glossary:` and `Transcript:`).
    fn glossary_block(request: &str) -> String {
        let (_, rest) = request.split_once("Glossary:\n").unwrap();
        let (block, _) = rest.split_once("\n\nTranscript:\n").unwrap();
        block.to_string()
    }

    /// Runs the cleanup job with the cleaner answering `reply`.
    fn cleaned(w: &World, d: &mut Dictation, job: &Job, reply: Result<&str, &str>) -> Snapshot {
        let p = w.library_cleaner_ports();
        w.cleaner
            .answers
            .borrow_mut()
            .push_back(reply.map(str::to_string).map_err(str::to_string));
        d.complete(w.run_with(job, &p), &p)
    }

    fn entry_file(w: &World, name: &str) -> Option<String> {
        w.files
            .read(&entry_path(CID, name))
            .ok()
            .map(|b| String::from_utf8(b).unwrap())
    }

    fn entry_json(w: &World) -> Value {
        serde_json::from_str(&entry_file(w, "entry.json").unwrap()).unwrap()
    }

    #[test]
    fn with_cleanup_off_the_session_finishes_at_once() {
        let w = World::default();
        let (_, s) = heard_with(&w, &w.cleaner_ports(), CLAWED);
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, CLAWED, "the raw text");
        assert!(
            w.cleaner.calls.borrow().is_empty(),
            "the model is not asked"
        );
        assert!(w.queue.jobs.borrow().is_empty(), "nothing queued");
    }

    #[test]
    fn with_cleanup_on_and_no_model_the_session_finishes_at_once() {
        let w = World::default();
        cleanup_on(&w);
        let (_, s) = heard_with(&w, &w.ports(), CLAWED);
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, CLAWED, "the raw text");
        assert!(w.queue.jobs.borrow().is_empty(), "nothing queued");
    }

    #[test]
    fn with_cleanup_on_the_session_waits_for_the_model() {
        let w = World::default();
        w.files.set_vocabulary(Some("Claude\n"));
        cleanup_on(&w);
        let p = w.library_cleaner_ports();
        let (d, s) = heard_with(&w, &p, CLAWED);
        assert_eq!(s.phase, Phase::Transcribing, "still transcribing");
        assert_eq!(s.pending, 0, "no segment pending");
        assert_eq!(s.text, "", "no text yet");
        assert!(w.clipboard.writes.borrow().is_empty(), "nothing copied");
        assert_eq!(s, d.snapshot(&p), "complete answers with the snapshot");
        let jobs = w.queue.jobs.borrow().clone();
        assert_eq!(jobs.len(), 1, "one job: {jobs:?}");
        let job = jobs.first().unwrap();
        assert!(format!("{job:?}").contains("Cleanup"), "{job:?}");
        let _outcome = w.run_with(job, &p);
        let calls = w.cleaner.calls.borrow();
        let (system, request) = calls.first().unwrap();
        assert_eq!(system, PROMPT, "the system prompt");
        assert!(
            request.starts_with("Glossary:\nClaude\n\nTranscript:\n"),
            "{request:?}"
        );
    }

    #[test]
    fn an_accepted_cleanup_is_copied_and_kept_beside_the_raw_text() {
        let w = World::default();
        w.files.set_vocabulary(Some("Claude\n"));
        let raw = "Ask Claud to check the board.";
        let (mut d, job) = to_cleanup(&w, raw);
        let s = cleaned(&w, &mut d, &job, Ok(CLAUDE));
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, CLAUDE, "the cleaned text");
        assert_eq!(s.notice.as_deref(), Some(COPIED), "copied");
        assert_eq!(*w.clipboard.writes.borrow(), [CLAUDE], "on the clipboard");
        assert_eq!(
            w.files.read(TRANSCRIPT).unwrap(),
            CLAUDE.as_bytes(),
            "kept for a relaunch"
        );
        assert_eq!(
            entry_file(&w, "transcript.txt").as_deref(),
            Some(CLAUDE),
            "the entry"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(raw),
            "the raw text"
        );
        assert_eq!(entry_file(&w, "cleanup.reply.txt"), None, "no reply kept");
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("cleaned")),
            "label"
        );
        assert_eq!(entry_json(&w).get("cleanup_error"), None, "no error");
        let summary = w.queue.jobs.borrow_mut().pop().unwrap();
        assert!(format!("{summary:?}").contains("Summary"), "{summary:?}");
        let _outcome = w.run_with(&summary, &w.library_cleaner_ports());
        assert_eq!(
            *w.summarizer.transcripts.borrow(),
            [CLAUDE],
            "the cleaned text is summarized"
        );
    }

    const SHORTCUT: &str = "Press command-backslash to toggle the library.";

    const SHORTCUT_GLYPHS: &str = "Press ⌘\\ to toggle the library.";

    #[test]
    fn shortcuts_are_written_as_glyphs_with_cleanup_off() {
        let w = World::default();
        let (_, s) = heard_with(&w, &w.library_ports(), SHORTCUT);
        assert_eq!(s.text, SHORTCUT_GLYPHS, "snapshot");
        assert_eq!(*w.clipboard.writes.borrow(), [SHORTCUT_GLYPHS], "clipboard");
        assert_eq!(
            w.files.read(TRANSCRIPT).unwrap(),
            SHORTCUT_GLYPHS.as_bytes(),
            "kept for a relaunch"
        );
        assert_eq!(
            entry_file(&w, "transcript.txt").as_deref(),
            Some(SHORTCUT_GLYPHS),
            "entry"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(SHORTCUT),
            "as spoken"
        );
        let json = entry_json(&w);
        assert_eq!(json.get("cleanup"), Some(&json!("off")), "label");
        assert_eq!(
            json.get("summary"),
            Some(&json!(scriber_core::library::excerpt(SHORTCUT_GLYPHS))),
            "summary"
        );
        assert_eq!(
            json.get("summary_source"),
            Some(&json!("excerpt")),
            "source"
        );
    }

    #[test]
    fn shortcuts_are_written_after_an_unchanged_reply() {
        let w = World::default();
        let (mut d, job) = to_cleanup(&w, SHORTCUT);
        let s = cleaned(&w, &mut d, &job, Ok(SHORTCUT));
        assert_eq!(s.text, SHORTCUT_GLYPHS, "text");
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("unchanged")),
            "label"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(SHORTCUT),
            "as spoken"
        );
    }

    #[test]
    fn shortcuts_are_written_after_a_cleaned_reply_and_the_request_is_raw() {
        let w = World::default();
        w.files.set_vocabulary(Some("Claude\n"));
        let (mut d, job) = to_cleanup(&w, "Ask Claud to press command comma.");
        let s = cleaned(&w, &mut d, &job, Ok("Ask Claude to press command comma."));
        assert_eq!(s.text, "Ask Claude to press ⌘,.", "text");
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some("Ask Claud to press command comma."),
            "Whisper's text"
        );
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("cleaned")),
            "label"
        );
        assert!(
            w.cleaner.calls.borrow()[0].1.contains("command comma"),
            "the request was unconverted"
        );
    }

    #[test]
    fn shortcuts_are_written_after_a_rejected_reply() {
        let w = World::default();
        let (mut d, job) = to_cleanup(&w, SHORTCUT);
        let reply = format!("Here is the text: {SHORTCUT}");
        let s = cleaned(&w, &mut d, &job, Ok(&reply));
        assert_eq!(s.text, SHORTCUT_GLYPHS, "text");
        assert_eq!(
            entry_file(&w, "cleanup.reply.txt").as_deref(),
            Some(reply.as_str()),
            "reply verbatim"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(SHORTCUT),
            "as spoken"
        );
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("rejected-new-words")),
            "label"
        );
    }

    #[test]
    fn shortcuts_are_written_after_a_failed_model() {
        let w = World::default();
        let (mut d, job) = to_cleanup(&w, SHORTCUT);
        let s = cleaned(&w, &mut d, &job, Err("down"));
        assert_eq!(s.text, SHORTCUT_GLYPHS, "text");
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("failed")),
            "label"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(SHORTCUT),
            "as spoken"
        );
    }

    #[test]
    fn shortcuts_are_written_when_the_queue_refuses_the_cleanup() {
        let w = World::default();
        cleanup_on(&w);
        let p = w.library_cleaner_ports();
        let mut d = idle(&w);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(SHORTCUT.to_string()));
        w.queue.fail.set(true);
        let s = d.complete(w.run(&job), &p);
        assert_eq!(s.text, SHORTCUT_GLYPHS, "text");
        assert_eq!(*w.clipboard.writes.borrow(), [SHORTCUT_GLYPHS], "clipboard");
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("failed")),
            "label"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(SHORTCUT),
            "as spoken"
        );
    }

    #[test]
    fn the_summary_job_gets_the_glyphs() {
        let w = World::default();
        w.files
            .write(SETTINGS, br#"{"summaries":true,"summary_model":"late:1b"}"#)
            .unwrap();
        let _heard = heard_with(&w, &w.library_ports(), SHORTCUT);
        let summary = w
            .queue
            .jobs
            .borrow_mut()
            .iter()
            .find(|j| format!("{j:?}").contains("Summary"))
            .cloned()
            .unwrap();
        let _outcome = w.run_with(&summary, &w.library_ports());
        assert_eq!(
            *w.summarizer.transcripts.borrow(),
            [SHORTCUT_GLYPHS],
            "summarized with glyphs"
        );
    }

    #[test]
    fn a_retried_session_writes_the_glyphs() {
        let w = World::default();
        let p = w.library_ports();
        let mut d = idle(&w);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let seg = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Err("model exploded".to_string()));
        assert_eq!(d.complete(w.run(&seg), &p).phase, Phase::Failed, "failed");
        let retry = d.retry(&p).unwrap();
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(SHORTCUT.to_string()));
        let s = d.complete(w.run(retry.first().unwrap()), &p);
        assert_eq!(s.text, SHORTCUT_GLYPHS, "text");
    }

    #[test]
    fn copy_never_converts() {
        let w = World::default();
        let p = w.library_ports();
        let (mut d, _) = heard_with(&w, &p, SHORTCUT);
        d.copy("command-k", &p).unwrap();
        assert_eq!(d.snapshot(&p).text, "command-k", "kept as edited");
        assert_eq!(
            w.clipboard.writes.borrow().last().map(String::as_str),
            Some("command-k"),
            "clipboard"
        );
    }

    #[test]
    fn an_unchanged_reply_keeps_no_raw_text() {
        let w = World::default();
        let (mut d, job) = to_cleanup(&w, CLAWED);
        let s = cleaned(&w, &mut d, &job, Ok(CLAWED));
        assert_eq!(s.text, CLAWED, "the text");
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("unchanged")),
            "label"
        );
        assert_eq!(entry_file(&w, "transcript.raw.txt"), None, "no raw text");
    }

    #[test]
    fn a_rejected_reply_falls_back_to_the_raw_text_and_is_kept() {
        let w = World::default();
        let (mut d, job) = to_cleanup(&w, CLAWED);
        let reply = format!("Here is the text: {CLAWED}");
        let s = cleaned(&w, &mut d, &job, Ok(&reply));
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, CLAWED, "the raw text");
        assert_eq!(s.error, None, "no error");
        assert_eq!(s.notice.as_deref(), Some(COPIED), "copied as usual");
        assert_eq!(*w.clipboard.writes.borrow(), [CLAWED], "on the clipboard");
        assert_eq!(
            entry_file(&w, "cleanup.reply.txt").as_deref(),
            Some(reply.as_str()),
            "the reply"
        );
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("rejected-new-words")),
            "label"
        );
        assert_eq!(entry_file(&w, "transcript.raw.txt"), None, "no raw text");
    }

    #[test]
    fn a_cleanup_learned_name_is_saved_and_logged() {
        let w = World::default();
        let raw = "I want A-I-J-U on the board.";
        let reply =
            r#"{"replacements":[],"learned":["Aiju"],"transcript":"I want Aiju on the board."}"#;
        let (mut d, job) = to_cleanup(&w, raw);
        let s = cleaned(&w, &mut d, &job, Ok(reply));
        assert_eq!(s.text, "I want Aiju on the board.", "cleaned");
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("cleaned")),
            "label"
        );
        assert_eq!(entry_file(&w, "cleanup.reply.txt"), None, "no reply kept");
        assert_eq!(learned_file(&w), Some(b"Aiju\n".to_vec()), "learned.txt");
        assert_eq!(s.learned, strings(&["Aiju"]), "shown as learned");
        assert_eq!(
            learning_log(&w),
            [json!({
                "event": "learn",
                "started": "2026-10-26 14:03:09",
                "path": "learned.txt",
                "found": ["Aiju"],
                "added": ["Aiju"],
                "outcome": "saved",
                "error": null,
            })],
            "log"
        );
        let p = w.library_cleaner_ports();
        d.undo_learn(&p).unwrap();
        assert_eq!(learned_file(&w), Some(Vec::new()), "undone");
        assert!(d.snapshot(&p).learned.is_empty(), "forgotten");

        // With Ports.lexicon attached, an accepted cleanup with an ordinary
        // sentence-initial proposal keeps the cleaned transcript without
        // persisting or logging the ordinary word.
        let w2 = World::default();
        w2.lexicon.set(&["lead"]);
        w2.files.write(LEARNED, b"TightBeam\n").unwrap();
        let raw2 = "Leed the team.";
        let reply2 = r#"{"replacements":[{"from":"Leed","to":"Lead"}],"learned":["Lead"],"transcript":"Lead the team."}"#;
        let (mut d2, job2) = to_cleanup_with(&w2, &[], raw2);
        let p2 = w2.context_ports();
        w2.cleaner
            .answers
            .borrow_mut()
            .push_back(Ok(reply2.to_string()));
        let s2 = d2.complete(w2.run_with(&job2, &p2), &p2);
        assert_eq!(s2.text, "Lead the team.", "cleaned transcript kept");
        assert_eq!(
            entry_json(&w2).get("cleanup"),
            Some(&json!("cleaned")),
            "cleanup accepted"
        );
        assert!(s2.learned.is_empty(), "ordinary proposal vetoed");
        assert_eq!(
            learned_file(&w2),
            Some(b"TightBeam\n".to_vec()),
            "prior learned.txt unchanged"
        );
        assert!(learning_log(&w2).is_empty(), "nothing logged");
    }

    #[test]
    fn a_cleanup_that_learns_nothing_writes_no_line() {
        let w = World::default();
        let raw = "I want A-I-J-U on the board.";
        let reply = r#"{"replacements":[],"learned":[],"transcript":"I want Aiju on the board."}"#;
        let (mut d, job) = to_cleanup(&w, raw);
        let s = cleaned(&w, &mut d, &job, Ok(reply));
        assert_eq!(s.text, "I want Aiju on the board.", "cleaned");
        assert!(learning_log(&w).is_empty(), "no line");
        assert_eq!(learned_file(&w), None, "no file");
    }

    #[test]
    fn a_grounded_terminal_email_cleanup_reaches_the_clipboard() {
        let w = World::default();
        let raw = "Send the invoice to jane dot doe at example dot com.";
        let expected = "Send the invoice to jane.doe@example.com.";
        let reply = r#"{"replacements":[{"from":"jane dot doe at example dot com","to":"jane.doe@example.com"}],"learned":[],"transcript":"Send the invoice to jane.doe@example.com."}"#;
        let (mut d, job) = to_cleanup(&w, raw);
        let s = cleaned(&w, &mut d, &job, Ok(reply));
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, expected, "cleaned terminal address");
        assert_eq!(s.notice.as_deref(), Some(COPIED), "copied");
        assert_eq!(
            *w.clipboard.writes.borrow(),
            [expected],
            "terminal email reaches the clipboard"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(raw),
            "raw text kept"
        );
        assert_eq!(entry_file(&w, "cleanup.reply.txt"), None, "no reply kept");
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("cleaned")),
            "label"
        );
    }

    #[test]
    fn an_accepted_email_cleanup_leaves_default_learned_list_unwritten() {
        let w = World::default();
        let raw = "Email jane dot doe at example dot com.";
        let expected = "Email jane.doe@example.com.";
        let reply = r#"{"replacements":[{"from":"jane dot doe at example dot com","to":"jane.doe@example.com"}],"learned":["jane.doe@example.com"],"transcript":"Email jane.doe@example.com."}"#;
        let (mut d, job) = to_cleanup(&w, raw);
        let s = cleaned(&w, &mut d, &job, Ok(reply));
        assert_eq!(s.text, expected, "cleaned");
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("cleaned")),
            "accepted"
        );
        assert!(s.learned.is_empty(), "email is never shown as learned");
        assert!(learning_log(&w).is_empty(), "no learning log line");
        assert_eq!(
            learned_file(&w),
            None,
            "default learned.txt stays unwritten"
        );
    }

    #[test]
    fn a_rejected_cleanup_learns_nothing() {
        let w = World::default();
        let raw = "I want A-I-J-U on the board.";
        let reply = r#"{"replacements":[],"learned":["Aiju"],"transcript":"Here is the text: I want Aiju on the board."}"#;
        let (mut d, job) = to_cleanup(&w, raw);
        let s = cleaned(&w, &mut d, &job, Ok(reply));
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("rejected-new-words")),
            "rejected"
        );
        assert!(learning_log(&w).is_empty(), "no line");
        assert_eq!(learned_file(&w), None, "no file");
        assert_eq!(s.text, raw, "the raw text");
    }

    #[test]
    fn an_ungrounded_glossary_rejection_falls_back_to_raw_without_learning() {
        let w = World::default();
        w.files.set_vocabulary(Some("pironman01\n"));
        let raw = "Press command-backslash to check source pin won't and A-I-J-U.";
        let reply_transcript = "Press command-backslash to check pironman01 and Aiju.";
        let reply = format!(
            r#"{{"replacements":[],"learned":["Aiju"],"transcript":"{reply_transcript}"}}"#
        );
        let expected_final = "Press ⌘\\ to check source pin won't and A-I-J-U.";
        let (mut d, job) = to_cleanup(&w, raw);
        let s = cleaned(&w, &mut d, &job, Ok(&reply));
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert!(!s.post_processing, "post-processing cleared");
        assert_eq!(
            s.text, expected_final,
            "raw ASR fallback runs through finish transformations"
        );
        assert_eq!(s.raw_text.as_deref(), Some(raw), "raw text preserved");
        assert_eq!(
            *w.clipboard.writes.borrow(),
            [expected_final],
            "final text copied to clipboard"
        );
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("rejected-new-words")),
            "archived rejection label"
        );
        assert_eq!(
            entry_file(&w, "cleanup.reply.txt").as_deref(),
            Some(reply_transcript),
            "rejected reply archived"
        );
        assert!(s.learned.is_empty(), "snapshot learned stays empty");
        assert!(learning_log(&w).is_empty(), "no learning log events");
        assert_eq!(learned_file(&w), None, "learned storage untouched");
    }

    #[test]
    fn a_shared_target_collision_rejection_falls_back_to_raw_without_learning() {
        let w = World::default();
        let raw = "Check Jason Gaming and Ubuntu-vesttop and A-I-J-U today.";
        let reply_transcript = "Check jason-gaming and jason-gaming and Aiju today.";
        let reply = format!(
            r#"{{"replacements":[{{"from":"Jason Gaming","to":"jason-gaming"}},{{"from":"Ubuntu-vesttop","to":"jason-gaming"}}],"learned":["Aiju"],"transcript":"{reply_transcript}"}}"#
        );
        let (mut d, job) = to_cleanup(&w, raw);
        let s = cleaned(&w, &mut d, &job, Ok(&reply));
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert!(!s.post_processing, "post-processing cleared");
        assert_eq!(s.text, raw, "falls back to raw transcript");
        assert_eq!(s.raw_text.as_deref(), Some(raw), "raw text preserved");
        assert_eq!(
            *w.clipboard.writes.borrow(),
            [raw],
            "raw text copied to clipboard"
        );
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("rejected-new-words")),
            "archived rejection label"
        );
        assert_eq!(
            entry_file(&w, "cleanup.reply.txt").as_deref(),
            Some(reply_transcript),
            "rejected reply archived"
        );
        assert!(s.learned.is_empty(), "snapshot learned stays empty");
        assert!(learning_log(&w).is_empty(), "no learning log events");
        assert_eq!(learned_file(&w), None, "learned storage untouched");
    }

    #[test]
    fn an_unreadable_learned_list_still_finishes_with_the_clean_text() {
        let w = World::default();
        let raw = "I want A-I-J-U on the board.";
        let reply =
            r#"{"replacements":[],"learned":["Aiju"],"transcript":"I want Aiju on the board."}"#;
        let (mut d, job) = to_cleanup(&w, raw);
        w.files.write(LEARNED, &[0xff]).unwrap();
        let s = cleaned(&w, &mut d, &job, Ok(reply));
        assert_eq!(
            learning_log(&w),
            [json!({
                "event": "learn",
                "started": "2026-10-26 14:03:09",
                "path": "learned.txt",
                "found": ["Aiju"],
                "added": [],
                "outcome": "unreadable",
                "error": null,
            })],
            "log"
        );
        assert_eq!(learned_file(&w), Some(vec![0xff]), "untouched");
        assert_eq!(s.text, "I want Aiju on the board.", "the cleaned text");
    }

    #[test]
    fn a_cleanup_learned_term_is_enforced_in_the_finished_text() {
        let w = World::default();
        let raw = "I want a iju on the board, spelled A-I-J-U.";
        let reply = r#"{"replacements":[],"learned":["Aiju"],"transcript":"I want a iju on the board, spelled A-I-J-U."}"#;
        let (mut d, job) = to_cleanup(&w, raw);
        let s = cleaned(&w, &mut d, &job, Ok(reply));
        assert_eq!(
            s.text, "I want Aiju on the board, spelled A-I-J-U.",
            "enforced"
        );
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("unchanged")),
            "label"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(raw),
            "the original is kept"
        );
        assert_eq!(learned_file(&w), Some(b"Aiju\n".to_vec()), "learned.txt");
    }

    #[test]
    fn a_json_cleanup_reply_carries_all_three_fields() {
        let w = World::default();
        let raw = "Yukara says Aijo.";
        let reply = r#"{"replacements":[{"from":"Yukara","to":"Chie"},{"from":"Aijo","to":"Aiju"}],"learned":["Aiju"],"transcript":"Chie says Aiju."}"#;
        let (mut d, job) = to_cleanup(&w, raw);
        let s = cleaned(&w, &mut d, &job, Ok(reply));
        assert_eq!(s.text, "Yukara says Aiju.", "the revert and the kept fix");
        assert_eq!(learned_file(&w), Some(b"Aiju\n".to_vec()), "learned.txt");
        assert_eq!(
            learning_log(&w).first().and_then(|l| l.get("found")),
            Some(&json!(["Aiju"])),
            "the learned field arrived"
        );
    }

    #[test]
    fn a_braced_reply_that_is_not_a_reply_is_literal_text() {
        let w = World::default();
        let (mut d, job) = to_cleanup(&w, CLAWED);
        let s = cleaned(&w, &mut d, &job, Ok(r#"{"transcript":3}"#));
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("rejected-cut-off")),
            "treated as text"
        );
        assert_eq!(s.text, CLAWED, "the raw text");
    }

    #[test]
    fn a_failed_model_falls_back_to_the_raw_text() {
        let w = World::default();
        let (mut d, job) = to_cleanup(&w, CLAWED);
        let s = cleaned(&w, &mut d, &job, Err("down"));
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, CLAWED, "the raw text");
        assert_eq!(s.error, None, "no error");
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("failed")),
            "label"
        );
        assert_eq!(
            entry_json(&w).get("cleanup_error"),
            Some(&json!("down")),
            "why"
        );
        assert_eq!(entry_file(&w, "cleanup.reply.txt"), None, "no reply");
        assert_eq!(entry_file(&w, "transcript.raw.txt"), None, "no raw text");
    }

    #[test]
    fn a_queue_that_refuses_the_cleanup_finishes_with_the_raw_text() {
        let w = World::default();
        cleanup_on(&w);
        let p = w.library_cleaner_ports();
        let mut d = idle(&w);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(CLAWED.to_string()));
        w.queue.fail.set(true);
        let s = d.complete(w.run(&job), &p);
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, CLAWED, "the raw text");
        assert_eq!(*w.clipboard.writes.borrow(), [CLAWED], "copied");
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("failed")),
            "label"
        );
        assert!(w.cleaner.calls.borrow().is_empty(), "never asked");
    }

    /// A one-part session with `p`, paused and not yet done: its segment job.
    fn paused_part(d: &mut Dictation, p: &Ports<'_>) -> Job {
        d.new_session(p).unwrap();
        d.record(p).unwrap();
        d.pause(p).unwrap().unwrap()
    }

    #[test]
    fn post_processing_is_true_exactly_while_the_cleanup_is_outstanding() {
        let w = World::default();
        let (mut d, job) = to_cleanup(&w, CLAWED);
        let waiting = d.snapshot(&w.library_cleaner_ports());
        assert_eq!(
            (waiting.phase, waiting.pending, waiting.post_processing),
            (Phase::Transcribing, 0, true),
            "waiting for the cleanup"
        );
        let done = cleaned(&w, &mut d, &job, Ok(CLAUDE));
        assert_eq!(
            (done.phase, done.post_processing),
            (Phase::Finished, false),
            "accepted"
        );
    }

    #[test]
    fn post_processing_ends_with_a_rejected_or_failed_cleanup() {
        for reply in [
            Ok("I cannot help with that, sorry. Here is a long reply."),
            Err("down"),
        ] {
            let w = World::default();
            let (mut d, job) = to_cleanup(&w, CLAWED);
            let s = cleaned(&w, &mut d, &job, reply);
            assert_eq!(
                (s.phase, s.post_processing),
                (Phase::Finished, false),
                "{reply:?}"
            );
        }
    }

    #[test]
    fn post_processing_ends_when_the_queue_refuses_the_cleanup() {
        let w = World::default();
        cleanup_on(&w);
        let p = w.library_cleaner_ports();
        let mut d = idle(&w);
        let job = paused_part(&mut d, &p);
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(CLAWED.to_string()));
        w.queue.fail.set(true);
        let done = d.complete(w.run(&job), &p);
        assert_eq!((done.phase, done.post_processing), (Phase::Finished, false));
    }

    #[test]
    fn post_processing_waits_for_the_last_segment() {
        let w = World::default();
        cleanup_on(&w);
        let p = w.library_cleaner_ports();
        let mut d = idle(&w);
        let job = paused_part(&mut d, &p);
        assert!(d.done(&p).unwrap().is_none(), "paused");
        let s = d.snapshot(&p);
        assert_eq!(
            (s.phase, s.pending, s.post_processing),
            (Phase::Transcribing, 1, false),
            "a segment is pending"
        );
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(CLAWED.to_string()));
        let landed = d.complete(w.run(&job), &p);
        assert_eq!(
            (landed.phase, landed.pending, landed.post_processing),
            (Phase::Transcribing, 0, true),
            "the last segment landed"
        );
    }

    #[test]
    fn post_processing_is_false_without_a_cleanup_pass() {
        let w = World::default();
        let (_, off) = heard_with(&w, &w.cleaner_ports(), CLAWED);
        assert_eq!(
            (off.phase, off.post_processing),
            (Phase::Finished, false),
            "off"
        );
        let silent = World::default();
        cleanup_on(&silent);
        let (_, none) = heard_with(&silent, &silent.library_cleaner_ports(), "");
        assert_eq!(
            (none.phase, none.post_processing),
            (Phase::Finished, false),
            "nothing heard"
        );
    }

    #[test]
    fn post_processing_is_false_in_every_other_phase() {
        for phase in PHASES {
            if phase == Phase::Transcribing || phase == Phase::Finished {
                continue;
            }
            let w = World::default();
            cleanup_on(&w);
            let (d, _) = at(&w, phase);
            assert!(!snap(&d, &w).post_processing, "{phase:?}");
        }
        let w = World::default();
        cleanup_on(&w);
        let (mut paused, _) = at(&w, Phase::Paused);
        paused.discard(&w.ports()).unwrap();
        assert!(!snap(&paused, &w).post_processing, "after discard");
        let (mut finished, _) = at(&w, Phase::Finished);
        finished.new_session(&w.ports()).unwrap();
        assert!(!snap(&finished, &w).post_processing, "after new");
    }

    #[test]
    fn a_retry_with_cleanup_on_post_processes_only_after_the_parts_land() {
        let w = World::default();
        cleanup_on(&w);
        let p = w.library_cleaner_ports();
        let mut d = idle(&w);
        let seg = paused_part(&mut d, &p);
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Err("model exploded".to_string()));
        let failed = d.complete(w.run(&seg), &p);
        assert_eq!(
            (failed.phase, failed.post_processing),
            (Phase::Failed, false)
        );
        let retry = d.retry(&p).unwrap();
        let retrying = d.snapshot(&p);
        assert_eq!(
            (retrying.phase, retrying.pending, retrying.post_processing),
            (Phase::Transcribing, 1, false),
            "retrying"
        );
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(CLAWED.to_string()));
        let landed = d.complete(w.run(retry.first().unwrap()), &p);
        assert_eq!(
            (landed.phase, landed.pending, landed.post_processing),
            (Phase::Transcribing, 0, true),
            "cleanup outstanding"
        );
        let job = w.queue.jobs.borrow_mut().pop().unwrap();
        let done = cleaned(&w, &mut d, &job, Ok(CLAUDE));
        assert_eq!((done.phase, done.post_processing), (Phase::Finished, false));
    }

    #[test]
    fn with_cleanup_off_the_entry_says_so() {
        let w = World::default();
        let (_, s) = heard_with(&w, &w.library_cleaner_ports(), CLAWED);
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(entry_json(&w).get("cleanup"), Some(&json!("off")), "label");
        assert!(
            !entry_file(&w, "entry.json")
                .unwrap()
                .contains("cleanup_error"),
            "no cleanup_error key"
        );
    }

    #[test]
    fn a_silent_session_is_not_cleaned_up() {
        let w = World::default();
        cleanup_on(&w);
        let (_, s) = heard_with(&w, &w.library_cleaner_ports(), "");
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.notice.as_deref(), Some(NOTHING_HEARD), "nothing heard");
        assert!(w.queue.jobs.borrow().is_empty(), "no cleanup queued");
    }

    #[test]
    fn a_stale_or_late_cleanup_changes_nothing() {
        let w = World::default();
        let p = w.library_cleaner_ports();
        let (mut d, first) = to_cleanup(&w, CLAWED);
        let first = w.run_with(&first, &p);
        let _: Snapshot = d.complete(first.clone(), &p);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        let _: Snapshot = d.complete(w.run(&job), &p);
        let second = w.queue.jobs.borrow_mut().pop().unwrap();
        let before = d.snapshot(&p);
        assert_eq!(before.phase, Phase::Transcribing, "cleaning again");
        assert_eq!(
            d.complete(first, &p),
            before,
            "an outcome from the last session"
        );
        let second = w.run_with(&second, &p);
        let finished = d.complete(second.clone(), &p);
        assert_eq!(finished.phase, Phase::Finished, "finished");
        assert_eq!(d.complete(second, &p), finished, "a late duplicate");
    }

    #[test]
    fn a_cleanup_job_without_a_model_fails_closed() {
        let w = World::default();
        let p = w.library_cleaner_ports();
        let (mut d, job) = to_cleanup(&w, CLAWED);
        let outcome = w.run_with(&job, &w.library_ports());
        assert!(
            format!("{outcome:?}").contains(r#"result: Err("the cleanup model is off")"#),
            "{outcome:?}"
        );
        let s = d.complete(outcome.clone(), &p);
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, CLAWED, "the raw text");
        assert_eq!(
            entry_json(&w).get("cleanup_error"),
            Some(&json!("the cleanup model is off")),
            "why"
        );
        // A later Retry's transcription, with no cleanup running yet.
        let mut d2 = Dictation::default();
        d2.new_session(&p).unwrap();
        d2.record(&p).unwrap();
        let seg = d2.pause(&p).unwrap().unwrap();
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Err("model exploded".to_string()));
        assert!(d2.done(&p).unwrap().is_none(), "paused");
        let _: Snapshot = d2.complete(w.run(&seg), &p);
        let retry = d2.retry(&p).unwrap();
        let before = d2.snapshot(&p);
        assert_eq!(before.phase, Phase::Transcribing, "retrying");
        assert_eq!(retry.len(), 1, "one part");
        assert_eq!(d2.complete(outcome, &p), before, "no cleanup is running");
    }

    #[test]
    fn retry_goes_through_the_cleanup_too() {
        let w = World::default();
        cleanup_on(&w);
        let p = w.cleaner_ports();
        let mut d = idle(&w);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let seg = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Err("model exploded".to_string()));
        assert_eq!(d.complete(w.run(&seg), &p).phase, Phase::Failed, "failed");
        let retry = d.retry(&p).unwrap();
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(CLAWED.to_string()));
        let s = d.complete(w.run(retry.first().unwrap()), &p);
        assert_eq!(s.phase, Phase::Transcribing, "cleaning");
        let job = w.queue.jobs.borrow_mut().pop().unwrap();
        w.cleaner.answers.borrow_mut().push_back(Ok(
            "Ask Claude Claude Claude Claude to check the board.".to_string(),
        ));
        w.files.set_vocabulary(Some("Claude"));
        let done = d.complete(w.run_with(&job, &p), &p);
        assert_eq!(done.phase, Phase::Finished, "finished");
        assert_eq!(
            done.text, CLAWED,
            "Claude was not a term when the part was heard"
        );
        assert_eq!(w.cleaner.calls.borrow().len(), 1, "asked once");
    }

    #[test]
    fn at_most_two_hundred_terms_are_sent() {
        let w = World::default();
        let terms: Vec<String> = (1..=201).map(|n| format!("t{n}")).collect();
        w.files.set_vocabulary(Some(&terms.join("\n")));
        let (_, job) = to_cleanup(&w, CLAWED);
        let _outcome = w.run_with(&job, &w.library_cleaner_ports());
        let calls = w.cleaner.calls.borrow();
        let (_, request) = calls.first().unwrap();
        assert!(request.contains("\nt200\n"), "the 200th term");
        assert!(!request.contains("t201"), "not the 201st");
    }

    #[test]
    fn a_quit_during_cleanup_leaves_the_session_to_retry() {
        let w = World::default();
        let (_, _job) = to_cleanup(&w, CLAWED);
        let s = snap(&Dictation::recover(&w.ports()), &w);
        assert_eq!(s.phase, Phase::Failed, "failed");
        assert_eq!(
            s.error.as_deref(),
            Some(
                "The last session was not transcribed. Retry to transcribe its 1 recorded part, or start a new session."
            ),
            "retry offered"
        );
        assert_eq!(w.files.segments(), 1, "the part is kept");
    }

    #[test]
    fn a_raw_text_that_cannot_be_kept_fails_the_archive() {
        let w = World::default();
        w.files.set_vocabulary(Some("Claude"));
        let (mut d, job) = to_cleanup(&w, "Ask Claud to check the board.");
        *w.files.fail_write_suffix.borrow_mut() = Some("transcript.raw.txt".to_string());
        let s = cleaned(&w, &mut d, &job, Ok(CLAUDE));
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.text, CLAUDE, "the cleaned text");
        assert_eq!(entry_file(&w, "entry.json"), None, "no entry");
        assert_eq!(w.files.segments(), 1, "the part stays");
        assert_eq!(s.library_revision, 0, "the library is unchanged");
    }

    #[test]
    fn only_the_context_ports_carry_the_word_list() {
        let w = World::default();
        assert!(w.ports().lexicon.is_none(), "new leaves no lexicon");
        assert!(w.library_ports().lexicon.is_none(), "the library alone");
        assert!(w.cleaner_ports().lexicon.is_none(), "the cleaner alone");
        assert!(w.library_cleaner_ports().lexicon.is_none(), "both alone");
        assert!(
            w.context_ports().lexicon.is_some(),
            "the context ports carry the lexicon"
        );
    }

    #[test]
    fn the_context_terms_follow_the_user_terms_in_the_cleanup_glossary() {
        let w = World::default();
        w.files.set_vocabulary(Some("Rust\nTightBeam\n"));
        w.lexicon.set(&["use", "and"]);
        let (_d, job) = to_cleanup_with(&w, &["use tightbeam and StreamRecorder"], CLAWED);
        let _ran = w.run_with(&job, &w.context_ports());
        let requests = w.cleaner.calls.borrow();
        let (_, request) = requests.first().unwrap();
        assert!(
            request.starts_with("Glossary:\nRust\nTightBeam\nStreamRecorder\n\nTranscript:\n"),
            "{request:?}"
        );
    }

    #[test]
    fn a_context_term_never_repeats_a_user_term() {
        let w = World::default();
        w.files.set_vocabulary(Some("Rust\nTightBeam\n"));
        w.lexicon.set(&["ask"]);
        let (_d, job) = to_cleanup_with(&w, &["Ask TightBeam Zed"], CLAWED);
        let _ran = w.run_with(&job, &w.context_ports());
        let requests = w.cleaner.calls.borrow();
        let (_, request) = requests.first().unwrap();
        assert!(
            request.starts_with("Glossary:\nRust\nTightBeam\nZed\n\nTranscript:\n"),
            "{request:?}"
        );
    }

    #[test]
    fn the_user_terms_are_never_pushed_out_by_the_context() {
        let w = World::default();
        let mut vocabulary = String::new();
        for n in 0..200 {
            writeln!(vocabulary, "term{n}").unwrap();
        }
        w.files.set_vocabulary(Some(&vocabulary));
        let (_d, job) = to_cleanup_with(&w, &["Zebra"], CLAWED);
        let _ran = w.run_with(&job, &w.context_ports());
        let requests = w.cleaner.calls.borrow();
        let (_, request) = requests.first().unwrap();
        let block = glossary_block(request);
        let lines: Vec<&str> = block.lines().collect();
        assert_eq!(lines.len(), 201, "200 user terms and 1 context term");
        for (n, line) in lines.iter().take(200).enumerate() {
            assert_eq!(*line, format!("term{n}"), "the user's term {n}");
        }
        assert_eq!(lines.get(200), Some(&"Zebra"), "the context term last");
    }

    #[test]
    fn the_context_leaves_whispers_prompt_alone() {
        let w = World::default();
        w.lexicon.set(&["use"]);
        w.files.write(LEARNED, b"tightbeam\n").unwrap();
        w.files.set_vocabulary(Some("Rust\n"));
        let (_d, _job) = to_cleanup_with(&w, &["Use StreamRecorder"], CLAWED);
        let calls = w.transcriber.calls.borrow();
        assert_eq!(
            calls.first().and_then(|(_, prompt)| prompt.clone()),
            Some(format!("{STYLE} Glossary: tightbeam, Rust.")),
            "the prompt is the user's glossary alone"
        );
        let hints = w.transcriber.hints.borrow();
        let hint = hints.first().unwrap();
        assert_eq!(
            hint,
            &TranscribeHint {
                terms: Vec::new(),
                prompt: Some(format!("{STYLE} Glossary: tightbeam, Rust.")),
                context: None,
            },
            "Whisper consumes prompt only on the default path, leaving terms empty and context absent"
        );
    }

    #[test]
    fn the_context_is_read_once_and_both_halves_are_snapshotted() {
        let w = World::default();
        w.lexicon.set(&["use", "ask"]);
        let (mut d, job) = to_cleanup_with(&w, &["Use StreamRecorder"], CLAWED);
        d.set_context(strings(&["Ask Zed"]));
        let p = w.context_ports();
        let _done = d.complete(w.run_with(&job, &p), &p);
        let requests = w.cleaner.calls.borrow();
        let (_, request) = requests.first().unwrap();
        assert!(
            request.starts_with("Glossary:\nStreamRecorder\n\nTranscript:\n"),
            "{request:?}"
        );
        assert!(!request.contains("Zed"), "{request:?}");
        assert!(!format!("{job:?}").contains("Zed"), "{job:?}");
        assert_eq!(
            entry_file(&w, "context.json").as_deref(),
            Some(r#"{"turns":["Use StreamRecorder"],"terms":["StreamRecorder"]}"#),
            "the turns as they stood at build time"
        );
    }

    #[test]
    fn a_new_session_keeps_the_embedders_turns() {
        let w = World::default();
        w.lexicon.set(&["use"]);
        let (mut d, first) = to_cleanup_with(&w, &["Use StreamRecorder"], CLAWED);
        let p = w.context_ports();
        let finished = d.complete(w.run_with(&first, &p), &p);
        assert_eq!(finished.phase, Phase::Finished, "the first session");
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let segment = d.pause(&p).unwrap().unwrap();
        let _done = d.done(&p).unwrap();
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(CLAWED.to_string()));
        let s = d.complete(w.run(&segment), &p);
        assert_eq!(s.phase, Phase::Transcribing, "waiting for the cleanup");
        let second = w.queue.jobs.borrow_mut().pop().unwrap();
        let _ran = w.run_with(&second, &p);
        let requests = w.cleaner.calls.borrow();
        let (_, request) = requests.get(1).unwrap();
        assert!(
            request.starts_with("Glossary:\nStreamRecorder\n\nTranscript:\n"),
            "{request:?}"
        );
    }

    #[test]
    fn a_discarded_session_keeps_the_embedders_turns() {
        let w = World::default();
        w.lexicon.set(&["use"]);
        cleanup_on(&w);
        let p = w.context_ports();
        let mut d = idle(&w);
        d.set_context(strings(&["Use StreamRecorder"]));
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        d.discard(&p).unwrap();
        d.record(&p).unwrap();
        let segment = d.pause(&p).unwrap().unwrap();
        let _done = d.done(&p).unwrap();
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(CLAWED.to_string()));
        let s = d.complete(w.run(&segment), &p);
        assert_eq!(s.phase, Phase::Transcribing, "waiting for the cleanup");
        let job = w.queue.jobs.borrow_mut().pop().unwrap();
        let _ran = w.run_with(&job, &p);
        let requests = w.cleaner.calls.borrow();
        let (_, request) = requests.first().unwrap();
        assert!(
            request.starts_with("Glossary:\nStreamRecorder\n\nTranscript:\n"),
            "{request:?}"
        );
    }

    #[test]
    fn clear_context_forgets_the_turns() {
        let w = World::default();
        w.lexicon.set(&["use"]);
        cleanup_on(&w);
        let p = w.context_ports();
        let mut d = idle(&w);
        d.set_context(strings(&["Use StreamRecorder"]));
        d.clear_context();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let segment = d.pause(&p).unwrap().unwrap();
        let _done = d.done(&p).unwrap();
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(CLAWED.to_string()));
        let s = d.complete(w.run(&segment), &p);
        assert_eq!(s.phase, Phase::Transcribing, "waiting for the cleanup");
        let job = w.queue.jobs.borrow_mut().pop().unwrap();
        let _ran = w.run_with(&job, &p);
        let requests = w.cleaner.calls.borrow();
        let (_, request) = requests.first().unwrap();
        assert!(
            request.starts_with("Glossary: none\n\nTranscript:\n"),
            "{request:?}"
        );
    }

    #[test]
    fn a_recovered_session_has_no_context() {
        let w = World::default();
        w.lexicon.set(&["use"]);
        let (mut d, job) = to_cleanup(&w, CLAWED);
        let _done = d.complete(
            w.run_with(&job, &w.library_cleaner_ports()),
            &w.library_cleaner_ports(),
        );
        let requests = w.cleaner.calls.borrow();
        let (_, request) = requests.first().unwrap();
        assert!(
            request.starts_with("Glossary: none\n\nTranscript:\n"),
            "{request:?}"
        );
        drop(requests);
        assert_eq!(entry_file(&w, "context.json"), None, "no context file");
    }

    #[test]
    fn set_context_and_clear_context_leave_the_snapshot_alone() {
        let w = World::default();
        let p = w.context_ports();
        let mut d = idle(&w);
        let before = d.snapshot(&p);
        d.set_context(strings(&["Ask StreamRecorder"]));
        assert_eq!(
            d.snapshot(&p),
            before,
            "set_context leaves the snapshot alone"
        );
        d.clear_context();
        assert_eq!(
            d.snapshot(&p),
            before,
            "clear_context leaves the snapshot alone"
        );
    }

    #[test]
    fn context_terms_are_never_learned() {
        let w = World::default();
        w.files.set_vocabulary(Some("Rust\n"));
        w.lexicon.set(&["use"]);
        let (mut d, job) = to_cleanup_with(&w, &["Use StreamRecorder"], CLAWED);
        let reply = format!(
            r#"{{"replacements":[],"learned":["StreamRecorder"],"transcript":"{CLAWED}"}}"#
        );
        let s = cleaned(&w, &mut d, &job, Ok(&reply));
        assert_eq!(s.phase, Phase::Finished, "the reply is accepted");
        assert_eq!(learned_file(&w), None, "nothing learned");
        assert!(learning_log(&w).is_empty(), "no learning log line");
        assert_eq!(
            w.files.files.borrow().get("vocabulary.txt"),
            Some(&b"Rust\n".to_vec()),
            "the glossary is untouched"
        );
    }

    #[test]
    fn context_symbol_terms_clean_up_and_are_never_learned() {
        let cases = [
            (
                "Assign a /56 prefix.",
                "Assign a slash 56 prefix.",
                "/56 (spoken: slash 56 or forward slash 56)",
                "slash 56",
                "/56",
                "Assign a /56 prefix.",
            ),
            (
                "Assign a /56 prefix.",
                "Assign a forward slash 56 prefix.",
                "/56 (spoken: slash 56 or forward slash 56)",
                "forward slash 56",
                "/56",
                "Assign a /56 prefix.",
            ),
            (
                "Run `/model` now.",
                "Run slash model now.",
                "/model (spoken: slash model or forward slash model)",
                "slash model",
                "/model",
                "Run /model now.",
            ),
            (
                "Never commit with --no-verify.",
                "Never commit with dash dash no verify.",
                "--no-verify (spoken: dash dash no verify or double dash no verify)",
                "dash dash no verify",
                "--no-verify",
                "Never commit with --no-verify.",
            ),
            (
                "Check `.env` first.",
                "Check dot env first.",
                ".env (spoken: dot env)",
                "dot env",
                ".env",
                "Check .env first.",
            ),
            (
                "Expand $HOME in the script.",
                "Expand dollar home in the script.",
                "$HOME (spoken: dollar home or dollar sign home)",
                "dollar home",
                "$HOME",
                "Expand $HOME in the script.",
            ),
            (
                "Ask @vortac-lead.",
                "Ask at vortac lead.",
                "@vortac-lead (spoken: at vortac lead)",
                "at vortac lead",
                "@vortac-lead",
                "Ask @vortac-lead.",
            ),
        ];

        for (turn, heard, hint_line, from, to, expected) in cases {
            let w = World::default();
            w.lexicon.set(&[
                "assign", "a", "prefix", "run", "now", "never", "commit", "with", "check", "first",
                "expand", "in", "the", "script", "ask",
            ]);
            let (mut d, job) = to_cleanup_with(&w, &[turn], heard);
            let reply = format!(
                r#"{{"replacements":[{{"from":"{from}","to":"{to}"}}],"learned":["{to}"],"transcript":"{expected}"}}"#
            );
            let s = cleaned(&w, &mut d, &job, Ok(&reply));
            assert_eq!(s.phase, Phase::Finished, "finished for {to}");
            assert_eq!(s.text, expected, "cleaned written transcript for {to}");
            let requests = w.cleaner.calls.borrow();
            let (_, request) = requests.first().unwrap();
            assert!(
                glossary_block(request)
                    .lines()
                    .any(|line| line == hint_line),
                "expected {hint_line:?} in {request:?}"
            );
            drop(requests);
            assert_eq!(learned_file(&w), None, "nothing learned for {to}");
            assert!(learning_log(&w).is_empty(), "no learning log line for {to}");
        }
    }

    #[test]
    fn one_context_turn_is_written_to_context_json() {
        let w = World::default();
        w.lexicon.set(&["use"]);
        let (mut d, job) = to_cleanup_with(&w, &["Use StreamRecorder"], CLAWED);
        let _done = cleaned(&w, &mut d, &job, Ok(CLAWED));
        assert_eq!(
            entry_file(&w, "context.json").as_deref(),
            Some(r#"{"turns":["Use StreamRecorder"],"terms":["StreamRecorder"]}"#),
            "compact, turns verbatim"
        );
    }

    #[test]
    fn two_context_turns_are_written_oldest_first() {
        let w = World::default();
        w.lexicon.set(&["use", "ask"]);
        let (mut d, job) = to_cleanup_with(&w, &["Use StreamRecorder", "Ask Zed"], CLAWED);
        let _done = cleaned(&w, &mut d, &job, Ok(CLAWED));
        assert_eq!(
            entry_file(&w, "context.json").as_deref(),
            Some(r#"{"turns":["Use StreamRecorder","Ask Zed"],"terms":["Zed","StreamRecorder"]}"#),
            "both turns, the later term first"
        );
    }

    #[test]
    fn a_context_with_cleanup_off_writes_no_terms() {
        let w = World::default();
        w.lexicon.set(&["use"]);
        let p = w.library_ports();
        let mut d = idle(&w);
        d.set_context(strings(&["Use StreamRecorder"]));
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let segment = d.pause(&p).unwrap().unwrap();
        let _done = d.done(&p).unwrap();
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(CLAWED.to_string()));
        let s = d.complete(w.run(&segment), &p);
        assert_eq!(s.phase, Phase::Finished, "no cleanup ran");
        assert_eq!(
            entry_file(&w, "context.json").as_deref(),
            Some(r#"{"turns":["Use StreamRecorder"],"terms":[]}"#),
            "the turns alone"
        );
    }

    #[test]
    fn a_context_file_that_cannot_be_written_fails_the_archive() {
        let w = World::default();
        w.lexicon.set(&["use"]);
        let (mut d, job) = to_cleanup_with(&w, &["Use StreamRecorder"], CLAWED);
        *w.files.fail_write_suffix.borrow_mut() = Some("context.json".to_string());
        let s = cleaned(&w, &mut d, &job, Ok(CLAWED));
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(entry_file(&w, "entry.json"), None, "no entry");
        assert_eq!(w.files.segments(), 1, "the part stays");
        assert_eq!(s.library_revision, 0, "the library is unchanged");
    }

    /// A one-part library session up to its queued summary job, which is
    /// taken off the queue.
    fn to_summary(w: &World) -> Job {
        let mut d = idle(w);
        let _: Snapshot = library_session(w, &mut d, 1);
        let mut jobs = w.queue.jobs.borrow_mut();
        let at = jobs
            .iter()
            .position(|j| format!("{j:?}").contains("Summary"))
            .unwrap();
        jobs.remove(at)
    }

    fn summary_model_in_entry(w: &World) -> Option<Value> {
        let id = library_ids(w).into_iter().next().unwrap();
        let bytes = w.files.read(&entry_path(&id, "entry.json")).unwrap();
        let entry: Value = serde_json::from_slice(&bytes).unwrap();
        entry.get("summary_model").cloned()
    }

    #[test]
    fn with_no_model_saved_the_summary_asks_for_the_default() {
        let w = World::default();
        let job = to_summary(&w);
        let _outcome = w.run_with(&job, &w.library_ports());
        assert_eq!(*w.summarizer.models.borrow(), [""], "the default");
        assert_eq!(summary_model_in_entry(&w), Some(json!("")), "recorded");
    }

    #[test]
    fn the_saved_summary_model_is_asked_and_recorded() {
        let w = World::default();
        w.files
            .write(SETTINGS, br#"{"summary_model":"gemma3:4b"}"#)
            .unwrap();
        let job = to_summary(&w);
        let _outcome = w.run_with(&job, &w.library_ports());
        assert_eq!(*w.summarizer.models.borrow(), ["gemma3:4b"], "asked");
        assert_eq!(
            summary_model_in_entry(&w),
            Some(json!("gemma3:4b")),
            "recorded"
        );
    }

    #[test]
    fn the_summary_model_is_read_when_the_job_runs() {
        let w = World::default();
        let job = to_summary(&w);
        w.files
            .write(SETTINGS, br#"{"summaries":true,"summary_model":"late:1b"}"#)
            .unwrap();
        let _outcome = w.run_with(&job, &w.library_ports());
        assert_eq!(*w.summarizer.models.borrow(), ["late:1b"], "asked");
        assert_eq!(
            summary_model_in_entry(&w),
            Some(json!("late:1b")),
            "recorded"
        );
    }

    #[test]
    fn cleanup_and_summary_each_ask_their_own_model() {
        let w = World::default();
        w.files
            .write(
                SETTINGS,
                br#"{"cleanup":true,"cleanup_model":"gemma3:4b","summary_model":"qwen3:8b"}"#,
            )
            .unwrap();
        let p = w.library_cleaner_ports();
        let (mut d, _) = heard_with(&w, &p, CLAWED);
        let cleanup = w.queue.jobs.borrow_mut().pop().unwrap();
        assert!(format!("{cleanup:?}").contains("Cleanup"), "{cleanup:?}");
        let _: Snapshot = d.complete(w.run_with(&cleanup, &p), &p);
        let summary = w.queue.jobs.borrow_mut().pop().unwrap();
        assert!(format!("{summary:?}").contains("Summary"), "{summary:?}");
        let _outcome = w.run_with(&summary, &p);
        assert_eq!(*w.cleaner.models.borrow(), ["gemma3:4b"], "cleanup");
        assert_eq!(*w.summarizer.models.borrow(), ["qwen3:8b"], "summary");
    }

    #[test]
    fn the_cleanup_model_is_read_when_the_job_runs() {
        let w = World::default();
        let (_, job) = to_cleanup(&w, CLAWED);
        w.files
            .write(SETTINGS, br#"{"cleanup":true,"cleanup_model":"late:1b"}"#)
            .unwrap();
        let _outcome = w.run_with(&job, &w.library_cleaner_ports());
        assert_eq!(*w.cleaner.models.borrow(), ["late:1b"], "asked");
    }

    // The microphone: which device each Record and Resume opens, the
    // fallback to the Mac default, and the decision log.

    fn save_input(w: &World, name: &str) {
        let bytes = serde_json::to_vec(&json!({ "input_device": name })).unwrap();
        w.files.write(SETTINGS, &bytes).unwrap();
    }

    fn opened(w: &World) -> Vec<String> {
        w.recorder.opened.borrow().clone()
    }

    fn log_lines(w: &World) -> Vec<String> {
        w.files
            .read(MICROPHONE_LOG)
            .map(|b| String::from_utf8(b).unwrap())
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn start_lines(w: &World) -> usize {
        log_lines(w)
            .iter()
            .filter(|l| l.starts_with(r#"{"event":"start""#))
            .count()
    }

    #[test]
    fn the_fallback_sentence_is_pinned() {
        assert_eq!(
            input_fallback("Jabra Evolve 65", "MacBook Pro Microphone"),
            "Jabra Evolve 65 is not available, so this part is recording from the Mac default, MacBook Pro Microphone.",
            "sentence"
        );
    }

    #[test]
    fn the_log_path_is_pinned() {
        assert_eq!(MICROPHONE_LOG, "microphone-log.jsonl", "path");
    }

    #[test]
    fn with_no_choice_record_opens_the_mac_default() {
        let w = World::default();
        let (d, _) = at(&w, Phase::Recording);
        assert_eq!(opened(&w), [""], "asked for the default");
        let s = snap(&d, &w);
        assert_eq!(s.notice, None, "no notice");
        assert_eq!(s.microphone.as_deref(), Some("Fake Mic"), "opened");
        assert_eq!(start_lines(&w), 1, "one start line");
    }

    #[test]
    fn a_chosen_device_is_opened() {
        let w = World::default();
        save_input(&w, "AirPods Pro");
        let (d, _) = at(&w, Phase::Recording);
        assert_eq!(opened(&w), ["AirPods Pro"], "asked for the choice");
        let s = snap(&d, &w);
        assert_eq!(s.notice, None, "no notice");
        assert_eq!(s.microphone.as_deref(), Some("AirPods Pro"), "opened");
        assert_eq!(start_lines(&w), 1, "one start line");
    }

    #[test]
    fn a_missing_device_falls_back_to_the_mac_default_and_says_so() {
        let w = World::default();
        save_input(&w, "Jabra");
        w.recorder
            .unavailable
            .borrow_mut()
            .push("Jabra".to_string());
        let (d, _) = at(&w, Phase::Recording);
        assert_eq!(opened(&w), ["Jabra", ""], "then the default");
        let s = snap(&d, &w);
        assert_eq!(s.phase, Phase::Recording, "recording");
        assert_eq!(s.microphone.as_deref(), Some("Fake Mic"), "the default");
        assert_eq!(
            s.notice,
            Some(input_fallback("Jabra", "Fake Mic")),
            "says so"
        );
        assert_eq!(
            w.files.read(SETTINGS).unwrap(),
            br#"{"input_device":"Jabra"}"#,
            "the choice is kept"
        );
        assert_eq!(start_lines(&w), 1, "one start line");
    }

    #[test]
    fn record_is_refused_only_when_the_mac_default_fails_too() {
        let w = World::default();
        save_input(&w, "Jabra");
        w.recorder
            .unavailable
            .borrow_mut()
            .push("Jabra".to_string());
        *w.recorder.start_error.borrow_mut() = Some("no mic".to_string());
        let (mut d, _) = at(&w, Phase::Ready);
        let before = snap(&d, &w);
        assert_eq!(
            d.record(&w.ports()),
            Err(DictationError::Recorder(PortError("no mic".to_string()))),
            "the second error"
        );
        assert_eq!(*w.recorder.calls.borrow(), ["start", "start"], "two tries");
        assert_eq!(snap(&d, &w), before, "unchanged");
        assert_eq!(start_lines(&w), 1, "one start line");
    }

    #[test]
    fn resume_is_refused_only_when_the_mac_default_fails_too() {
        let w = World::default();
        save_input(&w, "AirPods Pro");
        let (mut d, _) = at(&w, Phase::Paused);
        save_input(&w, "Jabra");
        w.recorder
            .unavailable
            .borrow_mut()
            .push("Jabra".to_string());
        *w.recorder.start_error.borrow_mut() = Some("no mic".to_string());
        let before = snap(&d, &w);
        assert_eq!(
            d.resume(&w.ports()),
            Err(DictationError::Recorder(PortError("no mic".to_string()))),
            "the second error"
        );
        assert_eq!(
            *w.recorder.calls.borrow(),
            ["start", "stop", "start", "start"],
            "two tries"
        );
        let s = snap(&d, &w);
        assert_eq!(s, before, "unchanged");
        assert_eq!(s.phase, Phase::Paused, "paused");
        assert_eq!(s.microphone.as_deref(), Some("AirPods Pro"), "the earlier");
        assert_eq!(start_lines(&w), 2, "one start line per attempt");
    }

    #[test]
    fn with_no_choice_a_failing_default_is_tried_once() {
        let w = World::default();
        *w.recorder.start_error.borrow_mut() = Some("no mic".to_string());
        let (mut d, _) = at(&w, Phase::Ready);
        assert_eq!(
            d.record(&w.ports()),
            Err(DictationError::Recorder(PortError("no mic".to_string()))),
            "refused"
        );
        assert_eq!(*w.recorder.calls.borrow(), ["start"], "one try");
        assert_eq!(snap(&d, &w).microphone, None, "nothing opened");
        assert_eq!(start_lines(&w), 1, "one start line");
    }

    #[test]
    fn a_choice_made_while_paused_applies_at_resume() {
        let w = World::default();
        save_input(&w, "AirPods Pro");
        let (mut d, jobs) = at(&w, Phase::Paused);
        save_input(&w, "MacBook Pro Microphone");
        assert_eq!(*w.recorder.calls.borrow(), ["start", "stop"], "not yet");
        for job in &jobs {
            finish(&mut d, &w, job);
        }
        assert_eq!(
            *w.recorder.calls.borrow(),
            ["start", "stop"],
            "the job leaves it"
        );
        d.resume(&w.ports()).unwrap();
        assert_eq!(
            opened(&w),
            ["AirPods Pro", "MacBook Pro Microphone"],
            "the new choice"
        );
        assert_eq!(
            snap(&d, &w).microphone.as_deref(),
            Some("MacBook Pro Microphone"),
            "opened"
        );
        assert_eq!(start_lines(&w), 2, "one start line per attempt");
    }

    #[test]
    fn the_fallback_notice_goes_at_pause_and_returns_at_a_resume_that_falls_back() {
        let w = World::default();
        save_input(&w, "Jabra");
        w.recorder
            .unavailable
            .borrow_mut()
            .push("Jabra".to_string());
        let (mut d, _) = at(&w, Phase::Paused);
        assert_eq!(snap(&d, &w).notice, None, "gone at pause");
        d.resume(&w.ports()).unwrap();
        assert_eq!(
            snap(&d, &w).notice,
            Some(input_fallback("Jabra", "Fake Mic")),
            "set again"
        );
    }

    #[test]
    fn the_microphone_follows_the_session() {
        let w = World::default();
        let p = w.ports();
        let mut d = idle(&w);
        d.new_session(&p).unwrap();
        assert_eq!(snap(&d, &w).microphone, None, "before the first record");
        save_input(&w, "AirPods Pro");
        d.record(&p).unwrap();
        assert_eq!(
            snap(&d, &w).microphone.as_deref(),
            Some("AirPods Pro"),
            "record"
        );
        let _job = d.pause(&p).unwrap();
        assert_eq!(
            snap(&d, &w).microphone.as_deref(),
            Some("AirPods Pro"),
            "paused"
        );
        save_input(&w, "");
        d.resume(&p).unwrap();
        assert_eq!(
            snap(&d, &w).microphone.as_deref(),
            Some("Fake Mic"),
            "resume"
        );
        d.discard(&p).unwrap();
        assert_eq!(snap(&d, &w).microphone, None, "discard");
        let (mut finished, _) = at(&w, Phase::Finished);
        assert!(
            snap(&finished, &w).microphone.is_some(),
            "kept when finished"
        );
        finished.new_session(&p).unwrap();
        assert_eq!(snap(&finished, &w).microphone, None, "new");
    }

    #[test]
    fn each_segment_is_resampled_on_its_own_whatever_its_device_format() {
        let w = World::default();
        {
            let mut captures = w.recorder.captures.borrow_mut();
            captures.push_back(Ok(Captured::new(vec![0.5; 96_000], 2, 48_000)));
            captures.push_back(Ok(Captured::new(vec![0.5; 16_000], 1, 16_000)));
        }
        let p = w.ports();
        let (mut d, mut jobs) = at(&w, Phase::Paused);
        save_input(&w, "AirPods Pro");
        d.resume(&p).unwrap();
        jobs.extend(d.pause(&p).unwrap());
        assert_eq!(snap(&d, &w).recorded_ms, 2_000, "two seconds");
        for index in [0, 1] {
            let samples = decode_wav(&w.files.segment(index).unwrap()).unwrap();
            assert_eq!(samples.len(), 16_000, "segment {index}");
        }
        for job in &jobs {
            finish(&mut d, &w, job);
        }
        let counts: Vec<usize> = w.transcriber.calls.borrow().iter().map(|c| c.0).collect();
        assert_eq!(counts, [16_000, 16_000], "each at 16 kHz mono");
    }

    #[test]
    fn a_device_that_answers_another_name_is_logged_as_a_mismatch() {
        let w = World::default();
        save_input(&w, "AirPods Pro");
        *w.recorder.answers_as.borrow_mut() = Some("Other Mic".to_string());
        let (d, _) = at(&w, Phase::Recording);
        assert_eq!(snap(&d, &w).phase, Phase::Recording, "carries on");
        assert_eq!(
            log_lines(&w),
            [
                r#"{"event":"start","started":null,"action":"record","wanted":"AirPods Pro","opened":"Other Mic","outcome":"opened","first_error":null,"second_error":null,"mismatch":true,"split_ms":0}"#
            ],
            "mismatch"
        );
    }

    #[test]
    fn each_start_outcome_is_logged_exactly() {
        let w = World::default();
        let _session = at(&w, Phase::Recording);
        assert_eq!(
            w.files.read(MICROPHONE_LOG).unwrap(),
            br#"{"event":"start","started":null,"action":"record","wanted":"","opened":"Fake Mic","outcome":"opened","first_error":null,"second_error":null,"mismatch":false,"split_ms":0}
"#,
            "opened"
        );

        let w2 = World::default();
        save_input(&w2, "Jabra");
        w2.recorder
            .unavailable
            .borrow_mut()
            .push("Jabra".to_string());
        let _session2 = at(&w2, Phase::Recording);
        assert_eq!(
            log_lines(&w2),
            [
                r#"{"event":"start","started":null,"action":"record","wanted":"Jabra","opened":"Fake Mic","outcome":"fallback","first_error":"gone","second_error":null,"mismatch":false,"split_ms":0}"#
            ],
            "fallback"
        );

        let w3 = World::default();
        save_input(&w3, "Jabra");
        w3.recorder
            .unavailable
            .borrow_mut()
            .push("Jabra".to_string());
        *w3.recorder.start_error.borrow_mut() = Some("no mic".to_string());
        let (mut d3, _) = at(&w3, Phase::Ready);
        assert!(d3.record(&w3.ports()).is_err(), "refused");
        assert_eq!(
            log_lines(&w3),
            [
                r#"{"event":"start","started":null,"action":"record","wanted":"Jabra","opened":null,"outcome":"failed","first_error":"gone","second_error":"no mic","mismatch":false,"split_ms":0}"#
            ],
            "failed after a fallback"
        );

        let w4 = World::default();
        *w4.recorder.start_error.borrow_mut() = Some("no mic".to_string());
        let (mut d4, _) = at(&w4, Phase::Ready);
        assert!(d4.record(&w4.ports()).is_err(), "refused");
        assert_eq!(
            log_lines(&w4),
            [
                r#"{"event":"start","started":null,"action":"record","wanted":"","opened":null,"outcome":"failed","first_error":"no mic","second_error":null,"mismatch":false,"split_ms":0}"#
            ],
            "failed"
        );
    }

    #[test]
    fn each_segment_is_logged_with_its_device_and_format() {
        let w = World::default();
        w.recorder
            .captures
            .borrow_mut()
            .push_back(Ok(Captured::new(vec![0.5, -0.75], 1, 16_000)));
        let _session = at(&w, Phase::Paused);
        assert_eq!(
            log_lines(&w).get(1).map(String::as_str),
            Some(
                r#"{"event":"segment","started":null,"device":"Fake Mic","channels":1,"sample_rate":16000,"samples":2,"peak":0.75,"cause":"stop","longest_silence_ms":0,"quietest_rms":0.0}"#
            ),
            "segment line"
        );

        let w2 = World::default();
        w2.recorder
            .captures
            .borrow_mut()
            .push_back(Ok(Captured::new(vec![0.0; 4], 2, 48_000)));
        let _session2 = at(&w2, Phase::Paused);
        assert_eq!(
            log_lines(&w2).get(1).map(String::as_str),
            Some(
                r#"{"event":"segment","started":null,"device":"Fake Mic","channels":2,"sample_rate":48000,"samples":4,"peak":0.0,"cause":"stop","longest_silence_ms":0,"quietest_rms":0.0}"#
            ),
            "silence"
        );
    }

    #[test]
    fn with_the_library_on_the_log_carries_the_entry_title() {
        let w = World::default();
        let p = w.library_ports();
        let mut d = idle(&w);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let _job = d.pause(&p).unwrap();
        d.resume(&p).unwrap();
        let lines = log_lines(&w);
        assert!(
            lines
                .first()
                .is_some_and(|l| l.contains(r#""started":null,"action":"record""#)),
            "the first record has no start yet: {lines:?}"
        );
        assert!(
            lines.get(1).is_some_and(
                |l| l.starts_with(r#"{"event":"segment","started":"2026-10-26 14:03:09","#)
            ),
            "the segment carries the title: {lines:?}"
        );
        assert!(
            lines
                .get(2)
                .is_some_and(|l| l.contains(r#""started":"2026-10-26 14:03:09","action":"resume""#)),
            "resume: {lines:?}"
        );
    }

    #[test]
    fn a_failed_stop_logs_no_segment() {
        let w = World::default();
        w.recorder
            .captures
            .borrow_mut()
            .push_back(Err("unplugged".to_string()));
        let (mut d, _) = at(&w, Phase::Recording);
        assert!(d.pause(&w.ports()).unwrap().is_none(), "lost");
        assert_eq!(
            log_lines(&w).len(),
            1,
            "only the start: {:?}",
            log_lines(&w)
        );
    }

    #[test]
    fn the_log_keeps_the_newest_two_hundred_lines() {
        let w = World::default();
        *w.recorder.start_error.borrow_mut() = Some("no mic".to_string());
        let (mut d, _) = at(&w, Phase::Ready);
        save_input(&w, "first");
        assert!(d.record(&w.ports()).is_err(), "refused");
        save_input(&w, "");
        for _ in 0..200 {
            assert!(d.record(&w.ports()).is_err(), "refused");
        }
        let lines = log_lines(&w);
        assert_eq!(lines.len(), 200, "bounded");
        assert!(
            lines.iter().all(|l| !l.contains(r#""wanted":"first""#)),
            "the oldest is gone"
        );
        assert!(
            w.files.read(MICROPHONE_LOG).unwrap().ends_with(b"}\n"),
            "ends with a newline"
        );
    }

    #[test]
    fn an_unreadable_or_damaged_log_is_started_afresh() {
        let w = World::default();
        w.files.write(MICROPHONE_LOG, &[0xff, b'\n']).unwrap();
        let _session = at(&w, Phase::Recording);
        let lines = log_lines_lossy(&w);
        assert_eq!(lines.len(), 2, "kept lossily: {lines:?}");
        assert_eq!(lines.first().map(String::as_str), Some("\u{fffd}"), "lossy");
    }

    fn log_lines_lossy(w: &World) -> Vec<String> {
        String::from_utf8_lossy(&w.files.read(MICROPHONE_LOG).unwrap())
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn a_log_that_cannot_be_written_or_read_never_stops_a_recording() {
        let w = World::default();
        let (mut d, _) = at(&w, Phase::Ready);
        w.files.fail_write.set(true);
        d.record(&w.ports()).unwrap();
        assert_eq!(snap(&d, &w).phase, Phase::Recording, "write failed");

        let w2 = World::default();
        let (mut d2, _) = at(&w2, Phase::Ready);
        w2.files.fail_read.set(true);
        d2.record(&w2.ports()).unwrap();
        assert_eq!(snap(&d2, &w2).phase, Phase::Recording, "read failed");
    }

    #[test]
    fn new_leaves_the_log_in_place() {
        let w = World::default();
        let (mut d, _) = at(&w, Phase::Finished);
        let before = log_lines(&w);
        assert_eq!(before.len(), 2, "a start and a segment");
        d.new_session(&w.ports()).unwrap();
        assert_eq!(log_lines(&w), before, "untouched");
    }

    const TIGHTBEAM_HEARD: &str = "Open TightBeam now.";

    const TIGHTBEAM_FIXED: &str = "Open tightbeam now.";

    fn learned_file(w: &World) -> Option<Vec<u8>> {
        w.files.files.borrow().get(LEARNED).cloned()
    }

    fn learning_log(w: &World) -> Vec<Value> {
        w.files
            .files
            .borrow()
            .get(LEARNING_LOG)
            .map(|b| {
                String::from_utf8(b.clone())
                    .unwrap()
                    .lines()
                    .map(|l| serde_json::from_str(l).unwrap())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn learned_terms_come_first_in_the_prompt_and_the_cleanup_glossary() {
        let w = World::default();
        w.files.write(LEARNED, b"tightbeam\n").unwrap();
        w.files.set_vocabulary(Some("Rust\nTightBeam\n"));
        let (_, job) = to_cleanup(&w, CLAWED);
        let calls = w.transcriber.calls.borrow().clone();
        let (_, prompt) = calls.first().unwrap();
        assert!(
            prompt
                .as_deref()
                .unwrap()
                .ends_with("Glossary: tightbeam, Rust."),
            "{prompt:?}"
        );
        let _outcome = w.run_with(&job, &w.library_cleaner_ports());
        let requests = w.cleaner.calls.borrow();
        let (_, request) = requests.first().unwrap();
        assert!(
            request.starts_with("Glossary:\ntightbeam\nRust\n\nTranscript:\n"),
            "{request:?}"
        );
    }

    #[test]
    fn a_recovered_session_prompts_with_learned_terms_first() {
        let w = World::default();
        w.files.write(LEARNED, b"tightbeam\n").unwrap();
        w.files.set_vocabulary(Some("Rust\n"));
        w.files.put_segment(0, encode_wav(&speech(16_000)));
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        let jobs = d.retry(&p).unwrap();
        let _: Snapshot = d.complete(w.run(jobs.first().unwrap()), &p);
        let calls = w.transcriber.calls.borrow();
        assert_eq!(
            calls.first().and_then(|(_, prompt)| prompt.clone()),
            Some(format!("{STYLE} Glossary: tightbeam, Rust.")),
            "prompt"
        );
    }

    #[test]
    fn vocabulary_first_preserves_order_with_ranked_splicing_and_cleanup() {
        let w = World::default();
        cleanup_on(&w);
        w.files.write(LEARNED, b"tightbeam\nonlylearned\n").unwrap();
        w.files
            .set_vocabulary(Some("FirstVocab\nSecondVocab\nTightBeam\n"));
        let p = w.library_cleaner_ports();
        let mut d = idle(&w).with_vocabulary_order(VocabularyOrder::VocabularyFirst, &p);
        d.set_ranked_terms(vec![
            ranked("AppFirst", Some("app first")),
            RankedTerm::UserVocabulary,
            ranked("secondvocab", Some("second vocab")),
            ranked("AppTail", None),
        ]);
        d.set_context(strings(&["Use StreamRecorder now"]));
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let segment = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(CLAWED.to_string()));
        let s = d.complete(w.run(&segment), &p);
        assert_eq!(s.phase, Phase::Transcribing, "waiting for cleanup");
        let calls = w.transcriber.calls.borrow().clone();
        let (_, prompt) = calls.first().unwrap();
        assert_eq!(
            prompt.as_deref(),
            Some(
                format!(
                    "{STYLE} Glossary: AppFirst, FirstVocab, SecondVocab, TightBeam, onlylearned, AppTail."
                )
                .as_str()
            ),
            "ranked Whisper prompt splices live VocabularyFirst glossary at marker and deduplicates first-wins"
        );
        let job = w.queue.jobs.borrow_mut().pop().unwrap();
        let _outcome = w.run_with(&job, &p);
        let requests = w.cleaner.calls.borrow();
        let (_, request) = requests.first().unwrap();
        assert_eq!(
            request,
            &format!(
                "Glossary:\nAppFirst (spoken: app first)\nFirstVocab\nSecondVocab\nTightBeam\nonlylearned\nAppTail\n\nTranscript:\n{CLAWED}"
            ),
            "ranked cleanup keeps exact spliced VocabularyFirst order, omits overridden spoken alias, and skips unranked context extraction"
        );
    }

    #[test]
    fn vocabulary_first_standalone_cleanup_truncates_to_200_ordered_user_terms_before_context() {
        let w = World::default();
        cleanup_on(&w);
        let mut vocab = String::new();
        for i in 1..=199 {
            writeln!(vocab, "vocab{i:03}").unwrap();
        }
        w.files.set_vocabulary(Some(&vocab));
        w.files
            .write(LEARNED, b"learnedKept\nlearnedDropped\n")
            .unwrap();
        let p = w.library_cleaner_ports();
        let mut d = idle(&w).with_vocabulary_order(VocabularyOrder::VocabularyFirst, &p);
        d.set_ranked_terms(vec![ranked("TemporaryOverride", None)]);
        d.clear_ranked_terms();
        d.set_context(strings(&["Check StreamRecorder"]));
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let segment = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(CLAWED.to_string()));
        let s = d.complete(w.run(&segment), &p);
        assert_eq!(s.phase, Phase::Transcribing, "waiting for cleanup");
        let job = w.queue.jobs.borrow_mut().pop().unwrap();
        let _outcome = w.run_with(&job, &p);
        let requests = w.cleaner.calls.borrow();
        let (_, request) = requests.first().unwrap();
        let glossary_block = request
            .strip_prefix("Glossary:\n")
            .unwrap()
            .split("\n\nTranscript:\n")
            .next()
            .unwrap();
        let lines: Vec<&str> = glossary_block.lines().collect();
        assert_eq!(
            lines.len(),
            201,
            "200 user + 1 context after clear_ranked_terms"
        );
        assert_eq!(lines[0], "vocab001", "first vocab term");
        assert_eq!(lines[198], "vocab199", "199th vocab term");
        assert_eq!(lines[199], "learnedKept", "200th user slot goes to learned");
        assert!(
            !lines.contains(&"learnedDropped"),
            "201st user term truncated"
        );
        assert_eq!(
            lines[200], "StreamRecorder",
            "standalone context term follows 200 user terms"
        );
    }

    #[test]
    fn a_recovered_session_with_vocabulary_first_rebuilds_prompt_for_retry() {
        let w = World::default();
        w.files.write(LEARNED, b"tightbeam\nonlylearned\n").unwrap();
        w.files.set_vocabulary(Some("Rust\nTightBeam\n"));
        // Idle recovery has no default glossary snapshot, so with_vocabulary_order does not read glossary files.
        let p = w.ports();
        let idle_session = Dictation::recover(&p);
        w.files.reads.borrow_mut().clear();
        let _idle_vocab_first =
            idle_session.with_vocabulary_order(VocabularyOrder::VocabularyFirst, &p);
        assert!(
            w.files.reads.borrow().is_empty(),
            "idle session without glossary snapshot skips rebuilding glossary: {:?}",
            w.files.reads.borrow()
        );

        // Recovered failed session rebuilds its default glossary snapshot on with_vocabulary_order.
        w.files.put_segment(0, encode_wav(&speech(16_000)));
        let mut d =
            Dictation::recover(&p).with_vocabulary_order(VocabularyOrder::VocabularyFirst, &p);
        let jobs = d.retry(&p).unwrap();
        let _: Snapshot = d.complete(w.run(jobs.first().unwrap()), &p);
        let calls = w.transcriber.calls.borrow();
        assert_eq!(
            calls.first().and_then(|(_, prompt)| prompt.clone()),
            Some(format!("{STYLE} Glossary: Rust, TightBeam, onlylearned.")),
            "recovered Retry prompt uses VocabularyFirst"
        );

        // Rebuilding a Ready session via with_vocabulary_order updates the default glossary snapshot.
        let w2 = World::default();
        w2.files.write(LEARNED, b"tightbeam\n").unwrap();
        w2.files.set_vocabulary(Some("Rust\nTightBeam\n"));
        let p2 = w2.ports();
        let mut ready = idle(&w2);
        ready.new_session(&p2).unwrap();
        let mut ready = ready.with_vocabulary_order(VocabularyOrder::VocabularyFirst, &p2);
        ready.record(&p2).unwrap();
        app_heard(&mut ready, &w2, &p2, "Hello.");
        assert_eq!(
            last_prompt(&w2),
            format!("{STYLE} Glossary: Rust, TightBeam."),
            "ready session uses rebuilt VocabularyFirst default glossary snapshot"
        );
    }

    #[test]
    fn learned_spellings_are_enforced_with_vocabulary_first() {
        let w = World::default();
        w.files.write(LEARNED, b"tightbeam\n").unwrap();
        w.files.set_vocabulary(Some("First\nTightBeam\n"));
        let p = w.ports();
        let mut d = idle(&w).with_vocabulary_order(VocabularyOrder::VocabularyFirst, &p);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok("open tight beam and TightBeam now".to_string()));
        let s = d.complete(w.run(&job), &p);
        assert_eq!(
            s.text, "open tightbeam and tightbeam now",
            "learned split and spelling enforced independently of VocabularyFirst merge precedence"
        );
        assert_eq!(
            *w.clipboard.writes.borrow(),
            ["open tightbeam and tightbeam now"],
            "clipboard gets enforced text"
        );
    }

    #[test]
    fn learned_spellings_are_enforced_in_the_finished_transcript() {
        let w = World::default();
        w.files.write(LEARNED, b"tightbeam\n").unwrap();
        let (_, s) = heard_with(&w, &w.ports(), TIGHTBEAM_HEARD);
        assert_eq!(s.text, TIGHTBEAM_FIXED, "snapshot");
        assert_eq!(*w.clipboard.writes.borrow(), [TIGHTBEAM_FIXED], "clipboard");
    }

    #[test]
    fn the_raw_transcript_keeps_what_whisper_heard() {
        let w = World::default();
        w.files.write(LEARNED, b"tightbeam\n").unwrap();
        let (_, s) = heard_with(&w, &w.library_ports(), TIGHTBEAM_HEARD);
        assert_eq!(s.text, TIGHTBEAM_FIXED, "snapshot");
        assert_eq!(
            entry_file(&w, "transcript.txt").as_deref(),
            Some(TIGHTBEAM_FIXED),
            "entry"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(TIGHTBEAM_HEARD),
            "as heard"
        );
    }

    #[test]
    fn learned_spellings_are_enforced_after_cleanup() {
        let w = World::default();
        w.files.write(LEARNED, b"tightbeam\n").unwrap();
        let (mut d, job) = to_cleanup(&w, "open TightBeam now");
        let s = cleaned(&w, &mut d, &job, Ok(TIGHTBEAM_HEARD));
        assert_eq!(s.text, TIGHTBEAM_FIXED, "snapshot");
        assert_eq!(*w.clipboard.writes.borrow(), [TIGHTBEAM_FIXED], "clipboard");
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some("open TightBeam now"),
            "as heard"
        );
    }

    #[test]
    fn vocabulary_terms_are_never_enforced() {
        let w = World::default();
        w.files.set_vocabulary(Some("TightBeam\n"));
        let (_, s) = heard_with(&w, &w.ports(), TIGHTBEAM_FIXED);
        assert_eq!(s.text, TIGHTBEAM_FIXED, "unchanged");
    }

    #[test]
    fn a_correction_copied_is_learned_once_and_logged() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        let s = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        assert_eq!(s.learned, strings(&["tightbeam"]), "learned");
        assert_eq!(s.notice.as_deref(), Some(COPIED), "notice");
        assert_eq!(learned_file(&w).unwrap(), b"tightbeam\n", "file");
        assert_eq!(
            learning_log(&w),
            [json!({
                "event": "learn",
                "started": null,
                "path": "learned.txt",
                "found": ["tightbeam"],
                "added": ["tightbeam"],
                "outcome": "saved",
                "error": null,
            })],
            "log"
        );
        let again = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        assert_eq!(again.learned, strings(&["tightbeam"]), "still shown");
        assert_eq!(learning_log(&w).len(), 1, "no new log line");
        let fresh = d.apply(Action::New, "", &p).unwrap();
        assert!(fresh.learned.is_empty(), "New forgets it");
        assert_eq!(learned_file(&w).unwrap(), b"tightbeam\n", "the file stays");
    }

    #[test]
    fn learning_reads_and_writes_the_configured_learned_path_and_logs_it() {
        let w = World::default();
        w.files
            .write(SETTINGS, br#"{"learned_vocabulary":"/x/learned.txt"}"#)
            .unwrap();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        let s = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        assert_eq!(s.learned, strings(&["tightbeam"]), "learned");
        assert_eq!(
            w.files.files.borrow().get("/x/learned.txt").cloned(),
            Some(b"tightbeam\n".to_vec()),
            "terms at the configured path"
        );
        assert!(learned_file(&w).is_none(), "no learned.txt at the default");
        let log = learning_log(&w);
        assert_eq!(log.len(), 1, "one learn line");
        assert_eq!(log[0]["path"], "/x/learned.txt", "the path is logged");
        assert_eq!(log[0]["outcome"], "saved", "outcome");
        let _: Snapshot = d.apply(Action::UndoLearn, "", &p).unwrap();
        let after = learning_log(&w);
        let undo = after.last().unwrap();
        assert_eq!(undo["event"], "undo", "the undo line");
        assert_eq!(undo["path"], "/x/learned.txt", "the same path");
        assert_eq!(undo["outcome"], "restored", "restored");
    }

    #[test]
    fn discard_forgets_what_was_learned() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        let _: Snapshot = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        let s = d.apply(Action::Discard, "", &p).unwrap();
        assert!(s.learned.is_empty(), "forgotten");
    }

    #[test]
    fn the_learning_log_names_the_session() {
        let w = World::default();
        let p = w.library_ports();
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(TIGHTBEAM_HEARD.to_string()));
        let mut d = idle(&w);
        let s = library_session(&w, &mut d, 1);
        assert_eq!(s.text, TIGHTBEAM_HEARD, "heard");
        let _: Snapshot = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        let log = learning_log(&w);
        assert_eq!(
            log.first().and_then(|l| l.get("started")),
            Some(&json!("2026-10-26 14:03:09")),
            "{log:?}"
        );
    }

    #[test]
    fn a_copy_the_clipboard_refuses_learns_nothing() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        w.clipboard.fail.set(true);
        assert!(
            matches!(
                d.apply(Action::Copy, TIGHTBEAM_FIXED, &p),
                Err(DictationError::Clipboard(_))
            ),
            "refused"
        );
        assert_eq!(learned_file(&w), None, "no file");
        assert!(learning_log(&w).is_empty(), "no log");
    }

    #[test]
    fn an_insertion_learns_nothing_and_logs_nothing() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        let s = d
            .apply(Action::Copy, "Open TightBeam right now.", &p)
            .unwrap();
        assert!(s.learned.is_empty(), "nothing learned");
        assert_eq!(learned_file(&w), None, "no file");
        assert!(learning_log(&w).is_empty(), "no log");
    }

    #[test]
    fn a_damaged_learned_list_is_left_alone() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        w.files.write(LEARNED, &[0xff]).unwrap();
        let s = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        assert!(s.learned.is_empty(), "nothing learned");
        assert_eq!(learned_file(&w).unwrap(), [0xff], "untouched");
        assert_eq!(
            w.clipboard.writes.borrow().last().map(String::as_str),
            Some(TIGHTBEAM_FIXED),
            "copied"
        );
        let log = learning_log(&w);
        assert_eq!(
            log.first().and_then(|l| l.get("outcome")),
            Some(&json!("unreadable")),
            "{log:?}"
        );
    }

    #[test]
    fn a_learned_list_that_cannot_be_written_is_logged() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        *w.files.fail_write_suffix.borrow_mut() = Some("learned.txt.partial".to_string());
        let s = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        assert!(s.learned.is_empty(), "nothing learned");
        assert_eq!(learned_file(&w), None, "no file");
        assert_eq!(
            w.clipboard.writes.borrow().last().map(String::as_str),
            Some(TIGHTBEAM_FIXED),
            "copied"
        );
        let log = learning_log(&w);
        let line = log.first().unwrap();
        assert_eq!(line.get("outcome"), Some(&json!("write_failed")), "{log:?}");
        assert_eq!(line.get("error"), Some(&json!("disk full")), "{log:?}");
        assert_eq!(line.get("added"), Some(&json!([])), "{log:?}");
    }

    #[test]
    fn a_rewrite_is_capped_and_logged() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(
            &w,
            &p,
            "Use TightBeam and Scribe and Github and Svelt and Ollama and Cargo now.",
        );
        let s = d
            .apply(
                Action::Copy,
                "Use tightbeam and Scriber and GitHub and Svelte and ollama and cargo now.",
                &p,
            )
            .unwrap();
        assert!(s.learned.is_empty(), "nothing learned");
        assert_eq!(learned_file(&w), None, "no file");
        let log = learning_log(&w);
        let line = log.first().unwrap();
        assert_eq!(line.get("outcome"), Some(&json!("capped")), "{log:?}");
        assert_eq!(
            line.get("found").and_then(Value::as_array).map(Vec::len),
            Some(6),
            "{log:?}"
        );
    }

    #[test]
    fn five_fixes_are_not_a_rewrite() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(
            &w,
            &p,
            "Use TightBeam and Scribe and Github and Svelt and Ollama now.",
        );
        let s = d
            .apply(
                Action::Copy,
                "Use tightbeam and Scriber and GitHub and Svelte and ollama now.",
                &p,
            )
            .unwrap();
        assert_eq!(
            s.learned,
            ["tightbeam", "Scriber", "GitHub", "Svelte", "ollama"],
            "all five learned"
        );
    }

    #[test]
    fn a_term_already_in_the_vocabulary_is_not_added() {
        let w = World::default();
        w.files.set_vocabulary(Some("tightbeam\n"));
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        let s = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        assert!(s.learned.is_empty(), "nothing learned");
        assert_eq!(learned_file(&w), None, "no file");
        let log = learning_log(&w);
        assert_eq!(
            log.first().and_then(|l| l.get("outcome")),
            Some(&json!("nothing_added")),
            "{log:?}"
        );
    }

    #[test]
    fn what_was_learned_is_forgotten_at_relaunch_but_kept_on_disk() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        let _: Snapshot = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        assert!(
            Dictation::recover(&p).snapshot(&p).learned.is_empty(),
            "a relaunch shows nothing learned"
        );
        assert_eq!(learned_file(&w).unwrap(), b"tightbeam\n", "kept");
    }

    #[test]
    fn undo_restores_the_learned_list() {
        let w = World::default();
        w.files.write(LEARNED, b"Scriber\nTightBeam\n").unwrap();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        // TightBeam is already learned, so the transcript shows it as is.
        let _: Snapshot = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        assert_eq!(
            learned_file(&w).unwrap(),
            b"tightbeam\nScriber\n",
            "learned"
        );
        let s = d.apply(Action::UndoLearn, "", &p).unwrap();
        assert_eq!(
            learned_file(&w).unwrap(),
            b"Scriber\nTightBeam\n",
            "restored"
        );
        assert!(s.learned.is_empty(), "forgotten");
        assert_eq!(s.notice.as_deref(), Some(COPIED), "notice unchanged");
        assert_eq!(
            learning_log(&w).last(),
            Some(&json!({
                "event": "undo",
                "started": null,
                "path": "learned.txt",
                "removed": ["tightbeam"],
                "outcome": "restored",
                "error": null,
            })),
            "log"
        );
    }

    #[test]
    fn undo_of_the_first_term_leaves_an_empty_list() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        let _: Snapshot = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        let _: Snapshot = d.apply(Action::UndoLearn, "", &p).unwrap();
        assert_eq!(learned_file(&w).unwrap(), b"", "0 bytes");
    }

    #[test]
    fn an_undo_that_cannot_be_written_changes_nothing_and_can_be_tried_again() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        let _: Snapshot = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        let before = snap(&d, &w);
        *w.files.fail_write_suffix.borrow_mut() = Some("learned.txt.partial".to_string());
        let refused = d.apply(Action::UndoLearn, "", &p).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "Could not undo learning: disk full",
            "error"
        );
        assert_eq!(snap(&d, &w), before, "unchanged");
        assert_eq!(learned_file(&w).unwrap(), b"tightbeam\n", "file unchanged");
        assert_eq!(
            learning_log(&w)
                .last()
                .and_then(|l| l.get("outcome"))
                .cloned(),
            Some(json!("write_failed")),
            "logged"
        );
        *w.files.fail_write_suffix.borrow_mut() = None;
        let undone = d.apply(Action::UndoLearn, "", &p).unwrap();
        assert!(undone.learned.is_empty(), "undone");
        assert_eq!(learned_file(&w).unwrap(), b"", "restored");
    }

    #[test]
    fn undo_with_nothing_learned_only_bumps_the_revision() {
        let w = World::default();
        w.files.write(LEARNED, b"tightbeam\n").unwrap();
        let p = w.ports();
        let (mut d, before) = heard_with(&w, &p, "Hello.");
        let s = d.apply(Action::UndoLearn, "", &p).unwrap();
        assert_eq!(s.revision, before.revision.wrapping_add(1), "revision");
        assert_eq!(
            Snapshot {
                revision: before.revision,
                ..s
            },
            before,
            "nothing else"
        );
        assert_eq!(learned_file(&w).unwrap(), b"tightbeam\n", "file unchanged");
        assert!(learning_log(&w).is_empty(), "no log");
    }

    /// A recording of two segments: job 0 and job 1, both pending, session paused.
    fn two_parts(w: &World) -> (Dictation, Job, Job) {
        let p = w.ports();
        let mut d = idle(w);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let first = d.pause(&p).unwrap().unwrap();
        d.resume(&p).unwrap();
        let second = d.pause(&p).unwrap().unwrap();
        (d, first, second)
    }

    fn answer(w: &World, d: &mut Dictation, job: &Job, reply: Result<&str, &str>) -> Snapshot {
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(reply.map(str::to_string).map_err(str::to_string));
        d.complete(w.run(job), &w.ports())
    }

    /// The fields the transcript-so-far feature publishes.
    fn views(snapshot: &Snapshot) -> (&str, &str, Option<&str>) {
        (
            snapshot.partial.as_str(),
            snapshot.text.as_str(),
            snapshot.raw_text.as_deref(),
        )
    }

    #[test]
    fn partial_grows_as_segments_land() {
        let w = World::default();
        let p = w.ports();
        let mut d = idle(&w);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let first = d.pause(&p).unwrap().unwrap();
        assert_eq!(snap(&d, &w).partial, "", "before the outcome");
        d.resume(&p).unwrap();
        let one = answer(&w, &mut d, &first, Ok("One."));
        assert_eq!(one.phase, Phase::Recording, "phase");
        assert_eq!(views(&one), ("One.", "", None), "first");
        let second = d.pause(&p).unwrap().unwrap();
        let two = answer(&w, &mut d, &second, Ok("Two."));
        assert_eq!(two.phase, Phase::Paused, "phase");
        assert_eq!(views(&two), ("One.\n\nTwo.", "", None), "second");
    }

    #[test]
    fn partial_is_in_recording_order_not_arrival_order() {
        let w = World::default();
        let (mut d, first, second) = two_parts(&w);
        let late = answer(&w, &mut d, &second, Ok("Two."));
        assert_eq!(late.partial, "Two.", "second alone");
        let both = answer(&w, &mut d, &first, Ok("One."));
        assert_eq!(both.partial, "One.\n\nTwo.", "ordered");
    }

    #[test]
    fn partial_skips_failed_segments() {
        let w = World::default();
        let (mut d, first, second) = two_parts(&w);
        let _: Snapshot = answer(&w, &mut d, &first, Ok("One."));
        let failed = answer(&w, &mut d, &second, Err("boom"));
        assert_eq!(
            (failed.phase, failed.partial.as_str()),
            (Phase::Paused, "One.")
        );
        assert!(d.done(&w.ports()).unwrap().is_none(), "paused");
        let after = snap(&d, &w);
        assert_eq!(
            (after.phase, after.partial.as_str(), after.raw_text),
            (Phase::Failed, "One.", None),
            "failed"
        );
    }

    #[test]
    fn partial_is_published_while_transcribing() {
        let w = World::default();
        let (mut d, first, _second) = two_parts(&w);
        assert!(d.done(&w.ports()).unwrap().is_none(), "paused");
        let got = answer(&w, &mut d, &first, Ok("One."));
        assert_eq!(
            (got.phase, got.partial.as_str()),
            (Phase::Transcribing, "One.")
        );
    }

    #[test]
    fn raw_text_is_whispers_text_without_the_library() {
        let w = World::default();
        assert!(w.ports().library.is_none(), "library off");
        let (_, got) = heard_with(&w, &w.ports(), SHORTCUT);
        assert_eq!(got.text, SHORTCUT_GLYPHS, "text");
        assert_eq!(got.raw_text.as_deref(), Some(SHORTCUT), "raw");
        assert_eq!(got.partial, SHORTCUT, "partial");
    }

    #[test]
    fn raw_text_is_what_the_library_archives() {
        let w = World::default();
        let (_, got) = heard_with(&w, &w.library_ports(), SHORTCUT);
        assert_eq!(got.raw_text.as_deref(), Some(SHORTCUT), "raw");
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(SHORTCUT),
            "archive"
        );
    }

    #[test]
    fn raw_text_is_published_even_when_equal_to_text() {
        let w = World::default();
        let (_, got) = heard_with(&w, &w.ports(), "Hello.");
        assert_eq!(got.text, "Hello.", "text");
        assert_eq!(got.raw_text.as_deref(), Some("Hello."), "raw");
    }

    #[test]
    fn raw_text_is_whispers_text_before_cleanup() {
        let w = World::default();
        let (mut d, job) = to_cleanup(&w, CLAWED);
        let got = cleaned(&w, &mut d, &job, Ok(CLAUDE));
        assert_eq!(got.text, CLAUDE, "text");
        assert_eq!(got.raw_text.as_deref(), Some(CLAWED), "raw");
    }

    #[test]
    fn raw_text_is_whispers_text_when_cleanup_fails() {
        let w = World::default();
        let (mut d, job) = to_cleanup(&w, "Hello.");
        let got = cleaned(&w, &mut d, &job, Err("down"));
        assert_eq!(got.raw_text.as_deref(), Some("Hello."), "cleanup failed");
    }

    #[test]
    fn raw_text_is_before_learned_spellings() {
        let w = World::default();
        w.files.write(LEARNED, b"tightbeam\n").unwrap();
        let (_, got) = heard_with(&w, &w.ports(), TIGHTBEAM_HEARD);
        assert_eq!(got.text, TIGHTBEAM_FIXED, "text");
        assert_eq!(got.raw_text.as_deref(), Some(TIGHTBEAM_HEARD), "raw");
    }

    #[test]
    fn raw_text_survives_copy() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, SHORTCUT);
        let edited = d.apply(Action::Copy, "Edited.", &p).unwrap();
        assert_eq!(edited.raw_text.as_deref(), Some(SHORTCUT), "edited");
        let same = d.apply(Action::Copy, SHORTCUT, &p).unwrap();
        assert_eq!(same.raw_text.as_deref(), Some(SHORTCUT), "same");
    }

    #[test]
    fn new_and_discard_clear_partial_and_raw_text() {
        for action in [Action::New, Action::Discard] {
            let w = World::default();
            let p = w.ports();
            let (mut d, before) = heard_with(&w, &p, SHORTCUT);
            assert!(before.raw_text.is_some(), "finished");
            let after = d.apply(action, "", &p).unwrap();
            assert_eq!(
                (after.partial.as_str(), after.raw_text),
                ("", None),
                "{action:?}"
            );
        }
    }

    #[test]
    fn a_recovered_session_with_segments_has_no_partial_or_raw_text() {
        let w = World::default();
        w.files.put_segment(0, encode_wav(&speech(16_000)));
        let got = snap(&Dictation::recover(&w.ports()), &w);
        assert_eq!(
            (got.phase, got.partial.as_str(), got.raw_text),
            (Phase::Failed, "", None)
        );
    }

    #[test]
    fn a_recovered_kept_transcript_has_no_partial_or_raw_text() {
        let w = World::default();
        let _: (Dictation, Snapshot) = heard_with(&w, &w.ports(), "Kept.");
        let got = snap(&Dictation::recover(&w.ports()), &w);
        assert_eq!(
            (got.phase, got.partial.as_str(), got.raw_text),
            (Phase::Finished, "", None)
        );
    }

    #[test]
    fn the_last_partial_is_the_raw_text() {
        let w = World::default();
        let (mut d, first, second) = two_parts(&w);
        let _: Snapshot = answer(&w, &mut d, &first, Ok("One."));
        let last = answer(&w, &mut d, &second, Ok("Two."));
        assert!(d.done(&w.ports()).unwrap().is_none(), "paused");
        let done = snap(&d, &w);
        assert_eq!(done.phase, Phase::Finished, "settled");
        assert_eq!(done.raw_text.as_deref(), Some(last.partial.as_str()));
    }

    #[test]
    fn accept_learns_from_a_correction_without_touching_the_clipboard() {
        let w = World::default();
        let p = w.ports();
        let (mut d, before) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        let writes = w.clipboard.writes.borrow().len();
        let got = d.apply(Action::Accept, TIGHTBEAM_FIXED, &p).unwrap();
        assert_eq!(got.learned, ["tightbeam"], "learned");
        assert_eq!(learned_file(&w).unwrap(), b"tightbeam\n", "file");
        assert_eq!(got.text, TIGHTBEAM_FIXED, "text");
        assert_eq!(w.clipboard.writes.borrow().len(), writes, "no write");
        assert_eq!(got.notice, before.notice, "no notice change");
        let line = learning_log(&w).pop().unwrap();
        assert_eq!(line["event"], "learn");
        assert_eq!(line["outcome"], "saved");
        assert_eq!(line["added"], json!(["tightbeam"]));
    }

    #[test]
    fn accept_logs_what_copy_logs() {
        let by_accept = World::default();
        let (mut d, _) = heard_with(&by_accept, &by_accept.ports(), TIGHTBEAM_HEARD);
        let _: Snapshot = d
            .apply(Action::Accept, TIGHTBEAM_FIXED, &by_accept.ports())
            .unwrap();
        let by_copy = World::default();
        let (mut c, _) = heard_with(&by_copy, &by_copy.ports(), TIGHTBEAM_HEARD);
        let _: Snapshot = c
            .apply(Action::Copy, TIGHTBEAM_FIXED, &by_copy.ports())
            .unwrap();
        assert_eq!(learning_log(&by_accept), learning_log(&by_copy));
    }

    #[test]
    fn accept_with_no_correction_learns_nothing() {
        let w = World::default();
        let p = w.ports();
        let (mut d, before) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        let writes = w.clipboard.writes.borrow().len();
        let file = learned_file(&w);
        let got = d.apply(Action::Accept, TIGHTBEAM_HEARD, &p).unwrap();
        assert!(got.learned.is_empty(), "learned");
        assert_eq!(learned_file(&w), file, "file");
        assert_eq!(w.clipboard.writes.borrow().len(), writes, "clipboard");
        assert_eq!(got.notice, before.notice, "notice");
    }

    #[test]
    fn accept_is_refused_outside_finished() {
        for phase in PHASES {
            if phase == Phase::Finished {
                continue;
            }
            let w = World::default();
            let (mut d, _jobs) = at(&w, phase);
            let refused = d.apply(Action::Accept, "x", &w.ports()).unwrap_err();
            assert_eq!(refused.to_string(), format!("Cannot accept while {phase}."));
            assert!(w.clipboard.writes.borrow().is_empty(), "{phase}");
        }
    }

    #[test]
    fn undo_after_accept_restores_the_learned_list() {
        let w = World::default();
        let p = w.ports();
        w.files.write(LEARNED, b"Scriber\nTightBeam\n").unwrap();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        let _: Snapshot = d.apply(Action::Accept, TIGHTBEAM_FIXED, &p).unwrap();
        assert_eq!(learned_file(&w).unwrap(), b"tightbeam\nScriber\n");
        let undone = d.apply(Action::UndoLearn, "", &p).unwrap();
        assert_eq!(learned_file(&w).unwrap(), b"Scriber\nTightBeam\n");
        assert!(undone.learned.is_empty(), "learned");
    }

    #[test]
    fn undo_after_accept_can_empty_the_learned_list() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        let _: Snapshot = d.apply(Action::Accept, TIGHTBEAM_FIXED, &p).unwrap();
        let _: Snapshot = d.apply(Action::UndoLearn, "", &p).unwrap();
        assert_eq!(learned_file(&w).unwrap(), b"", "emptied");
    }

    #[test]
    fn copy_still_writes_the_clipboard_then_learns() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        w.clipboard.fail.set(true);
        let refused = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap_err();
        assert!(
            matches!(refused, DictationError::Clipboard(_)),
            "{refused:?}"
        );
        assert!(learned_file(&w).is_none(), "nothing learned");
        w.clipboard.fail.set(false);
        let copied = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        assert_eq!(copied.learned, ["tightbeam"], "learned");
        assert_eq!(copied.notice.as_deref(), Some(COPIED), "notice");
        assert_eq!(
            w.clipboard.writes.borrow().last().map(String::as_str),
            Some(TIGHTBEAM_FIXED),
            "clipboard"
        );
    }

    #[test]
    fn accept_then_copy_of_the_same_text_learns_nothing_new() {
        let w = World::default();
        let p = w.ports();
        let (mut d, _) = heard_with(&w, &p, TIGHTBEAM_HEARD);
        let _: Snapshot = d.apply(Action::Accept, TIGHTBEAM_FIXED, &p).unwrap();
        let copied = d.apply(Action::Copy, TIGHTBEAM_FIXED, &p).unwrap();
        assert_eq!(copied.learned, ["tightbeam"], "kept");
        assert_eq!(learned_file(&w).unwrap(), b"tightbeam\n", "file");
    }

    #[test]
    fn lexicon_vetoes_dictionary_only_edits_through_copy_and_accept() {
        for action in [Action::Copy, Action::Accept] {
            let w = World::default();
            w.lexicon.set(&["lead", "leads"]);
            w.files.write(LEARNED, b"TightBeam\n").unwrap();
            let p = w.ports().with_lexicon(&w.lexicon);
            let (mut d, before) = heard_with(&w, &p, "Check leads now.");
            let writes_before = w.clipboard.writes.borrow().len();

            let edited = "Check lead's now.";
            let got = d.apply(action, edited, &p).unwrap();
            assert_eq!(got.text, edited, "{action:?}: edited text kept");
            assert!(got.learned.is_empty(), "{action:?}: ordinary edit vetoed");
            assert_eq!(
                learned_file(&w),
                Some(b"TightBeam\n".to_vec()),
                "{action:?}: prior learned bytes unchanged"
            );
            assert!(
                learning_log(&w).is_empty(),
                "{action:?}: nothing logged on all-filtered edit"
            );
            if action == Action::Copy {
                assert_eq!(
                    w.clipboard.writes.borrow().len(),
                    writes_before + 1,
                    "Copy still writes clipboard"
                );
                assert_eq!(
                    w.clipboard.writes.borrow().last().map(String::as_str),
                    Some(edited),
                    "Copy wrote edited text"
                );
                assert_eq!(got.notice.as_deref(), Some(COPIED), "Copy notice");
            } else {
                assert_eq!(
                    w.clipboard.writes.borrow().len(),
                    writes_before,
                    "Accept does not touch clipboard"
                );
                assert_eq!(got.notice, before.notice, "Accept keeps notice");
            }

            // No undo state was created, so UndoLearn leaves prior learned.txt untouched.
            let undone = d.apply(Action::UndoLearn, "", &p).unwrap();
            assert!(undone.learned.is_empty(), "{action:?}: still empty");
            assert_eq!(
                learned_file(&w),
                Some(b"TightBeam\n".to_vec()),
                "{action:?}: UndoLearn did not disturb prior learned.txt"
            );
            assert!(
                learning_log(&w).is_empty(),
                "{action:?}: UndoLearn wrote no log"
            );
        }

        // Legacy learned.txt entries (even ordinary words) are still loaded and enforced.
        let w = World::default();
        w.lexicon.set(&["lead"]);
        w.files.write(LEARNED, b"Lead\n").unwrap();
        let p = w.ports().with_lexicon(&w.lexicon);
        let (_, s) = heard_with(&w, &p, "check lead now.");
        assert_eq!(s.text, "check Lead now.", "legacy enforcement preserved");
    }

    // The silence split: segments the recorder closed at a silence.

    fn save_settings(w: &World, settings: &Value) {
        w.files
            .write(SETTINGS, &serde_json::to_vec(settings).unwrap())
            .unwrap();
    }

    fn splits(w: &World) -> Vec<u64> {
        w.recorder.splits.borrow().clone()
    }

    /// Whether `job` is the segment at `index`.
    fn is_index(job: &Job, index: u32) -> bool {
        format!("{job:?}").contains(&format!("index: {index},"))
    }

    /// A recording session with the split at 1.5 s.
    fn splitting(w: &World) -> Dictation {
        save_settings(w, &json!({ "silence_split_ms": 1_500 }));
        let (d, _) = at(w, Phase::Recording);
        d
    }

    #[test]
    fn record_and_resume_pass_the_saved_split() {
        let w = World::default();
        let (mut d, _) = at(&w, Phase::Paused);
        d.resume(&w.ports()).unwrap();
        assert_eq!(splits(&w), [0, 0], "no settings");
        assert!(
            log_lines(&w)[0].ends_with(r#","mismatch":false,"split_ms":0}"#),
            "logged off"
        );

        let w2 = World::default();
        save_settings(&w2, &json!({ "silence_split_ms": 2_500 }));
        let (mut d2, _) = at(&w2, Phase::Paused);
        d2.resume(&w2.ports()).unwrap();
        assert_eq!(splits(&w2), [2_500, 2_500], "saved");
        let lines = log_lines(&w2);
        assert!(
            lines[0].ends_with(r#","split_ms":2500}"#)
                && lines[2].ends_with(r#","split_ms":2500}"#),
            "logged: {lines:?}"
        );

        let w3 = World::default();
        save_settings(
            &w3,
            &json!({ "input_device": "USB Mic", "silence_split_ms": 2_500 }),
        );
        w3.recorder
            .unavailable
            .borrow_mut()
            .push("USB Mic".to_string());
        let _session = at(&w3, Phase::Recording);
        assert_eq!(opened(&w3), ["USB Mic", ""], "fell back");
        assert_eq!(splits(&w3), [2_500, 2_500], "both attempts");
        assert!(
            log_lines(&w3)[0].ends_with(r#","split_ms":2500}"#),
            "fallback logged"
        );

        let w4 = World::default();
        let (mut d4, _) = at(&w4, Phase::Paused);
        save_settings(&w4, &json!({ "silence_split_ms": 2_500 }));
        d4.resume(&w4.ports()).unwrap();
        assert_eq!(splits(&w4), [0, 2_500], "read at each start");
    }

    #[test]
    fn a_split_closes_a_segment_while_recording_goes_on() {
        let w = World::default();
        let p = w.ports();
        let mut d = splitting(&w);
        let before = snap(&d, &w).revision;
        w.recorder.closed.borrow_mut().push_back(captured_speech(1));
        let s = d.split(&p).unwrap();
        assert_eq!(s, snap(&d, &w), "answers with the snapshot");
        assert_eq!(
            (s.phase, s.segments, s.pending, s.recorded_ms, s.revision),
            (Phase::Recording, 1, 1, 1_000, before + 1),
            "recording goes on"
        );
        assert_eq!(w.queue.jobs.borrow().len(), 1, "one job");
        let first = w.queue.jobs.borrow()[0].clone();
        assert!(is_index(&first, 0), "segment 0");
        let _outcome = w.run(&first);
        assert_eq!(
            w.transcriber.calls.borrow()[0].0,
            16_000,
            "the whole second"
        );
        assert_eq!(
            decode_wav(&w.files.segment(0).unwrap()).unwrap().len(),
            16_000,
            "kept for Retry"
        );
        assert_eq!(
            *w.recorder.calls.borrow(),
            ["start", "take_closed"],
            "no stop, no second start"
        );
        let lines = log_lines(&w);
        let last = lines.last().unwrap();
        assert!(
            last.starts_with(r#"{"event":"segment""#) && last.contains(r#""cause":"silence""#),
            "{last}"
        );

        let second = d.pause(&p).unwrap().unwrap();
        let _second_outcome = w.run(&second);
        let calls = w.transcriber.calls.borrow().clone();
        assert_eq!(calls[1].1, calls[0].1, "the same prompt");
        assert!(calls[0].1.is_some(), "a prompt");
        assert!(
            log_lines(&w).last().unwrap().contains(r#""cause":"stop""#),
            "pause"
        );
    }

    #[test]
    fn several_closed_segments_close_in_order_with_one_revision() {
        let w = World::default();
        let p = w.ports();
        let mut d = splitting(&w);
        let before = snap(&d, &w).revision;
        w.recorder
            .closed
            .borrow_mut()
            .extend([captured_speech(1), captured_speech(1)]);
        let s = d.split(&p).unwrap();
        assert_eq!(
            (s.segments, s.pending, s.recorded_ms, s.revision),
            (2, 2, 2_000, before + 1),
            "two closed"
        );
        let jobs = w.queue.jobs.borrow().clone();
        assert!(
            is_index(&jobs[0], 0) && is_index(&jobs[1], 1),
            "in order: {jobs:?}"
        );
    }

    #[test]
    fn nothing_closed_means_no_split() {
        let w = World::default();
        let mut d = splitting(&w);
        let before = snap(&d, &w);
        assert_eq!(d.split(&w.ports()), None, "nothing");
        assert_eq!(snap(&d, &w), before, "unchanged");
    }

    #[test]
    fn no_split_unless_recording() {
        for phase in [
            Phase::Ready,
            Phase::Paused,
            Phase::Transcribing,
            Phase::Finished,
        ] {
            let w = World::default();
            let (mut d, _) = at(&w, phase);
            w.recorder.closed.borrow_mut().push_back(captured_speech(1));
            assert_eq!(d.split(&w.ports()), None, "{phase:?}");
            assert!(
                !w.recorder.calls.borrow().contains(&"take_closed"),
                "{phase:?}"
            );
        }
    }

    #[test]
    fn a_split_then_pause_then_done_joins_both_parts() {
        let w = World::default();
        let p = w.ports();
        let mut d = splitting(&w);
        w.recorder.closed.borrow_mut().push_back(captured_speech(1));
        let _split = d.split(&p).unwrap();
        let second = d.pause(&p).unwrap().unwrap();
        assert!(is_index(&second, 1), "the next index");
        assert!(d.done(&p).unwrap().is_none(), "nothing was recording");
        let first = w.queue.jobs.borrow()[0].clone();
        let _two = answer(&w, &mut d, &second, Ok("Two."));
        let done = answer(&w, &mut d, &first, Ok("One."));
        assert_eq!(done.phase, Phase::Finished, "finished");
        assert_eq!(
            done.text,
            format!("One.{}Two.", scriber_core::transcript::SEGMENT_SEPARATOR),
            "joined in recording order"
        );
    }

    #[test]
    fn a_split_the_queue_refuses_fails_at_once() {
        let w = World::default();
        let mut d = splitting(&w);
        w.queue.fail.set(true);
        w.recorder.closed.borrow_mut().push_back(captured_speech(1));
        let s = d.split(&w.ports()).unwrap();
        assert_eq!(
            (s.phase, s.segments, s.pending),
            (Phase::Recording, 1, 0),
            "failed, not pending"
        );
        w.queue.fail.set(false);
        let done = d.apply(Action::Done, "", &w.ports()).unwrap();
        assert_eq!(
            (done.segments, done.pending),
            (2, 1),
            "the paused part queued"
        );
        let pause = w.queue.jobs.borrow()[0].clone();
        let failed = answer(&w, &mut d, &pause, Ok("Two."));
        assert_eq!(failed.phase, Phase::Failed, "the split part failed");
        assert!(
            failed
                .error
                .unwrap()
                .starts_with("Part 1 of 2 could not be"),
            "which"
        );
    }

    #[test]
    fn a_split_whose_audio_cannot_be_kept_still_transcribes() {
        let w = World::default();
        let mut d = splitting(&w);
        *w.files.fail_write_suffix.borrow_mut() = Some(".wav".to_string());
        w.recorder.closed.borrow_mut().push_back(captured_speech(1));
        let s = d.split(&w.ports()).unwrap();
        assert_eq!(
            s.notice.as_deref(),
            Some("Could not keep this part's audio for Retry: disk full."),
            "notice"
        );
        assert_eq!(w.queue.jobs.borrow().len(), 1, "still queued");
    }

    #[test]
    fn a_split_keeps_the_fallback_notice() {
        let w = World::default();
        save_settings(
            &w,
            &json!({ "input_device": "Jabra", "silence_split_ms": 1_500 }),
        );
        w.recorder
            .unavailable
            .borrow_mut()
            .push("Jabra".to_string());
        let (mut d, _) = at(&w, Phase::Recording);
        w.recorder.closed.borrow_mut().push_back(captured_speech(1));
        let s = d.split(&w.ports()).unwrap();
        assert_eq!(s.notice, Some(input_fallback("Jabra", "Fake Mic")), "kept");
    }

    #[test]
    fn a_split_part_fills_in_the_partial_while_recording() {
        let w = World::default();
        let p = w.ports();
        let mut d = splitting(&w);
        w.recorder.closed.borrow_mut().push_back(captured_speech(1));
        let _split = d.split(&p).unwrap();
        let first = w.queue.jobs.borrow()[0].clone();
        let s = answer(&w, &mut d, &first, Ok("One."));
        assert_eq!(
            (s.phase, s.partial.as_str()),
            (Phase::Recording, "One."),
            "partial"
        );
    }

    #[test]
    fn segment_lines_carry_the_silence_profile() {
        let w = World::default();
        let mut speech_then_silence = captured_speech(1);
        speech_then_silence.samples.extend(vec![0.0; 24_000]);
        w.recorder
            .captures
            .borrow_mut()
            .push_back(Ok(speech_then_silence));
        let _session = at(&w, Phase::Paused);
        assert!(
            log_lines(&w)[1]
                .ends_with(r#","cause":"stop","longest_silence_ms":1500,"quietest_rms":0.0}"#),
            "{:?}",
            log_lines(&w)
        );

        let w2 = World::default();
        w2.recorder
            .captures
            .borrow_mut()
            .push_back(Ok(Captured::new(vec![0.5; 16_000], 1, 16_000)));
        let _session2 = at(&w2, Phase::Paused);
        assert!(
            log_lines(&w2)[1]
                .ends_with(r#","cause":"stop","longest_silence_ms":0,"quietest_rms":0.5}"#),
            "{:?}",
            log_lines(&w2)
        );
    }

    #[test]
    fn the_segment_profile_skips_the_device_startup() {
        let w = World::default();
        w.recorder.captures.borrow_mut().push_back(Ok(Captured::new(
            [vec![0.0; 3_200], vec![0.015; 16_000]].concat(),
            1,
            16_000,
        )));
        let _session = at(&w, Phase::Paused);
        assert!(
            log_lines(&w)[1]
                .ends_with(r#","cause":"stop","longest_silence_ms":0,"quietest_rms":0.015}"#),
            "{:?}",
            log_lines(&w)
        );
    }

    #[test]
    fn the_recorder_takes_a_split_notifier() {
        use scriber_core::ports::Recorder as _;
        let w = World::default();
        w.recorder.on_split(std::sync::Arc::new(|| {}));
        assert_eq!(*w.recorder.calls.borrow(), ["on_split"], "kept");
    }
    #[test]
    fn library_off_keeps_only_completed_audio_when_requested() {
        for heard in ["A useful sentence.", ""] {
            let w = World::default();
            w.files
                .write(SETTINGS, br#"{"keep_segments":true}"#)
                .unwrap();
            let (mut d, got) = heard_with(&w, &w.ports(), heard);
            assert_eq!(got.phase, Phase::Finished, "completed even when empty");
            let original = w.files.segment(0).unwrap();
            assert_eq!(
                w.files.read("kept-segments/1/segment-0000.wav").unwrap(),
                original,
                "original WAV copied"
            );
            d.new_session(&w.ports()).unwrap();
            assert!(w.files.segment(0).is_none(), "normal recovery clearing");
            assert_eq!(
                w.files.read("kept-segments/1/segment-0000.wav").unwrap(),
                original,
                "diagnostic copy survives"
            );
            assert!(list(&w.files).is_empty(), "no library entry");
        }
        let w = World::default();
        w.files
            .write(SETTINGS, br#"{"keep_segments":true}"#)
            .unwrap();
        let (mut d, _) = at(&w, Phase::Paused);
        d.discard(&w.ports()).unwrap();
        assert!(
            w.files.list("kept-segments").unwrap().is_empty(),
            "canceled partial excluded"
        );
        let disabled = World::default();
        let _completed = heard_with(&disabled, &disabled.ports(), "Hello.");
        assert!(
            disabled.files.list("kept-segments").unwrap().is_empty(),
            "default off"
        );
    }

    #[test]
    fn troubleshooting_failure_keeps_the_transcript_and_reports_the_error() {
        let w = World::default();
        w.files
            .write(SETTINGS, br#"{"keep_segments":true}"#)
            .unwrap();
        let (mut d, jobs) = at(&w, Phase::Transcribing);
        w.files.fail_list.set(true);
        finish(&mut d, &w, &jobs[0]);
        let got = snap(&d, &w);
        assert_eq!(got.phase, Phase::Finished, "copy cannot fail dictation");
        assert_eq!(
            got.notice.as_deref(),
            Some(
                "Copied to the clipboard. Could not keep troubleshooting audio: permission denied."
            ),
            "actionable notice"
        );
        assert!(!got.text.is_empty(), "usable text remains");
    }

    fn app(term: &str, spoken: Option<&str>) -> scriber_core::app_terms::AppTerm {
        scriber_core::app_terms::AppTerm {
            term: term.into(),
            spoken: spoken.map(str::to_string),
        }
    }

    fn ranked(term: &str, spoken: Option<&str>) -> RankedTerm {
        RankedTerm::Term(app(term, spoken))
    }

    /// Transcribes one segment and closes the supplied session.
    fn app_heard(d: &mut Dictation, w: &World, p: &Ports<'_>, text: &str) {
        let job = d.pause(p).unwrap().unwrap();
        assert!(d.done(p).unwrap().is_none());
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(text.into()));
        let _snapshot = d.complete(w.run(&job), p);
    }

    fn last_prompt(w: &World) -> String {
        w.transcriber
            .calls
            .borrow()
            .last()
            .unwrap()
            .1
            .clone()
            .unwrap()
    }

    #[test]
    fn default_whisper_snapshots_glossary_while_ranked_splices_live_at_enqueue() {
        let w = World::default();
        let p = w.ports();
        let mut d = idle(&w);
        w.files.set_vocabulary(Some("Before"));
        let _new = d.apply(Action::New, "", &p).unwrap();
        w.files.set_vocabulary(Some("After"));
        // Default path (no ranked override) keeps the New-time glossary snapshot for Whisper.
        let _recording = d.apply(Action::Record, "", &p).unwrap();
        app_heard(&mut d, &w, &p, "Hello.");
        assert_eq!(last_prompt(&w), format!("{STYLE} Glossary: Before."));

        // Ranked override splices the live user glossary at each segment enqueue.
        d.new_session(&p).unwrap();
        d.set_ranked_terms(vec![
            ranked("First", Some("say first")),
            RankedTerm::UserVocabulary,
        ]);
        w.files.set_vocabulary(Some("LiveOne"));
        d.record(&p).unwrap();
        let first = d.pause(&p).unwrap().unwrap();
        // Mutating ranking and glossary after Pause must not affect `first`, but applies to `second`.
        d.set_ranked_terms(vec![ranked("Second", None), RankedTerm::UserVocabulary]);
        w.files.set_vocabulary(Some("LiveTwo"));
        d.resume(&p).unwrap();
        let second = d.done(&p).unwrap().unwrap();
        finish(&mut d, &w, &first);
        finish(&mut d, &w, &second);
        let prompts: Vec<_> = w
            .transcriber
            .calls
            .borrow()
            .iter()
            .map(|(_, prompt)| prompt.clone().unwrap())
            .collect();
        assert_eq!(
            prompts,
            [
                format!("{STYLE} Glossary: Before."),
                format!("{STYLE} Glossary: First, LiveOne."),
                format!("{STYLE} Glossary: Second, LiveTwo."),
            ]
        );

        // clear_ranked_terms restores standalone default Whisper snapshot behavior.
        d.new_session(&p).unwrap();
        d.clear_ranked_terms();
        w.files.set_vocabulary(Some("ChangedAfterNew"));
        d.record(&p).unwrap();
        app_heard(&mut d, &w, &p, "Hello.");
        assert_eq!(last_prompt(&w), scriber_core::vocabulary::prompt("LiveTwo"));

        // set_ranked_terms(vec![]) is an active empty override (omits user glossary).
        d.new_session(&p).unwrap();
        d.set_ranked_terms(vec![]);
        d.record(&p).unwrap();
        app_heard(&mut d, &w, &p, "Hello.");
        assert_eq!(last_prompt(&w), STYLE);
    }

    #[test]
    fn app_setters_are_silent_in_every_phase_and_replace_the_list() {
        for phase in PHASES {
            let w = World::default();
            let (mut d, _jobs) = at(&w, phase);
            let before = snap(&d, &w);
            let files = w.files.files.borrow().clone();
            d.set_ranked_terms(vec![ranked("First", None), RankedTerm::UserVocabulary]);
            d.set_ranked_terms(vec![ranked("Second", None)]);
            assert_eq!(snap(&d, &w), before);
            d.set_ranked_terms(vec![]);
            d.clear_ranked_terms();
            assert_eq!(snap(&d, &w), before);
            assert_eq!(*w.files.files.borrow(), files);
        }
    }

    /// A recording with ranked terms, context and cleanup, ready for its queued cleanup job.
    fn app_cleanup(
        w: &World,
        terms: Vec<RankedTerm>,
        turns: &[&str],
        raw: &str,
    ) -> (Dictation, Job) {
        cleanup_on(w);
        let p = w.context_ports();
        let mut d = idle(w);
        d.set_ranked_terms(vec![ranked("Replaced", None)]);
        d.set_ranked_terms(terms);
        d.set_context(strings(turns));
        d.new_session(&p).unwrap();
        d.discard(&p).unwrap();
        d.record(&p).unwrap();
        app_heard(&mut d, w, &p, raw);
        let job = w.queue.jobs.borrow_mut().pop().unwrap();
        assert!(format!("{job:?}").contains("Cleanup"));
        (d, job)
    }

    #[test]
    fn app_glossary_and_context_file_are_snapshotted_together() {
        // Accepted, rejected, and failed cleanup all archive the enqueue-time ranked snapshot.
        let expected_context = r#"{"turns":["Use StreamRecorder"],"terms":[],"app_terms":[{"term":"tightbeam-lead","spoken":"tightbeam lead"},{"term":"Zed"}]}"#;
        for outcome in [Ok(CLAWED), Ok("```fenced```"), Err("ollama down")] {
            let w = World::default();
            w.lexicon.set(&["use"]);
            let (mut d, job) = app_cleanup(
                &w,
                vec![
                    ranked("tightbeam-lead", Some("tightbeam lead")),
                    ranked("Zed", None),
                ],
                &["Use StreamRecorder"],
                CLAWED,
            );
            d.set_ranked_terms(vec![ranked("Later", None)]);
            d.set_context(strings(&["Mutated turn"]));
            let s = cleaned(&w, &mut d, &job, outcome);
            assert_eq!(s.phase, Phase::Finished);
            assert_eq!(
                glossary_block(&w.cleaner.calls.borrow()[0].1),
                "tightbeam-lead (spoken: tightbeam lead)\nZed",
                "ranked cleanup excludes unranked context::terms and ignores post-enqueue setter mutation"
            );
            assert_eq!(
                entry_file(&w, "context.json").as_deref(),
                Some(expected_context),
                "context.json archives verbatim turns, empty extracted terms, and full normalized explicit app_terms"
            );
        }
    }

    #[test]
    fn app_only_context_is_written_with_cleanup_on_and_off() {
        for cleanup in [true, false] {
            let w = World::default();
            if cleanup {
                cleanup_on(&w);
            }
            let p = w.library_cleaner_ports();
            let mut d = idle(&w);
            d.set_ranked_terms(vec![ranked("Zed", Some("zed"))]);
            d.new_session(&p).unwrap();
            d.record(&p).unwrap();
            app_heard(&mut d, &w, &p, CLAWED);
            if cleanup {
                let job = w.queue.jobs.borrow_mut().pop().unwrap();
                let _s = cleaned(&w, &mut d, &job, Ok(CLAWED));
            }
            assert_eq!(
                entry_file(&w, "context.json").as_deref(),
                Some(r#"{"turns":[],"terms":[],"app_terms":[{"term":"Zed"}]}"#)
            );
        }
        // Marker-only ranked list with no turns writes no context.json.
        let w = World::default();
        let p = w.library_cleaner_ports();
        let mut d = idle(&w);
        d.set_ranked_terms(vec![RankedTerm::UserVocabulary]);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        app_heard(&mut d, &w, &p, CLAWED);
        assert_eq!(entry_file(&w, "context.json"), None);
    }

    #[test]
    fn ranked_cleanup_enforces_200_merged_cap_and_clear_restores_standalone_policy() {
        // Explicit-first with 205 user terms: 1 explicit + 199 user = 200 merged cap.
        let w = World::default();
        let users: Vec<_> = (0..205).map(|i| format!("User{i:03}")).collect();
        w.files.set_vocabulary(Some(&users.join("\n")));
        let (mut d, job) = app_cleanup(
            &w,
            vec![
                ranked("LeadExplicit", Some("lead explicit")),
                RankedTerm::UserVocabulary,
            ],
            &["Check StreamRecorder"],
            CLAWED,
        );
        let _s = cleaned(&w, &mut d, &job, Ok(CLAWED));
        let block = glossary_block(&w.cleaner.calls.borrow()[0].1);
        let lines: Vec<_> = block.lines().collect();
        assert_eq!(lines.len(), 200, "merged ranked cleanup capped at 200");
        assert_eq!(lines[0], "LeadExplicit (spoken: lead explicit)");
        assert_eq!(lines[1], "User000");
        assert_eq!(lines[199], "User198");
        assert!(
            !lines.contains(&"User199") && !lines.contains(&"StreamRecorder"),
            "trailing user terms past 200 and unranked context terms are absent"
        );

        // User-first with 200 user terms + 2 explicit terms: explicit clipped from request, archived in full.
        let w2 = World::default();
        let users200: Vec<_> = (0..200).map(|i| format!("User{i:03}")).collect();
        w2.files.set_vocabulary(Some(&users200.join("\n")));
        let (mut d2, job2) = app_cleanup(
            &w2,
            vec![
                RankedTerm::UserVocabulary,
                ranked("ClippedOne", Some("clipped one")),
                ranked("ClippedTwo", None),
            ],
            &["Use StreamRecorder"],
            CLAWED,
        );
        let _s2 = cleaned(&w2, &mut d2, &job2, Ok(CLAWED));
        let block2 = glossary_block(&w2.cleaner.calls.borrow()[0].1);
        let lines2: Vec<_> = block2.lines().collect();
        assert_eq!(lines2.len(), 200, "200 user terms fill the merged cap");
        assert_eq!(lines2[0], "User000");
        assert_eq!(lines2[199], "User199");
        let file2: Value = serde_json::from_str(&entry_file(&w2, "context.json").unwrap()).unwrap();
        assert_eq!(file2["turns"], json!(["Use StreamRecorder"]));
        assert_eq!(file2["terms"], json!([]));
        assert_eq!(
            file2["app_terms"],
            json!([
                {"term": "ClippedOne", "spoken": "clipped one"},
                {"term": "ClippedTwo"}
            ]),
            "context.json preserves full normalized explicit input even when clipped from cleanup"
        );

        // clear_ranked_terms restores standalone cleanup policy (200 user + up to 30 context).
        let w3 = World::default();
        cleanup_on(&w3);
        w3.files.set_vocabulary(Some(&users200.join("\n")));
        let context: Vec<_> = (0..40).map(|i| format!("Context{i}")).collect();
        let turn = context.join(" ");
        let p3 = w3.context_ports();
        let mut d3 = idle(&w3);
        d3.set_ranked_terms(vec![ranked("OverrideOnly", None)]);
        d3.clear_ranked_terms();
        d3.set_context(vec![turn]);
        d3.new_session(&p3).unwrap();
        d3.record(&p3).unwrap();
        app_heard(&mut d3, &w3, &p3, CLAWED);
        let job3 = w3.queue.jobs.borrow_mut().pop().unwrap();
        let _s3 = cleaned(&w3, &mut d3, &job3, Ok(CLAWED));
        let block3 = glossary_block(&w3.cleaner.calls.borrow()[0].1);
        let lines3: Vec<_> = block3.lines().collect();
        assert_eq!(lines3.len(), 230, "standalone: 200 user + 30 context");
        assert_eq!(&lines3[..200], users200);
        assert_eq!(lines3[200], "Context0");
        assert_eq!(lines3[229], "Context29");
        let file3: Value = serde_json::from_str(&entry_file(&w3, "context.json").unwrap()).unwrap();
        assert_eq!(file3["terms"].as_array().unwrap().len(), 30);
        assert!(
            file3.get("app_terms").is_none(),
            "cleared override writes no app_terms"
        );
    }

    #[test]
    fn ranked_user_vocabulary_splicing_dedup_orders_and_repeated_marker() {
        // Both VocabularyOrder values, overlaps on each side of UserVocabulary, and repeated marker.
        for (order, expected_glossary, expected_cleanup) in [
            (
                VocabularyOrder::LearnedFirst,
                vec![
                    "BeforeOverlap",
                    "LearnedOnly",
                    "SharedUser",
                    "AfterOverlap",
                    "VocabOnly",
                    "TailExplicit",
                ],
                "BeforeOverlap (spoken: before alias)\nLearnedOnly\nSharedUser\nAfterOverlap\nVocabOnly\nTailExplicit",
            ),
            (
                VocabularyOrder::VocabularyFirst,
                vec![
                    "BeforeOverlap",
                    "AfterOverlap",
                    "shareduser",
                    "VocabOnly",
                    "LearnedOnly",
                    "TailExplicit",
                ],
                "BeforeOverlap (spoken: before alias)\nAfterOverlap\nshareduser\nVocabOnly\nLearnedOnly\nTailExplicit",
            ),
        ] {
            let w = World::default();
            cleanup_on(&w);
            w.transcriber.model.set(SpeechModel::ParakeetTdt06bV3);
            w.files
                .write(LEARNED, b"LearnedOnly\nSharedUser\nbeforeoverlap\n")
                .unwrap();
            w.files
                .set_vocabulary(Some("AfterOverlap\nshareduser\nVocabOnly\n"));
            let p = w.context_ports();
            let mut d = idle(&w).with_vocabulary_order(order, &p);
            d.set_ranked_terms(vec![
                ranked("BeforeOverlap", Some("before alias")),
                RankedTerm::UserVocabulary,
                ranked("afteroverlap", Some("after alias")),
                ranked("TailExplicit", None),
                RankedTerm::UserVocabulary,
            ]);
            d.new_session(&p).unwrap();
            d.record(&p).unwrap();
            app_heard(&mut d, &w, &p, CLAWED);
            assert_eq!(
                w.transcriber.hints.borrow()[0].terms,
                strings(&expected_glossary),
                "{order:?}: Parakeet hint terms splice live glossary at first marker with first-wins dedup"
            );
            let job = w.queue.jobs.borrow_mut().pop().unwrap();
            let _s = cleaned(&w, &mut d, &job, Ok(CLAWED));
            assert_eq!(
                glossary_block(&w.cleaner.calls.borrow()[0].1),
                expected_cleanup,
                "{order:?}: cleanup matches exact spliced order, keeps earlier explicit alias and omits later collided alias"
            );
        }
    }

    #[test]
    fn ranked_marker_absent_and_unreadable_glossary_fall_back_to_explicit_terms() {
        // Marker absent with populated user files omits user glossary from hints and cleanup.
        let w_absent = World::default();
        cleanup_on(&w_absent);
        w_absent
            .transcriber
            .model
            .set(SpeechModel::ParakeetTdt06bV3);
        w_absent.files.write(LEARNED, b"LearnedOnly\n").unwrap();
        w_absent.files.set_vocabulary(Some("VocabOnly\n"));
        let p_absent = w_absent.context_ports();
        let mut d_absent = idle(&w_absent);
        d_absent.set_ranked_terms(vec![ranked("ExplicitOnly", Some("explicit only"))]);
        d_absent.new_session(&p_absent).unwrap();
        d_absent.record(&p_absent).unwrap();
        app_heard(&mut d_absent, &w_absent, &p_absent, CLAWED);
        assert_eq!(
            w_absent.transcriber.hints.borrow()[0],
            TranscribeHint {
                terms: strings(&["ExplicitOnly"]),
                prompt: None,
                context: None,
            },
            "absent marker omits populated user glossary from speech hint"
        );
        let job_absent = w_absent.queue.jobs.borrow_mut().pop().unwrap();
        let _s_absent = cleaned(&w_absent, &mut d_absent, &job_absent, Ok(CLAWED));
        assert_eq!(
            glossary_block(&w_absent.cleaner.calls.borrow()[0].1),
            "ExplicitOnly (spoken: explicit only)",
            "absent marker omits populated user glossary from cleanup"
        );

        // Explicit-only fallback when glossary files are unreadable or non-UTF-8 with marker present.
        for non_utf8 in [false, true] {
            let w_bad = World::default();
            cleanup_on(&w_bad);
            w_bad.transcriber.model.set(SpeechModel::ParakeetTdt06bV3);
            if non_utf8 {
                w_bad.files.write("vocabulary.txt", b"\xff\xfe").unwrap();
                w_bad.files.write(LEARNED, b"\xff\xfe").unwrap();
            } else {
                w_bad.files.set_vocabulary(Some("UnreadableVocab\n"));
                *w_bad.files.fail_read_suffix.borrow_mut() = Some("vocabulary.txt".to_string());
            }
            let p_bad = w_bad.context_ports();
            let mut d_bad = idle(&w_bad);
            d_bad.set_ranked_terms(vec![
                ranked("ExplicitAlpha", None),
                RankedTerm::UserVocabulary,
                ranked("ExplicitBeta", None),
            ]);
            d_bad.new_session(&p_bad).unwrap();
            d_bad.record(&p_bad).unwrap();
            app_heard(&mut d_bad, &w_bad, &p_bad, CLAWED);
            assert_eq!(
                w_bad.transcriber.hints.borrow()[0].terms,
                strings(&["ExplicitAlpha", "ExplicitBeta"]),
                "non_utf8={non_utf8}: unreadable/non-UTF-8 glossary falls back to explicit-only terms"
            );
            let job_bad = w_bad.queue.jobs.borrow_mut().pop().unwrap();
            let _s_bad = cleaned(&w_bad, &mut d_bad, &job_bad, Ok(CLAWED));
            assert_eq!(
                glossary_block(&w_bad.cleaner.calls.borrow()[0].1),
                "ExplicitAlpha\nExplicitBeta",
                "non_utf8={non_utf8}: cleanup falls back to explicit-only terms"
            );
        }
    }

    #[test]
    fn recovered_retry_keeps_launch_prompt_and_uses_ranked_override_when_set() {
        // Default recovered retry (no ranked override) keeps launch glossary snapshot for Whisper.
        let w = World::default();
        w.lexicon.set(&["inspect"]);
        cleanup_on(&w);
        w.files.write(LEARNED, b"tightbeam\n").unwrap();
        w.files.set_vocabulary(Some("Rust\n"));
        w.files.put_segment(0, encode_wav(&speech(16_000)));
        let p = w.context_ports();
        let mut d = Dictation::recover(&p);
        d.set_context(strings(&["Inspect StreamRecorder"]));
        let jobs = d.retry(&p).unwrap();
        d.set_context(strings(&["LaterTurnOnly"]));
        let _transcribed = d.complete(w.run(&jobs[0]), &p);
        assert_eq!(
            w.transcriber.hints.borrow()[0],
            TranscribeHint {
                terms: Vec::new(),
                prompt: Some(format!("{STYLE} Glossary: tightbeam, Rust.")),
                context: None,
            },
            "default recovered Whisper retry keeps launch prompt only"
        );
        let job = w.queue.jobs.borrow_mut().pop().unwrap();
        let _s = cleaned(&w, &mut d, &job, Ok("hello world"));
        assert_eq!(
            glossary_block(&w.cleaner.calls.borrow()[0].1),
            "tightbeam\nRust\nLaterTurnOnly",
            "default recovered cleanup uses current user glossary and context"
        );

        // Ranked override on recovered retry freezes ranked hint at retry enqueue.
        let w2 = World::default();
        cleanup_on(&w2);
        w2.transcriber.model.set(SpeechModel::Qwen3Asr17b);
        w2.files.write(LEARNED, b"tightbeam\n").unwrap();
        w2.files.set_vocabulary(Some("Rust\n"));
        w2.files.put_segment(0, encode_wav(&speech(16_000)));
        let p2 = w2.context_ports();
        let mut d2 = Dictation::recover(&p2);
        d2.set_ranked_terms(vec![
            ranked("SQL", Some("sequel")),
            RankedTerm::UserVocabulary,
        ]);
        d2.set_context(strings(&["Inspect StreamRecorder"]));
        let jobs2 = d2.retry(&p2).unwrap();
        d2.set_ranked_terms(vec![ranked("LateAppTerm", Some("late app"))]);
        d2.set_context(strings(&["LaterTurnOnly"]));
        let _t2 = d2.complete(w2.run(&jobs2[0]), &p2);
        assert_eq!(
            w2.transcriber.hints.borrow()[0],
            TranscribeHint {
                terms: strings(&["SQL", "tightbeam", "Rust"]),
                prompt: None,
                context: Some("Inspect StreamRecorder".to_string()),
            },
            "ranked recovered Qwen retry freezes ranked terms (without unranked extraction) and retry-time context"
        );
        let cleanup_job = w2.queue.jobs.borrow_mut().pop().unwrap();
        let _s2 = cleaned(&w2, &mut d2, &cleanup_job, Ok("hello world"));
        assert_eq!(
            glossary_block(&w2.cleaner.calls.borrow()[0].1),
            "LateAppTerm (spoken: late app)",
            "cleanup snapshots current ranked terms when its job is built"
        );
    }

    /// 199 user terms (`UserOverlap` + `User001`..`User198`) paired with a ranked list
    /// containing one surviving explicit term (`SQL`), one glossary-first collision
    /// (`useroverlap` with alias `blargh`), and one clipped explicit term (`ClippedApp`
    /// with alias `quuxx`).
    fn ranked_exclusion_fixture() -> (String, Vec<RankedTerm>) {
        let mut users = vec!["UserOverlap".to_string()];
        for i in 1..199 {
            users.push(format!("User{i:03}"));
        }
        let vocab_text = format!("{}\n", users.join("\n"));
        let ranked_list = vec![
            RankedTerm::UserVocabulary,
            ranked("SQL", Some("sequel")),
            ranked("useroverlap", Some("blargh")),
            ranked("ClippedApp", Some("quuxx")),
        ];
        (vocab_text, ranked_list)
    }

    #[test]
    fn ranked_cleanup_does_not_widen_filter_for_collided_or_clipped_aliases() {
        let (vocab_text, ranked_list) = ranked_exclusion_fixture();
        let w = World::default();
        w.files.set_vocabulary(Some(&vocab_text));
        let (mut d, job) = app_cleanup(
            &w,
            ranked_list,
            &[],
            "Run the sequel query with blargh and quuxx.",
        );
        d.set_ranked_terms(vec![ranked("UnrelatedLater", None)]);
        d.clear_ranked_terms();
        let reply = json!({
            "transcript": "Run the SQL query with UserOverlap and ClippedApp.",
            "learned": [],
            "replacements": [
                {"from": "sequel", "to": "SQL"},
                {"from": "blargh", "to": "UserOverlap"},
                {"from": "quuxx", "to": "ClippedApp"}
            ]
        })
        .to_string();
        let s = cleaned(&w, &mut d, &job, Ok(&reply));
        assert_eq!(s.phase, Phase::Finished);
        let block = glossary_block(&w.cleaner.calls.borrow()[0].1);
        let lines: Vec<_> = block.lines().collect();
        assert_eq!(
            lines.len(),
            200,
            "199 user terms + 1 surviving explicit term"
        );
        assert_eq!(
            lines[0], "UserOverlap",
            "glossary-first collision keeps user spelling without explicit alias"
        );
        assert_eq!(
            lines[199], "SQL (spoken: sequel)",
            "surviving explicit term renders its spoken alias"
        );
        assert!(
            !block.contains("blargh")
                && !block.contains("ClippedApp")
                && !block.contains("quuxx")
                && !block.contains("UnrelatedLater"),
            "collided alias, clipped term/alias, and post-enqueue mutation stay out of cleaner request"
        );
        assert_eq!(
            s.text, "Run the SQL query with blargh and quuxx.",
            "filter preserves surviving spoken replacement and reverts non-surviving collided/clipped aliases"
        );
    }

    #[test]
    fn ranked_cleanup_learning_excludes_all_frozen_explicit_spellings_and_aliases() {
        let (vocab_text, ranked_list) = ranked_exclusion_fixture();
        let w = World::default();
        w.files.set_vocabulary(Some(&vocab_text));
        let raw = "UserOverlap is spelled U-S-E-R-O-V-E-R-L-A-P. \
            Blargh is spelled B-L-A-R-G-H. \
            ClippedApp is spelled C-L-I-P-P-E-D-A-P-P. \
            Quuxx is spelled Q-U-U-X-X. \
            SQL is spelled S-Q-L. \
            Sequel is spelled S-E-Q-U-E-L. \
            FreshBrand is spelled F-R-E-S-H-B-R-A-N-D.";
        let (mut d, job) = app_cleanup(&w, ranked_list, &[], raw);
        d.set_ranked_terms(vec![ranked("UnrelatedLater", None)]);
        d.clear_ranked_terms();
        let reply = json!({
            "transcript": raw,
            "learned": [
                "UserOverlap",
                "Blargh",
                "ClippedApp",
                "Quuxx",
                "SQL",
                "Sequel",
                "FreshBrand"
            ],
            "replacements": []
        })
        .to_string();
        let s = cleaned(&w, &mut d, &job, Ok(&reply));
        assert_eq!(s.phase, Phase::Finished);
        assert_eq!(
            s.learned,
            vec!["FreshBrand".to_string()],
            "only FreshBrand is learned; surviving, collided, and clipped explicit spellings and aliases are all excluded"
        );
        assert_eq!(
            learned_file(&w).as_deref(),
            Some(b"FreshBrand\n".as_slice())
        );
        assert_eq!(
            w.files.read("vocabulary.txt").unwrap(),
            vocab_text.as_bytes()
        );
    }

    fn make_managed_at(
        target: Phase,
        src: &scriber_core::download::Source,
    ) -> (World, Dictation, Vec<Job>) {
        let w = World::default();
        w.transcriber.loaded.set(true);
        let p = w.ports();
        let mut d = Dictation::launch_managed_from(src.clone(), &p);
        assert_eq!(
            d.lifecycle(),
            scriber_core::dictation::ModelLifecycle::Managed,
            "managed mode"
        );
        if target == Phase::Idle {
            return (w, d, vec![]);
        }
        d.new_session(&p).unwrap();
        if target == Phase::Ready {
            return (w, d, vec![]);
        }
        d.record(&p).unwrap();
        if target == Phase::Recording {
            return (w, d, vec![]);
        }
        let job = d.pause(&p).unwrap().unwrap();
        if target == Phase::Paused {
            return (w, d, vec![job]);
        }
        if target == Phase::Failed {
            w.transcriber
                .answers
                .borrow_mut()
                .push_back(Err("decode error".to_string()));
        }
        assert!(d.done(&p).unwrap().is_none(), "nothing recording");
        if target == Phase::Transcribing {
            return (w, d, vec![job]);
        }
        let _s = d.complete(w.run(&job), &p);
        assert_eq!(d.snapshot(&p).phase, target, "reached target phase");
        (w, d, vec![])
    }

    #[test]
    fn managed_record_resume_and_retry_check_phase_before_model_readiness() {
        use scriber_core::download::Source;

        assert_eq!(
            DictationError::ModelNotLoaded.to_string(),
            "The speech model is not loaded.",
            "ModelNotLoaded sentence"
        );
        let src = Source {
            url: "https://example.test/m.bin".to_string(),
            bytes: 4,
            sha256: "0".repeat(64),
        };
        let path = "/models/managed.bin";

        for (action, legal_phase) in [
            (Action::Record, Phase::Ready),
            (Action::Resume, Phase::Paused),
            (Action::Retry, Phase::Failed),
        ] {
            for phase in PHASES {
                if phase == legal_phase {
                    continue;
                }
                let (w, mut d, _) = make_managed_at(phase, &src);
                *w.transcriber.missing.borrow_mut() = Some(path.to_string());
                w.transcriber.loaded.set(false);
                let p = w.ports();
                let before = d.snapshot(&p);
                let err = d.apply(action, "", &p).unwrap_err();
                assert_eq!(
                    err,
                    DictationError::Illegal { action, phase },
                    "{action:?} in illegal phase {phase:?} checks phase before model readiness"
                );
                assert_eq!(d.snapshot(&p), before, "illegal refusal mutates nothing");
            }
        }

        // Eager Retry preserves existing behavior (allowed even if model unloaded/missing).
        let w = World::default();
        let (mut eager_failed, _) = at(&w, Phase::Failed);
        w.transcriber.loaded.set(false);
        *w.transcriber.missing.borrow_mut() = Some(path.to_string());
        let p = w.ports();
        let eager_jobs = eager_failed.retry(&p).unwrap();
        assert_eq!(
            eager_jobs.len(),
            1,
            "eager Retry still produces segment job"
        );
    }

    fn assert_managed_readiness_for_action(
        action: Action,
        legal_phase: Phase,
        src: &scriber_core::download::Source,
        path: &str,
    ) {
        use scriber_core::dictation::{DOWNLOADING, download_failed};

        // Running fetch wins even if destination file is already visible and loaded.
        let (w, mut d, _) = make_managed_at(legal_phase, src);
        *w.transcriber.missing.borrow_mut() = Some(path.to_string());
        let p = w.ports();
        let _dl_snap = d.apply(Action::DownloadModel, "", &p).unwrap();
        let dl_job = w.queue.jobs.borrow_mut().pop().unwrap();
        *w.transcriber.missing.borrow_mut() = None;
        w.transcriber.loaded.set(true);
        let before = d.snapshot(&p);
        let starts_before = w.recorder.calls.borrow().len();
        assert_eq!(
            d.apply(action, "", &p),
            Err(DictationError::ModelMissing(DOWNLOADING.to_string())),
            "{action:?}: running fetch refuses even when destination exists and loaded"
        );
        assert_eq!(d.snapshot(&p), before, "{action:?}: session unchanged");
        assert_eq!(
            w.recorder.calls.borrow().len(),
            starts_before,
            "{action:?}: recorder untouched"
        );

        // Failed fetch + missing file -> ModelMissing(download_failed(reason)).
        *w.downloader.refuse.borrow_mut() = Some("offline".to_string());
        *w.transcriber.missing.borrow_mut() = Some(path.to_string());
        let _failed_dl = d.complete(w.run(&dl_job), &p);
        let before_failed = d.snapshot(&p);
        assert_eq!(
            d.apply(action, "", &p),
            Err(DictationError::ModelMissing(download_failed("offline"))),
            "{action:?}: missing file after failed fetch reports download_failed"
        );
        assert_eq!(
            d.snapshot(&p),
            before_failed,
            "{action:?}: session unchanged"
        );
        assert_eq!(
            w.recorder.calls.borrow().len(),
            starts_before,
            "{action:?}: recorder untouched"
        );

        // Idle fetch + missing file -> ModelMissing(model_missing(path)).
        let (w2, mut d2, _) = make_managed_at(legal_phase, src);
        *w2.transcriber.missing.borrow_mut() = Some(path.to_string());
        w2.transcriber.loaded.set(true);
        let p2 = w2.ports();
        let before2 = d2.snapshot(&p2);
        let starts2 = w2.recorder.calls.borrow().len();
        assert_eq!(
            d2.apply(action, "", &p2),
            Err(DictationError::ModelMissing(model_missing(path))),
            "{action:?}: missing file while fetch Idle reports model_missing"
        );
        assert_eq!(d2.snapshot(&p2), before2, "{action:?}: session unchanged");
        assert_eq!(
            w2.recorder.calls.borrow().len(),
            starts2,
            "{action:?}: recorder untouched"
        );

        // Installed file + cold residency -> ModelNotLoaded.
        *w2.transcriber.missing.borrow_mut() = None;
        w2.transcriber.loaded.set(false);
        let before_cold = d2.snapshot(&p2);
        assert_eq!(
            d2.apply(action, "", &p2),
            Err(DictationError::ModelNotLoaded),
            "{action:?}: installed cold model returns ModelNotLoaded"
        );
        assert_eq!(
            d2.snapshot(&p2),
            before_cold,
            "{action:?}: cold refusal mutates nothing"
        );
        assert_eq!(
            w2.recorder.calls.borrow().len(),
            starts2,
            "{action:?}: recorder untouched on cold refusal"
        );

        // Installed file + loaded residency -> admitted!
        w2.transcriber.loaded.set(true);
        let admitted = d2.apply(action, "", &p2).unwrap();
        let want_phase = match action {
            Action::Record | Action::Resume => Phase::Recording,
            Action::Retry => Phase::Transcribing,
            Action::New
            | Action::Pause
            | Action::Done
            | Action::Discard
            | Action::Copy
            | Action::Accept
            | Action::DownloadModel
            | Action::UndoLearn => Phase::Idle,
        };
        assert_eq!(
            admitted.phase, want_phase,
            "{action:?}: admitted once installed and loaded"
        );
    }

    #[test]
    fn managed_record_resume_and_retry_refusal_matrix_and_positive_admission() {
        use scriber_core::download::Source;

        let src = Source {
            url: "https://example.test/m.bin".to_string(),
            bytes: 4,
            sha256: "0".repeat(64),
        };
        for (action, legal_phase) in [
            (Action::Record, Phase::Ready),
            (Action::Resume, Phase::Paused),
            (Action::Retry, Phase::Failed),
        ] {
            assert_managed_readiness_for_action(action, legal_phase, &src, "/models/managed.bin");
        }
    }

    #[test]
    fn managed_segments_use_transcribe_loaded_never_lazy_load() {
        let w = World::default();
        let p = w.ports();
        let mut d = Dictation::launch_managed_local(&p);
        w.transcriber.loaded.set(true);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let capture_job = d.pause(&p).unwrap().unwrap();
        assert!(
            capture_job.uses_speech_model(),
            "capture segment uses speech model"
        );

        // Release context before Job::run: nonsilent managed segment must NOT lazily load.
        assert!(w.transcriber.release(), "released context");
        let loads_before = w.transcriber.loads.get();
        let outcome = w.run(&capture_job);
        assert_eq!(
            w.transcriber.loads.get(),
            loads_before,
            "managed capture segment never invokes lazy loader"
        );
        assert!(
            w.transcriber.calls.borrow().is_empty(),
            "transcribe did not run"
        );
        let _none = d.done(&p).unwrap();
        let failed = d.complete(outcome, &p);
        assert_eq!(failed.phase, Phase::Failed, "segment failure fails session");
        assert!(
            failed
                .error
                .as_deref()
                .is_some_and(|e| e.contains("the speech model is not loaded")),
            "error names unloaded model: {:?}",
            failed.error
        );

        // Reload to admit Retry, then release before running the retry job.
        w.transcriber.loaded.set(true);
        let retry_jobs = d.retry(&p).unwrap();
        assert_eq!(retry_jobs.len(), 1, "one retry job");
        assert!(
            retry_jobs[0].uses_speech_model(),
            "retry segment uses speech model"
        );
        assert!(w.transcriber.release(), "released before retry job runs");
        let retry_outcome = w.run(&retry_jobs[0]);
        assert_eq!(
            w.transcriber.loads.get(),
            loads_before,
            "managed retry segment never invokes lazy loader"
        );
        let failed_again = d.complete(retry_outcome, &p);
        assert_eq!(failed_again.phase, Phase::Failed, "failed again");

        // Reload and run retry while loaded: transcribe_loaded succeeds.
        w.transcriber.loaded.set(true);
        let retry_jobs2 = d.retry(&p).unwrap();
        let ok_outcome = w.run(&retry_jobs2[0]);
        assert_eq!(
            w.transcriber.loaded_calls.borrow().len(),
            1,
            "transcribe_loaded executed once"
        );
        assert_eq!(
            w.transcriber.loads.get(),
            loads_before,
            "no lazy loader invoked"
        );
        let finished = d.complete(ok_outcome, &p);
        assert_eq!(finished.phase, Phase::Finished, "finished on loaded retry");
        assert_eq!(finished.text, "segment 0", "transcribed text");
    }

    #[test]
    fn managed_silence_skips_transcriber_and_eager_segments_still_lazy_load() {
        let w = World::default();
        let p = w.ports();
        let mut d = Dictation::launch_managed_local(&p);
        w.transcriber.loaded.set(true);
        w.recorder
            .captures
            .borrow_mut()
            .push_back(Ok(Captured::new(vec![0.0; 16_000], 1, 16_000)));
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let silent_job = d.done(&p).unwrap().unwrap();
        assert!(w.transcriber.release(), "released before silent segment");
        let silent_done = d.complete(w.run(&silent_job), &p);
        assert_eq!(
            silent_done.phase,
            Phase::Finished,
            "silent managed segment finishes without needing a loaded model"
        );
        assert_eq!(
            silent_done.notice.as_deref(),
            Some(NOTHING_HEARD),
            "nothing heard"
        );
        assert!(
            w.transcriber.loaded_calls.borrow().is_empty(),
            "transcriber was not called for silence"
        );

        let ew = World::default();
        let ep = ew.ports();
        let mut ed = Dictation::launch_local(&ep);
        ew.queue.jobs.borrow_mut().clear();
        assert!(!ew.transcriber.is_loaded(), "unloaded before eager segment");
        ed.new_session(&ep).unwrap();
        ed.record(&ep).unwrap();
        let eager_job = ed.done(&ep).unwrap().unwrap();
        let eager_done = ed.complete(ew.run(&eager_job), &ep);
        assert_eq!(eager_done.phase, Phase::Finished, "eager segment succeeded");
        assert_eq!(ew.transcriber.loads.get(), 1, "eager segment lazily loaded");
        assert!(
            ew.transcriber.loaded_calls.borrow().is_empty(),
            "eager segment used transcribe, not transcribe_loaded"
        );
    }

    #[test]
    fn speech_model_busy_and_job_classification_cover_all_states_and_work_kinds() {
        // Busy classification across all 7 phases when not downloading.
        for phase in PHASES {
            let w = World::default();
            let (d, _) = at(&w, phase);
            let want_busy = matches!(
                phase,
                Phase::Recording | Phase::Paused | Phase::Transcribing
            );
            assert_eq!(
                d.speech_model_busy(),
                want_busy,
                "phase {phase:?}: speech_model_busy"
            );
        }

        // Busy when downloading even in Idle.
        let w = World::default();
        *w.transcriber.missing.borrow_mut() = Some("/m.bin".to_string());
        let p = w.ports();
        let dl_session = Dictation::launch_from(SpeechModel::WhisperLargeV3Turbo.source(), &p);
        assert!(
            dl_session.speech_model_busy(),
            "running fetch marks session busy even in Idle"
        );
        let download_job = w.queue.jobs.borrow_mut().remove(0);
        assert!(
            !download_job.uses_speech_model(),
            "Download job does not use speech model"
        );

        // Warm job uses speech model.
        let w2 = World::default();
        let _warm_session = Dictation::launch_local(&w2.ports());
        let warm_job = w2.queue.jobs.borrow_mut().remove(0);
        assert!(warm_job.uses_speech_model(), "Warm job uses speech model");

        // Cleanup, Encode and Summary jobs do NOT use speech model.
        let w3 = World::default();
        w3.files
            .write(SETTINGS, br#"{"cleanup":true,"summaries":true}"#)
            .unwrap();
        let p3 = w3.library_cleaner_ports();
        let mut d3 = Dictation::launch_managed_local(&p3);
        w3.transcriber.loaded.set(true);
        d3.new_session(&p3).unwrap();
        d3.record(&p3).unwrap();
        let seg_job = d3.done(&p3).unwrap().unwrap();
        assert!(seg_job.uses_speech_model(), "Segment job uses speech model");
        let _cleaning = d3.complete(w3.run(&seg_job), &p3);
        let cleanup_job = w3.queue.jobs.borrow_mut().remove(0);
        assert!(
            !cleanup_job.uses_speech_model(),
            "Cleanup job does not use speech model"
        );
        let _finished = d3.complete(w3.run_with(&cleanup_job, &p3), &p3);
        let library_jobs: Vec<_> = w3.queue.jobs.borrow_mut().drain(..).collect();
        assert_eq!(
            library_jobs.len(),
            2,
            "Encode and Summary jobs queued on archive"
        );
        for job in &library_jobs {
            assert!(
                !job.uses_speech_model(),
                "Encode and Summary jobs do not use speech model"
            );
        }
    }

    #[test]
    fn job_failed_preserves_mark_and_identifiers_for_download_warm_and_segments() {
        // Download: clears download and surfaces download_failed(reason).
        let w = World::default();
        *w.transcriber.missing.borrow_mut() = Some("/m.bin".to_string());
        let p = w.ports();
        let mut dl = Dictation::launch_from(SpeechModel::WhisperLargeV3Turbo.source(), &p);
        let download_job = w.queue.jobs.borrow_mut().remove(0);
        let dl_snap = dl.complete(download_job.failed("the worker panicked"), &p);
        assert_eq!(dl_snap.download, None, "download cleared");
        assert_eq!(
            dl_snap.model_error.as_deref(),
            Some("Could not download the speech model: the worker panicked."),
            "download failure reason preserved"
        );

        // Warm: ignored with no phase or error change.
        let w_warm = World::default();
        let p_warm = w_warm.ports();
        let mut warm = Dictation::launch_local(&p_warm);
        let warm_job = w_warm.queue.jobs.borrow_mut().remove(0);
        let warm_before = warm.snapshot(&p_warm);
        let warm_after = warm.complete(warm_job.failed("the worker panicked"), &p_warm);
        assert_eq!(warm_after, warm_before, "failed warm changes nothing");

        // Segment: preserves segment index and session identity.
        let w_seg = World::default();
        let p_seg = w_seg.ports();
        let mut seg = Dictation::default();
        seg.new_session(&p_seg).unwrap();
        seg.record(&p_seg).unwrap();
        let seg0 = seg.pause(&p_seg).unwrap().unwrap();
        seg.resume(&p_seg).unwrap();
        let seg1 = seg.done(&p_seg).unwrap().unwrap();
        let _part0 = seg.complete(w_seg.run(&seg0), &p_seg);
        let failed = seg.complete(seg1.failed("the worker panicked"), &p_seg);
        assert_eq!(failed.phase, Phase::Failed, "segment panic fails session");
        assert_eq!(
            failed.error.as_deref(),
            Some("Part 2 of 2 could not be transcribed: the worker panicked. Retry to try again."),
            "segment index and reason preserved"
        );

        // Stale segment job from a discarded session is ignored.
        let mut seg_stale = Dictation::default();
        seg_stale.new_session(&p_seg).unwrap();
        seg_stale.record(&p_seg).unwrap();
        let stale_seg = seg_stale.pause(&p_seg).unwrap().unwrap();
        seg_stale.discard(&p_seg).unwrap();
        seg_stale.record(&p_seg).unwrap();
        let _fresh_seg = seg_stale.done(&p_seg).unwrap().unwrap();
        let stale_snap = seg_stale.complete(stale_seg.failed("stale panic"), &p_seg);
        assert_eq!(
            stale_snap.phase,
            Phase::Transcribing,
            "stale segment failure ignored"
        );
        assert_eq!(stale_snap.pending, 1, "fresh segment stays pending");
    }

    #[test]
    fn job_failed_preserves_mark_and_identifiers_for_cleanup_encode_and_summary() {
        // Cleanup, Encode, and Summary: cleanup falls back to raw transcript
        // and records cleanup_error; stale cleanup is ignored; failed encode
        // and summary do not bump library_revision.
        let w_clean = World::default();
        w_clean
            .files
            .write(SETTINGS, br#"{"cleanup":true,"summaries":true}"#)
            .unwrap();
        let p_clean = w_clean.library_cleaner_ports();
        let mut d_clean = Dictation::default();
        d_clean.new_session(&p_clean).unwrap();
        d_clean.record(&p_clean).unwrap();
        let s_job = d_clean.done(&p_clean).unwrap().unwrap();
        let waiting_clean = d_clean.complete(w_clean.run(&s_job), &p_clean);
        assert!(waiting_clean.post_processing, "waiting for cleanup");
        let cleanup_job = w_clean.queue.jobs.borrow_mut().remove(0);
        let finished = d_clean.complete(cleanup_job.failed("the worker panicked"), &p_clean);
        assert_eq!(finished.phase, Phase::Finished, "cleanup fallback finishes");
        assert_eq!(finished.text, "segment 0", "raw transcript kept");
        let entry: serde_json::Value = serde_json::from_slice(
            &w_clean
                .files
                .read("library/20261026-140309/entry.json")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(entry["cleanup"], "failed", "entry marks cleanup failed");
        assert_eq!(
            entry["cleanup_error"], "the worker panicked",
            "entry preserves cleanup failure reason"
        );

        let library_jobs: Vec<_> = w_clean.queue.jobs.borrow_mut().drain(..).collect();
        assert_eq!(library_jobs.len(), 2, "encode and summary queued");
        let rev_before = finished.library_revision;
        for job in library_jobs {
            let snap = d_clean.complete(job.failed("the worker panicked"), &p_clean);
            assert_eq!(
                snap.library_revision, rev_before,
                "failed encode/summary leaves library_revision unchanged"
            );
        }

        // Stale cleanup job from an earlier session does not finish a new one.
        d_clean.new_session(&p_clean).unwrap();
        d_clean.record(&p_clean).unwrap();
        let s_job2 = d_clean.done(&p_clean).unwrap().unwrap();
        let waiting2 = d_clean.complete(w_clean.run(&s_job2), &p_clean);
        assert!(
            waiting2.post_processing,
            "second session waiting for cleanup"
        );
        let ignored = d_clean.complete(cleanup_job.failed("stale cleanup panic"), &p_clean);
        assert_eq!(
            ignored.phase,
            Phase::Transcribing,
            "stale cleanup failure ignored"
        );
        assert!(ignored.post_processing, "second cleanup still outstanding");
    }

    #[test]
    fn transcribe_hint_matches_per_model_budgets_on_ranked_path_with_effective_mismatch() {
        let mut users = Vec::new();
        for i in 0..205 {
            users.push(format!("UserTerm{i:03}"));
        }
        let long_turn = format!(
            "older context {} UnextractedJargon {}",
            "x".repeat(300),
            "y".repeat(260)
        );
        let turns = vec!["  first turn  ".to_string(), "   ".to_string(), long_turn];
        let expected_excerpt = scriber_core::context::excerpt(&turns, MAX_PROMPT_CHARS);
        assert!(
            expected_excerpt.as_deref().is_some_and(
                |c| c.chars().count() == MAX_PROMPT_CHARS && c.contains("UnextractedJargon")
            ),
            "test fixture exercises bounded 500-char recent context"
        );
        let mut expected_ranked_prefix = vec!["LeadRanked".to_string()];
        for i in 0..199 {
            expected_ranked_prefix.push(format!("UserTerm{i:03}"));
        }

        for (effective, requested_json) in [
            (
                SpeechModel::WhisperLargeV3Turbo,
                br#"{"speech_model":"parakeet-tdt-0.6b-v3"}"#.as_slice(),
            ),
            (
                SpeechModel::ParakeetTdt06bV3,
                br#"{"speech_model":"whisper-large-v3-turbo"}"#.as_slice(),
            ),
            (
                SpeechModel::Qwen3Asr17b,
                br#"{"speech_model":"whisper-large-v3-turbo"}"#.as_slice(),
            ),
        ] {
            let w = World::default();
            w.transcriber.model.set(effective);
            w.files.write(SETTINGS, requested_json).unwrap();
            w.files.set_vocabulary(Some(&users.join("\n")));
            let p = w.context_ports();
            let mut d = Dictation::recover(&p);
            assert_ne!(
                d.snapshot(&p).requested_model,
                Some(effective),
                "{effective}: requested_model differs from effective_model"
            );
            d.set_ranked_terms(vec![
                ranked("LeadRanked", Some("lead ranked")),
                RankedTerm::UserVocabulary,
            ]);
            d.set_context(turns.clone());
            d.new_session(&p).unwrap();
            d.record(&p).unwrap();
            let job = d.done(&p).unwrap().unwrap();
            let _done = d.complete(w.run_with(&job, &p), &p);
            let got = w.transcriber.hints.borrow()[0].clone();
            match effective {
                SpeechModel::WhisperLargeV3Turbo => {
                    let expected_prompt =
                        scriber_core::vocabulary::prompt_for(&expected_ranked_prefix);
                    assert!(
                        expected_prompt.contains("LeadRanked")
                            && expected_prompt.chars().count() <= MAX_PROMPT_CHARS
                            && !expected_prompt.contains("UnextractedJargon"),
                        "Whisper ranked prompt stays budgeted and excludes unextracted jargon"
                    );
                    assert_eq!(
                        got,
                        TranscribeHint {
                            terms: Vec::new(),
                            prompt: Some(expected_prompt),
                            context: None,
                        },
                        "Whisper ranked hint is ([], prompt, None) following effective model"
                    );
                }
                SpeechModel::ParakeetTdt06bV3 => {
                    assert_eq!(
                        got,
                        TranscribeHint {
                            terms: expected_ranked_prefix.clone(),
                            prompt: None,
                            context: None,
                        },
                        "Parakeet ranked hint is (200-term prefix, None, None) without context extraction"
                    );
                }
                SpeechModel::Qwen3Asr17b => {
                    assert_eq!(
                        got,
                        TranscribeHint {
                            terms: expected_ranked_prefix.clone(),
                            prompt: None,
                            context: expected_excerpt.clone(),
                        },
                        "Qwen ranked hint is (200-term prefix, None, bounded excerpt) without context extraction"
                    );
                }
            }
        }
    }

    #[test]
    fn transcribe_hint_matches_per_model_budgets_on_default_path() {
        for effective in SpeechModel::ALL {
            let w = World::default();
            w.transcriber.model.set(effective);
            w.lexicon.set(&["ordinary", "check"]);
            w.files.write(LEARNED, b"LearnedOne\n").unwrap();
            w.files
                .set_vocabulary(Some("VocabOne\nvocabone\nVocabTwo\n"));
            let p = w.context_ports();
            let mut d = Dictation::recover(&p);
            d.set_context(strings(&["ordinary check yukara StreamRecorder"]));
            d.new_session(&p).unwrap();
            d.record(&p).unwrap();
            let job = d.done(&p).unwrap().unwrap();
            let _done = d.complete(w.run_with(&job, &p), &p);
            let got = w.transcriber.hints.borrow()[0].clone();
            let default_terms = strings(&[
                "LearnedOne",
                "VocabOne",
                "VocabTwo",
                "yukara",
                "StreamRecorder",
            ]);
            match effective {
                SpeechModel::WhisperLargeV3Turbo => {
                    assert_eq!(
                        got,
                        TranscribeHint {
                            terms: Vec::new(),
                            prompt: Some(format!(
                                "{STYLE} Glossary: LearnedOne, VocabOne, vocabone, VocabTwo."
                            )),
                            context: None,
                        },
                        "Whisper default hint keeps standalone prompt without context jargon"
                    );
                }
                SpeechModel::ParakeetTdt06bV3 => {
                    assert_eq!(
                        got,
                        TranscribeHint {
                            terms: default_terms,
                            prompt: None,
                            context: None,
                        },
                        "Parakeet default hint deduplicates glossary and appends extracted context jargon"
                    );
                }
                SpeechModel::Qwen3Asr17b => {
                    assert_eq!(
                        got,
                        TranscribeHint {
                            terms: default_terms,
                            prompt: None,
                            context: Some("ordinary check yukara StreamRecorder".to_string()),
                        },
                        "Qwen default hint carries deduplicated glossary + extracted jargon + excerpt"
                    );
                }
            }
        }
    }

    #[test]
    fn owned_transcribe_hint_stays_fixed_after_enqueue_on_normal_pause_with_capped_context() {
        let w = World::default();
        w.transcriber.model.set(SpeechModel::Qwen3Asr17b);
        w.lexicon.set(&["ordinary", "check", "run", "the", "with"]);
        w.files
            .write(LEARNED, b"SharedTerm\nLearnedOnly\n")
            .unwrap();
        w.files
            .set_vocabulary(Some("VocabOne\nsharedterm\nVocabTail\n"));
        let p = w.context_ports();
        let mut d = Dictation::recover(&p);
        d.set_ranked_terms(vec![
            ranked("FirstRanked", None),
            ranked("sharedterm", Some("shared term")),
            RankedTerm::UserVocabulary,
            ranked("TailRanked", Some("tail ranked")),
        ]);
        let mut turn_parts = vec![
            "ordinary".to_string(),
            "VocabOne".to_string(),
            "yukara".to_string(),
        ];
        for i in 0..35 {
            turn_parts.push(format!("CtxTerm{i:02}"));
        }
        let long_turn = turn_parts.join(" ");
        d.set_context(vec![
            "  first turn  ".to_string(),
            "   ".to_string(),
            long_turn.clone(),
        ]);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();

        let normal_job = d.pause(&p).unwrap().unwrap();
        // Mutating ranking, glossary files, and turns after Pause must not alter the enqueued hint.
        d.set_context(strings(&["MutatedAfterPause"]));
        d.set_ranked_terms(vec![ranked("MutatedRanked", None)]);
        w.files.set_vocabulary(Some("MutatedFileTerm\n"));
        w.files.write(LEARNED, b"MutatedLearned\n").unwrap();

        let _normal_done = d.complete(w.run_with(&normal_job, &p), &p);
        let normal_hint = w.transcriber.hints.borrow()[0].clone();
        assert_eq!(
            normal_hint,
            TranscribeHint {
                terms: strings(&[
                    "FirstRanked",
                    "sharedterm",
                    "LearnedOnly",
                    "VocabOne",
                    "VocabTail",
                    "TailRanked",
                ]),
                prompt: None,
                context: scriber_core::context::excerpt(
                    &["  first turn  ".to_string(), "   ".to_string(), long_turn],
                    MAX_PROMPT_CHARS,
                ),
            },
            "enqueued Qwen hint stays fixed across later ranking, glossary and turn mutations"
        );
        assert!(
            normal_hint
                .context
                .as_deref()
                .is_some_and(|c| c.chars().count() <= MAX_PROMPT_CHARS),
            "excerpt stays within MAX_PROMPT_CHARS"
        );
    }

    #[test]
    fn owned_transcribe_hint_stays_fixed_across_split_and_retry_enqueues() {
        let w = World::default();
        w.transcriber.model.set(SpeechModel::Qwen3Asr17b);
        w.files
            .write(LEARNED, b"SharedTerm\nLearnedOnly\n")
            .unwrap();
        w.files.set_vocabulary(Some("VocabOne\n"));
        w.files
            .write(SETTINGS, br#"{"silence_split_ms":1500}"#)
            .unwrap();
        let p = w.context_ports();
        let mut d = Dictation::recover(&p);
        d.set_ranked_terms(vec![
            ranked("sharedterm", None),
            ranked("AppOnly", None),
            RankedTerm::UserVocabulary,
        ]);
        d.set_context(strings(&["SplitTurnOnly"]));
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();

        w.recorder.closed.borrow_mut().push_back(captured_speech(1));
        let _split_snap = d.split(&p).unwrap();
        let split_job = w.queue.jobs.borrow_mut().pop().unwrap();
        // Mutate ranking, glossary, and turns after split enqueue.
        d.set_context(strings(&["AfterSplitMutation"]));
        d.set_ranked_terms(vec![
            ranked("AfterSplitApp", None),
            RankedTerm::UserVocabulary,
        ]);
        w.files.set_vocabulary(Some("VocabAfterSplit\n"));

        w.transcriber
            .transcriptions
            .borrow_mut()
            .push_back(Err("transient decode failure".to_string()));
        let _split_failed = d.complete(w.run_with(&split_job, &p), &p);
        assert_eq!(
            w.transcriber.hints.borrow()[0],
            TranscribeHint {
                terms: strings(&["sharedterm", "AppOnly", "LearnedOnly", "VocabOne"]),
                prompt: None,
                context: Some("SplitTurnOnly".to_string()),
            },
            "split freezes ranked terms, live glossary, and turns at split enqueue"
        );

        let last_job = d.done(&p).unwrap().unwrap();
        d.set_context(strings(&["MutatedAfterDone"]));
        let failed_snap = d.complete(w.run_with(&last_job, &p), &p);
        assert_eq!(
            failed_snap.phase,
            Phase::Failed,
            "session failed on split segment"
        );
        assert_eq!(
            w.transcriber.hints.borrow()[1],
            TranscribeHint {
                terms: strings(&[
                    "AfterSplitApp",
                    "SharedTerm",
                    "LearnedOnly",
                    "VocabAfterSplit"
                ]),
                prompt: None,
                context: Some("AfterSplitMutation".to_string()),
            },
            "Done freezes updated ranked terms, live glossary, and turns at Done enqueue"
        );

        d.set_context(strings(&["RetryTurnContext"]));
        d.set_ranked_terms(vec![
            ranked("RetryPhaseApp", None),
            RankedTerm::UserVocabulary,
        ]);
        w.files.set_vocabulary(Some("VocabAtRetry\n"));
        let retry_jobs = d.retry(&p).unwrap();
        assert_eq!(retry_jobs.len(), 1, "one failed segment retried");
        // Mutating everything after Retry enqueue must not change the queued Retry job.
        d.clear_context();
        d.clear_ranked_terms();
        w.files.set_vocabulary(Some("VocabAfterRetry\n"));

        let retried = d.complete(w.run_with(&retry_jobs[0], &p), &p);
        assert_eq!(retried.phase, Phase::Finished, "retry finished session");
        assert_eq!(
            w.transcriber.hints.borrow()[2],
            TranscribeHint {
                terms: strings(&["RetryPhaseApp", "SharedTerm", "LearnedOnly", "VocabAtRetry"]),
                prompt: None,
                context: Some("RetryTurnContext".to_string()),
            },
            "retry freezes ranked terms, live glossary, and turns at Retry enqueue"
        );
    }

    #[test]
    fn managed_loaded_only_and_recovered_vocabulary_order_freeze_owned_hints() {
        let mw = World::default();
        mw.transcriber.model.set(SpeechModel::Qwen3Asr17b);
        mw.files.write(LEARNED, b"shared\nLearnedTail\n").unwrap();
        mw.files.set_vocabulary(Some("FirstVocab\nShared\n"));
        mw.transcriber.loaded.set(true);
        let mp = mw.context_ports();
        let mut md = Dictation::launch_managed_local(&mp)
            .with_vocabulary_order(VocabularyOrder::VocabularyFirst, &mp);
        md.set_ranked_terms(vec![
            ranked("AppPrefix", None),
            RankedTerm::UserVocabulary,
            ranked("shared", None),
        ]);
        md.set_context(strings(&["ManagedCaptureTurn"]));
        md.new_session(&mp).unwrap();
        md.record(&mp).unwrap();
        let managed_job = md.done(&mp).unwrap().unwrap();
        md.set_context(strings(&["MutatedManagedTurn"]));
        md.set_ranked_terms(vec![ranked("MutatedManagedApp", None)]);

        mw.transcriber
            .transcriptions
            .borrow_mut()
            .push_back(Err("managed fail once".to_string()));
        let managed_failed = md.complete(mw.run_with(&managed_job, &mp), &mp);
        assert_eq!(
            managed_failed.phase,
            Phase::Failed,
            "managed failure enters Failed"
        );
        assert_eq!(
            mw.transcriber.loaded_hints.borrow()[0],
            TranscribeHint {
                terms: strings(&["AppPrefix", "FirstVocab", "Shared", "LearnedTail"]),
                prompt: None,
                context: Some("ManagedCaptureTurn".to_string()),
            },
            "managed transcribe_loaded freezes VocabularyFirst ranked hint at Done enqueue"
        );

        md.set_context(strings(&["ManagedRetryTurn"]));
        let managed_retry_jobs = md.retry(&mp).unwrap();
        md.clear_context();
        md.clear_ranked_terms();
        mw.transcriber
            .transcriptions
            .borrow_mut()
            .push_back(Ok(Transcription::Untimed(
                "  managed retry ok  ".to_string(),
            )));
        let managed_finished = md.complete(mw.run_with(&managed_retry_jobs[0], &mp), &mp);
        assert_eq!(
            managed_finished.phase,
            Phase::Finished,
            "managed retry succeeds"
        );
        assert_eq!(
            managed_finished.text, "managed retry ok",
            "managed retry returns untimed text"
        );
        assert_eq!(
            mw.transcriber.loaded_hints.borrow()[1],
            TranscribeHint {
                terms: strings(&["MutatedManagedApp"]),
                prompt: None,
                context: Some("ManagedRetryTurn".to_string()),
            },
            "managed retry freezes ranked hint at Retry enqueue"
        );

        let rw = World::default();
        rw.transcriber.model.set(SpeechModel::ParakeetTdt06bV3);
        rw.files.write(LEARNED, b"shared\nLearnedOnly\n").unwrap();
        rw.files.set_vocabulary(Some("VocabFirst\nShared\n"));
        rw.files.put_segment(0, encode_wav(&speech(16_000)));
        let rp = rw.ports();
        let mut rd =
            Dictation::recover(&rp).with_vocabulary_order(VocabularyOrder::VocabularyFirst, &rp);
        let rjobs = rd.retry(&rp).unwrap();
        let _rdone = rd.complete(rw.run(&rjobs[0]), &rp);
        assert_eq!(
            rw.transcriber.hints.borrow()[0],
            TranscribeHint {
                terms: strings(&["VocabFirst", "Shared", "LearnedOnly"]),
                prompt: None,
                context: None,
            },
            "with_vocabulary_order rebuilds recovered default glossary for Parakeet Retry hint"
        );
    }

    fn captured_with_trailing_silence() -> Captured {
        let mut samples = speech(16_000);
        samples.extend(vec![0.0; 176_000]);
        Captured::new(samples, 1, 16_000)
    }

    #[test]
    fn job_run_filters_timed_and_untimed_results_on_trimmed_audio_and_skips_silence() {
        let sw = World::default();
        let sp = sw.ports();
        sw.recorder
            .captures
            .borrow_mut()
            .push_back(Ok(Captured::new(vec![0.0; 16_000], 1, 16_000)));
        let mut sd = Dictation::default();
        sd.new_session(&sp).unwrap();
        sd.record(&sp).unwrap();
        let silent_job = sd.done(&sp).unwrap().unwrap();
        let silent_snap = sd.complete(sw.run(&silent_job), &sp);
        assert_eq!(
            silent_snap.phase,
            Phase::Finished,
            "silent segment finishes"
        );
        assert_eq!(
            silent_snap.notice.as_deref(),
            Some(NOTHING_HEARD),
            "silent segment reports nothing heard"
        );
        assert!(
            sw.transcriber.calls.borrow().is_empty(),
            "silent segment makes zero transcriber calls"
        );

        let tw = World::default();
        let tp = tw.ports();
        tw.recorder
            .captures
            .borrow_mut()
            .push_back(Ok(captured_with_trailing_silence()));
        tw.transcriber
            .transcriptions
            .borrow_mut()
            .push_back(Ok(Transcription::Timed(vec![
                Phrase {
                    text: " Hello timed.".to_string(),
                    start: 0,
                    end: 16_000,
                },
                Phrase {
                    text: " Thank you.".to_string(),
                    start: 16_000,
                    end: 24_000,
                },
            ])));
        let mut td = Dictation::default();
        td.new_session(&tp).unwrap();
        td.record(&tp).unwrap();
        let timed_job = td.done(&tp).unwrap().unwrap();
        let timed_done = td.complete(tw.run(&timed_job), &tp);
        assert_eq!(timed_done.phase, Phase::Finished, "timed finished");
        assert_eq!(
            tw.transcriber.calls.borrow()[0].0,
            24_000,
            "timed received trimmed audio"
        );
        assert_eq!(
            timed_done.text, "Hello timed.",
            "timed kept_transcription drops trailing silent phrase"
        );

        let uw = World::default();
        let up = uw.ports();
        uw.recorder
            .captures
            .borrow_mut()
            .push_back(Ok(captured_with_trailing_silence()));
        uw.transcriber
            .transcriptions
            .borrow_mut()
            .push_back(Ok(Transcription::Untimed(" Thank you. ".to_string())));
        let mut ud = Dictation::default();
        ud.new_session(&up).unwrap();
        ud.record(&up).unwrap();
        let untimed_job = ud.done(&up).unwrap().unwrap();
        let dropped_snap = ud.complete(uw.run(&untimed_job), &up);
        assert_eq!(
            uw.transcriber.calls.borrow()[0].0,
            24_000,
            "untimed received trimmed audio"
        );
        assert_eq!(
            dropped_snap.text, "",
            "untimed short hallucination judged on trimmed sample count is dropped"
        );
        assert_eq!(
            dropped_snap.notice.as_deref(),
            Some(NOTHING_HEARD),
            "dropped untimed output reports nothing heard"
        );
    }

    #[test]
    fn job_run_filters_failed_then_successful_retry_for_timed_and_untimed() {
        for (label, retry_outcome, expected) in [
            (
                "untimed",
                Transcription::Untimed("  Retained untimed text.  ".to_string()),
                "Retained untimed text.",
            ),
            (
                "timed",
                Transcription::Timed(vec![
                    Phrase {
                        text: " Retained timed text.".to_string(),
                        start: 0,
                        end: 16_000,
                    },
                    Phrase {
                        text: " Okay.".to_string(),
                        start: 16_000,
                        end: 24_000,
                    },
                ]),
                "Retained timed text.",
            ),
        ] {
            let rw = World::default();
            let rp = rw.ports();
            rw.recorder
                .captures
                .borrow_mut()
                .push_back(Ok(captured_with_trailing_silence()));
            rw.transcriber
                .transcriptions
                .borrow_mut()
                .push_back(Err("first decode failed".to_string()));
            rw.transcriber
                .transcriptions
                .borrow_mut()
                .push_back(Ok(retry_outcome));
            let mut rd = Dictation::default();
            rd.new_session(&rp).unwrap();
            rd.record(&rp).unwrap();
            let job = rd.done(&rp).unwrap().unwrap();
            let failed = rd.complete(rw.run(&job), &rp);
            assert_eq!(failed.phase, Phase::Failed, "{label}: first attempt fails");
            let retry_jobs = rd.retry(&rp).unwrap();
            assert_eq!(retry_jobs.len(), 1, "{label}: one retry job");
            let finished = rd.complete(rw.run(&retry_jobs[0]), &rp);
            assert_eq!(
                finished.phase,
                Phase::Finished,
                "{label}: retry finishes session"
            );
            assert_eq!(
                rw.transcriber.calls.borrow()[1].0,
                24_000,
                "{label}: retry also filters on trimmed audio"
            );
            assert_eq!(
                finished.text, expected,
                "{label}: retry filters typed result through kept_transcription"
            );
        }
    }

    #[test]
    fn requested_and_effective_model_identities_are_revisioned_and_survive_session_and_jobs() {
        let w = World::default();
        w.files
            .write(
                "settings.json",
                br#"{"speech_model":"parakeet-tdt-0.6b-v3"}"#,
            )
            .unwrap();
        w.transcriber.model.set(SpeechModel::Qwen3Asr17b);
        let p = w.ports();

        // All four launch combinations initialize requested_model from disk
        // and report active_model independently.
        let src = SpeechModel::WhisperLargeV3Turbo.source();
        for (label, d) in [
            ("eager_local", Dictation::launch_local(&p)),
            ("eager_download", Dictation::launch_from(src.clone(), &p)),
            ("managed_local", Dictation::launch_managed_local(&p)),
            ("managed_download", Dictation::launch_managed_from(src, &p)),
        ] {
            let s = d.snapshot(&p);
            assert_eq!(
                (s.requested_model, s.effective_model),
                (
                    Some(SpeechModel::ParakeetTdt06bV3),
                    SpeechModel::Qwen3Asr17b
                ),
                "{label}: initialized requested_model and port effective_model"
            );
        }

        // Changing settings.json directly does not alter the revisioned snapshot
        // until set_requested_model commits it.
        let mut d = Dictation::launch_local(&p);
        let before = d.snapshot(&p);
        w.files
            .write("settings.json", br#"{"speech_model":"qwen3-asr-1.7b"}"#)
            .unwrap();
        assert_eq!(
            d.snapshot(&p),
            before,
            "snapshot uses revisioned requested_model rather than re-reading disk"
        );

        // Unchanged requested_model returns None and leaves revision unchanged.
        assert_eq!(
            d.set_requested_model(Some(SpeechModel::ParakeetTdt06bV3), &p),
            None,
            "unchanged preference returns None"
        );
        assert_eq!(
            d.snapshot(&p).revision,
            before.revision,
            "unchanged preference keeps revision"
        );

        // Changed requested_model advances revision by 1 and survives New,
        // recording, transcribing, job completion, and Discard.
        let updated = d
            .set_requested_model(Some(SpeechModel::Qwen3Asr17b), &p)
            .expect("changed preference returns snapshot");
        assert_eq!(
            (
                updated.revision,
                updated.requested_model,
                updated.effective_model
            ),
            (
                before.revision + 1,
                Some(SpeechModel::Qwen3Asr17b),
                SpeechModel::Qwen3Asr17b
            ),
            "changed preference bumps revision"
        );

        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.done(&p).unwrap().unwrap();
        let transcribing = d.snapshot(&p);
        let mid_update = d
            .set_requested_model(None, &p)
            .expect("changing to Automatic while transcribing returns snapshot");
        assert_eq!(
            (
                mid_update.revision,
                mid_update.phase,
                mid_update.requested_model,
                mid_update.effective_model
            ),
            (
                transcribing.revision + 1,
                Phase::Transcribing,
                None,
                SpeechModel::Qwen3Asr17b
            ),
            "preference change during transcribing stays in phase and bumps revision"
        );
        let finished = d.complete(w.run(&job), &p);
        assert_eq!(
            (
                finished.phase,
                finished.requested_model,
                finished.effective_model
            ),
            (Phase::Finished, None, SpeechModel::Qwen3Asr17b),
            "job completion preserves updated requested_model"
        );
        d.discard(&p).unwrap();
        assert_eq!(
            d.snapshot(&p).requested_model,
            None,
            "discard keeps requested_model"
        );
    }

    const DECIMAL_SPOKEN: &str = "Use two point one one terabytes on zero point twenty point zero.";
    const DECIMAL_NORM: &str = "Use 2.11 terabytes on 0.20.0.";

    #[test]
    fn decimals_are_normalized_with_cleanup_off_and_archive_raw() {
        let w = World::default();
        let (_, s) = heard_with(&w, &w.library_ports(), DECIMAL_SPOKEN);
        assert_eq!(s.text, DECIMAL_NORM, "snapshot text");
        assert_eq!(
            s.raw_text.as_deref(),
            Some(DECIMAL_SPOKEN),
            "snapshot raw_text preserves Whisper output"
        );
        assert_eq!(*w.clipboard.writes.borrow(), [DECIMAL_NORM], "clipboard");
        assert_eq!(
            w.files.read(TRANSCRIPT).unwrap(),
            DECIMAL_NORM.as_bytes(),
            "kept for a relaunch"
        );
        assert_eq!(
            entry_file(&w, "transcript.txt").as_deref(),
            Some(DECIMAL_NORM),
            "entry transcript"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(DECIMAL_SPOKEN),
            "entry raw transcript"
        );
        assert_eq!(entry_json(&w).get("cleanup"), Some(&json!("off")), "label");
    }

    #[test]
    fn unchanged_finish_without_cleanup_leaves_raw_file_absent() {
        let w = World::default();
        let plain = "No decimals or shortcuts here.";
        let (_, s) = heard_with(&w, &w.library_ports(), plain);
        assert_eq!(s.text, plain, "text unchanged");
        assert_eq!(s.raw_text.as_deref(), Some(plain), "snapshot raw_text set");
        assert_eq!(
            entry_file(&w, "transcript.txt").as_deref(),
            Some(plain),
            "entry transcript"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt"),
            None,
            "no raw file when nothing changed"
        );
    }

    #[test]
    fn decimals_are_normalized_after_an_unchanged_cleanup_reply() {
        let w = World::default();
        let (mut d, job) = to_cleanup(&w, DECIMAL_SPOKEN);
        let s = cleaned(&w, &mut d, &job, Ok(DECIMAL_SPOKEN));
        assert_eq!(s.text, DECIMAL_NORM, "text");
        assert_eq!(
            s.raw_text.as_deref(),
            Some(DECIMAL_SPOKEN),
            "snapshot raw_text"
        );
        assert_eq!(*w.clipboard.writes.borrow(), [DECIMAL_NORM], "clipboard");
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("unchanged")),
            "label"
        );
        assert_eq!(
            entry_file(&w, "transcript.txt").as_deref(),
            Some(DECIMAL_NORM),
            "entry transcript"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(DECIMAL_SPOKEN),
            "entry raw transcript"
        );
    }

    #[test]
    fn decimals_are_normalized_after_accepted_cleanup_and_raw_keeps_whisper_text() {
        let w = World::default();
        w.files.set_vocabulary(Some("Claude\n"));
        let raw = "Ask Claud for two point one one terabytes.";
        let reply = "Ask Claude for two point one one terabytes.";
        let want = "Ask Claude for 2.11 terabytes.";
        let (mut d, job) = to_cleanup(&w, raw);
        let s = cleaned(&w, &mut d, &job, Ok(reply));
        assert_eq!(s.text, want, "cleaned and normalized text");
        assert_eq!(
            s.raw_text.as_deref(),
            Some(raw),
            "snapshot raw_text keeps Whisper original, not cleanup reply"
        );
        assert_eq!(*w.clipboard.writes.borrow(), [want], "clipboard");
        assert_eq!(
            entry_file(&w, "transcript.txt").as_deref(),
            Some(want),
            "entry transcript"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(raw),
            "entry raw transcript keeps Whisper original"
        );
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("cleaned")),
            "label"
        );
        assert!(
            w.cleaner.calls.borrow()[0]
                .1
                .contains("two point one one terabytes"),
            "cleanup request receives pre-normalized Whisper text"
        );
    }

    #[test]
    fn decimals_are_normalized_after_a_rejected_cleanup_reply() {
        let w = World::default();
        let (mut d, job) = to_cleanup(&w, DECIMAL_SPOKEN);
        let reply = format!("Here is the text: {DECIMAL_SPOKEN}");
        let s = cleaned(&w, &mut d, &job, Ok(&reply));
        assert_eq!(s.text, DECIMAL_NORM, "text");
        assert_eq!(
            s.raw_text.as_deref(),
            Some(DECIMAL_SPOKEN),
            "snapshot raw_text"
        );
        assert_eq!(*w.clipboard.writes.borrow(), [DECIMAL_NORM], "clipboard");
        assert_eq!(
            entry_file(&w, "cleanup.reply.txt").as_deref(),
            Some(reply.as_str()),
            "reply preserved"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(DECIMAL_SPOKEN),
            "raw preserved"
        );
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("rejected-new-words")),
            "label"
        );
    }

    #[test]
    fn decimals_are_normalized_after_a_failed_cleanup_model() {
        let w = World::default();
        let (mut d, job) = to_cleanup(&w, DECIMAL_SPOKEN);
        let s = cleaned(&w, &mut d, &job, Err("down"));
        assert_eq!(s.text, DECIMAL_NORM, "text");
        assert_eq!(
            s.raw_text.as_deref(),
            Some(DECIMAL_SPOKEN),
            "snapshot raw_text"
        );
        assert_eq!(*w.clipboard.writes.borrow(), [DECIMAL_NORM], "clipboard");
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("failed")),
            "label"
        );
        assert_eq!(
            entry_json(&w).get("cleanup_error"),
            Some(&json!("down")),
            "error preserved"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(DECIMAL_SPOKEN),
            "raw preserved"
        );
    }

    #[test]
    fn decimals_are_normalized_when_the_queue_refuses_the_cleanup() {
        let w = World::default();
        cleanup_on(&w);
        let p = w.library_cleaner_ports();
        let mut d = idle(&w);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(DECIMAL_SPOKEN.to_string()));
        w.queue.fail.set(true);
        let s = d.complete(w.run(&job), &p);
        assert_eq!(s.text, DECIMAL_NORM, "text");
        assert_eq!(
            s.raw_text.as_deref(),
            Some(DECIMAL_SPOKEN),
            "snapshot raw_text"
        );
        assert_eq!(*w.clipboard.writes.borrow(), [DECIMAL_NORM], "clipboard");
        assert_eq!(
            entry_json(&w).get("cleanup"),
            Some(&json!("failed")),
            "label"
        );
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(DECIMAL_SPOKEN),
            "raw preserved"
        );
    }

    #[test]
    fn decimals_are_normalized_on_a_retried_session() {
        let w = World::default();
        let p = w.library_ports();
        let mut d = idle(&w);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let seg = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Err("model exploded".to_string()));
        assert_eq!(d.complete(w.run(&seg), &p).phase, Phase::Failed, "failed");
        let retry = d.retry(&p).unwrap();
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(DECIMAL_SPOKEN.to_string()));
        let s = d.complete(w.run(retry.first().unwrap()), &p);
        assert_eq!(s.text, DECIMAL_NORM, "retried text normalized");
        assert_eq!(
            s.raw_text.as_deref(),
            Some(DECIMAL_SPOKEN),
            "snapshot raw_text"
        );
        assert_eq!(*w.clipboard.writes.borrow(), [DECIMAL_NORM], "clipboard");
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(DECIMAL_SPOKEN),
            "raw preserved"
        );
    }

    #[test]
    fn decimals_normalize_before_shortcuts_and_learned_spellings_and_copy_stays_verbatim() {
        let w = World::default();
        // If learned-spelling enforcement ran before decimal normalization,
        // "two point five" would become "TwoPointFive" and stay unnormalized.
        w.files
            .write(LEARNED, b"TwoPointFive\ntightbeam\n")
            .unwrap();
        let p = w.library_ports();
        let raw = "Press command-k to open tight beam two point five.";
        let want = "Press ⌘K to open tightbeam 2.5.";
        let (mut d, s) = heard_with(&w, &p, raw);
        assert_eq!(s.text, want, "decimals -> shortcuts -> learned order");
        assert_eq!(s.raw_text.as_deref(), Some(raw), "snapshot raw_text");
        assert_eq!(*w.clipboard.writes.borrow(), [want], "clipboard");
        assert_eq!(
            entry_file(&w, "transcript.raw.txt").as_deref(),
            Some(raw),
            "entry raw"
        );
        d.copy("two point five", &p).unwrap();
        let after_copy = d.snapshot(&p);
        assert_eq!(after_copy.text, "two point five", "copy never normalizes");
        assert_eq!(
            after_copy.raw_text.as_deref(),
            Some(raw),
            "raw_text survives copy"
        );
        assert_eq!(
            w.clipboard.writes.borrow().last().map(String::as_str),
            Some("two point five"),
            "clipboard gets verbatim copy"
        );
    }
}
