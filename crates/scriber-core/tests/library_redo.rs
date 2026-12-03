//! Transcript tools for saved recordings: editing an entry's transcript
//! (and learning from it), cleaning it up and transcribing it again as
//! background jobs, and the word-level changes from Whisper's text.

#[expect(dead_code, reason = "these tests need only some of the helpers")]
mod common;

#[cfg(test)]
mod tests {
    use scriber_core::audio::encode_wav;
    use scriber_core::dictation::{
        CLEANED_AGAIN, CLEANING_AGAIN, CLEANUP_UNCHANGED, Dictation, DictationError, Job, NO_EDIT,
        NO_SPEECH_AGAIN, SAVED, SESSION, TRANSCRIBED_AGAIN, TRANSCRIBING_AGAIN, clean_failed,
        cleanup_not_used, save_failed, transcribe_failed, with_learned,
    };
    use scriber_core::diff::diff;
    use scriber_core::library::{entry_path, list};
    use scriber_core::model::{
        Action, Change, ChangeKind, Changes, EntryState, EntryStatus, Phase, Snapshot,
    };
    use scriber_core::ports::{Files as _, Phrase, Ports};
    use scriber_core::settings;
    use scriber_core::store::{LEARNED, LEARNING_LOG};
    use serde_json::{Value, json};

    use crate::common::{World, speech};

    const A: &str = "20261026-090000";
    const B: &str = "20261026-100000";
    const RAW: &str = "transcript.raw.txt";

    fn put(w: &World, path: &str, bytes: &[u8]) {
        w.files.write(path, bytes).unwrap();
    }

    fn file(w: &World, id: &str, name: &str) -> Option<String> {
        w.files
            .files
            .borrow()
            .get(&entry_path(id, name))
            .map(|b| String::from_utf8(b.clone()).unwrap())
    }

    fn entry_json(w: &World, id: &str) -> Value {
        serde_json::from_str(&file(w, id, "entry.json").unwrap()).unwrap()
    }

    /// Entry `id`, titled at 09:00 or 10:00, with `transcript`, an excerpt
    /// summary and a second of speech as audio.wav.
    fn put_entry(w: &World, id: &str, transcript: &str) {
        let title = if id == A {
            "2026-10-26 09:00:00"
        } else {
            "2026-10-26 10:00:00"
        };
        let json = json!({"id": id, "title": title, "summary": "an excerpt", "summary_source": "excerpt", "cleanup": "failed", "cleanup_error": "timed out", "duration_ms": 1000});
        put(
            w,
            &entry_path(id, "entry.json"),
            json.to_string().as_bytes(),
        );
        put(w, &entry_path(id, "transcript.txt"), transcript.as_bytes());
        put(
            w,
            &entry_path(id, "audio.wav"),
            &encode_wav(&speech(16_000)),
        );
    }

    fn edit(id: &str, text: &str) -> String {
        json!({"id": id, "text": text}).to_string()
    }

    fn status(id: &str, state: EntryState, text: &str) -> Option<EntryStatus> {
        [EntryStatus {
            id: id.to_string(),
            state,
            text: text.to_string(),
        }]
        .into_iter()
        .next()
    }

    fn learned(w: &World) -> Option<String> {
        w.files
            .files
            .borrow()
            .get(LEARNED)
            .map(|b| String::from_utf8(b.clone()).unwrap())
    }

    fn log_lines(w: &World) -> Vec<Value> {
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

    fn partials(w: &World) -> Vec<String> {
        w.files
            .files
            .borrow()
            .keys()
            .filter(|k| k.ends_with(".partial"))
            .cloned()
            .collect()
    }

    fn set_cleanup(w: &World, on: bool) {
        let mut s = settings::load(&w.files);
        s.cleanup = on;
        settings::save(&w.files, &s).unwrap();
    }

    /// The last job queued, taken off the queue.
    fn queued(w: &World) -> Job {
        w.queue.jobs.borrow_mut().pop().expect("a job was queued")
    }

    /// Runs `job` against `p` and hands its outcome back.
    fn land(w: &World, d: &mut Dictation, job: &Job, p: &Ports<'_>) -> Snapshot {
        let outcome = w.run_with(job, p);
        d.complete(outcome, p)
    }

    /// A finished session (library on) whose transcript is "segment 0".
    fn finished(w: &World, p: &Ports<'_>) -> Dictation {
        let mut d = Dictation::recover(p);
        d.new_session(p).unwrap();
        d.record(p).unwrap();
        let job = d.pause(p).unwrap().unwrap();
        assert!(d.done(p).unwrap().is_none(), "paused");
        let s = land(w, &mut d, &job, p);
        assert_eq!(s.phase, Phase::Finished, "finished");
        d
    }

    // ---- editing ------------------------------------------------------------

    #[test]
    fn an_edit_is_saved_atomically_keeping_the_text_before_it() {
        let w = World::default();
        put_entry(&w, A, "check the bored now");
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        let before = d.snapshot(&p);
        let s = d
            .apply(Action::EditEntry, &edit(A, "check the board now"), &p)
            .unwrap();
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("check the board now"),
            "the edit"
        );
        assert_eq!(
            file(&w, A, RAW).as_deref(),
            Some("check the bored now"),
            "the text before the edit is kept first"
        );
        assert!(
            partials(&w).is_empty(),
            "written through partials and renamed"
        );
        assert_eq!(
            s.library_revision,
            before.library_revision + 1,
            "listed again"
        );
        assert_eq!(
            s.revision,
            before.revision + 2,
            "the library and the action"
        );
        assert_eq!(s.entry_status, status(A, EntryState::Done, SAVED), "status");
        let entry = entry_json(&w, A);
        assert_eq!(
            entry["summary"], "check the board now",
            "an excerpt follows the edit"
        );
        assert_eq!(entry["cleanup"], "failed", "the cleanup outcome stays");
        assert_eq!(entry["cleanup_error"], "timed out", "and its error");
        assert!(list(&w.files)[0].raw, "it now keeps raw text");
        assert_eq!(s.phase, Phase::Idle, "the session is untouched");
        assert_eq!(SAVED, "Saved.", "pinned");
    }

    #[test]
    fn a_second_edit_keeps_the_first_raw_text() {
        let w = World::default();
        put_entry(&w, A, "the cleaned text");
        put(&w, &entry_path(A, RAW), b"whisper heard this");
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d
            .apply(Action::EditEntry, &edit(A, "the edited text"), &p)
            .unwrap();
        assert_eq!(
            file(&w, A, RAW).as_deref(),
            Some("whisper heard this"),
            "Whisper's text is never replaced by an edit"
        );
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("the edited text"),
            "saved"
        );
    }

    #[test]
    fn an_edit_that_changes_nothing_writes_nothing() {
        let w = World::default();
        put_entry(&w, A, "the same words");
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        let before = d.snapshot(&p);
        let s = d
            .apply(Action::EditEntry, &edit(A, "the same words"), &p)
            .unwrap();
        assert_eq!(file(&w, A, RAW), None, "no raw text written");
        assert_eq!(
            s.library_revision, before.library_revision,
            "nothing to list"
        );
        assert_eq!(s.entry_status, status(A, EntryState::Done, NO_EDIT), "said");
        assert_eq!(NO_EDIT, "No changes to save.", "pinned");
    }

    #[test]
    fn a_model_summary_or_a_name_survives_an_edit() {
        for source in ["ollama", "user"] {
            let w = World::default();
            put_entry(&w, A, "before");
            let json = json!({"id": A, "title": "2026-10-26 09:00:00", "summary": "Kept.", "summary_source": source});
            put(
                &w,
                &entry_path(A, "entry.json"),
                json.to_string().as_bytes(),
            );
            let p = w.library_ports();
            let mut d = Dictation::recover(&p);
            let _: Snapshot = d.apply(Action::EditEntry, &edit(A, "after"), &p).unwrap();
            assert_eq!(entry_json(&w, A)["summary"], "Kept.", "{source}");
        }
    }

    #[test]
    fn an_edit_learns_like_copy_without_touching_the_session() {
        let w = World::default();
        put_entry(&w, A, "check the tight beam board");
        let p = w.library_ports();
        let mut d = finished(&w, &p);
        let s = d
            .apply(Action::EditEntry, &edit(A, "check the tightbeam board"), &p)
            .unwrap();
        assert_eq!(learned(&w).as_deref(), Some("tightbeam\n"), "learned.txt");
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Done, "Saved. Learned: tightbeam."),
            "said in the entry's status"
        );
        assert!(
            s.learned.is_empty(),
            "the session's learned terms are its own"
        );
        let undo = d.apply(Action::UndoLearn, "", &p).unwrap();
        assert_eq!(undo.phase, Phase::Finished, "still finished");
        assert_eq!(
            learned(&w).as_deref(),
            Some("tightbeam\n"),
            "the session's Undo does not undo an entry's learning"
        );
        let line = log_lines(&w).pop().unwrap();
        assert_eq!(
            line["started"], "2026-10-26 09:00:00",
            "logged under the entry's title"
        );
        assert_eq!(line["outcome"], "saved", "saved");
        assert_eq!(line["added"], json!(["tightbeam"]), "added");
        assert_eq!(
            with_learned("Saved.", &["A".to_string(), "B".to_string()]),
            "Saved. Learned: A, B.",
            "the sentence"
        );
    }

    #[test]
    fn a_rewritten_entry_learns_nothing() {
        let w = World::default();
        put_entry(&w, A, "a alpha b bravo c charlie d delta e echo f foxtrot");
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        let s = d
            .apply(
                Action::EditEntry,
                &edit(A, "a Alpha b Bravo c Charlie d Delta e Echo f Foxtrot"),
                &p,
            )
            .unwrap();
        assert_eq!(learned(&w), None, "more than five runs is a rewrite");
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Done, SAVED),
            "nothing learned"
        );
        assert_eq!(log_lines(&w).pop().unwrap()["outcome"], "capped", "logged");
    }

    #[test]
    fn the_lexicon_vetoes_an_ordinary_word_from_an_edit() {
        let w = World::default();
        w.lexicon.set(&["board"]);
        put_entry(&w, A, "check the boardd now");
        let p = w.library_ports().with_lexicon(&w.lexicon);
        let mut d = Dictation::recover(&p);
        let s = d
            .apply(Action::EditEntry, &edit(A, "check the board now"), &p)
            .unwrap();
        assert_eq!(learned(&w), None, "an ordinary word is not learned");
        assert_eq!(s.entry_status, status(A, EntryState::Done, SAVED), "saved");
        let plain = World::default();
        put_entry(&plain, A, "check the boardd now");
        let plain_ports = plain.library_ports();
        let mut plain_d = Dictation::recover(&plain_ports);
        let _: Snapshot = plain_d
            .apply(
                Action::EditEntry,
                &edit(A, "check the board now"),
                &plain_ports,
            )
            .unwrap();
        assert_eq!(
            learned(&plain).as_deref(),
            Some("board\n"),
            "without a lexicon it is"
        );
    }

    #[test]
    fn an_edit_is_refused_touching_nothing() {
        let w = World::default();
        put_entry(&w, A, "words");
        put_entry(&w, B, "other words");
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        let before = d.snapshot(&p);
        let refuse = |session: &mut Dictation, ports: &Ports<'_>, text: &str| {
            session.apply(Action::EditEntry, text, ports).unwrap_err()
        };
        assert_eq!(
            refuse(&mut d, &p, "not json"),
            DictationError::BadRequest(Action::EditEntry),
            "bad request"
        );
        assert_eq!(
            refuse(&mut d, &p, &edit("20261026-120000", "x")),
            DictationError::NotInLibrary,
            "no such entry"
        );
        assert_eq!(
            refuse(&mut d, &w.ports(), &edit(A, "x")),
            DictationError::NotInLibrary,
            "the library is off"
        );
        assert_eq!(d.snapshot(&p), before, "nothing changed");
        let _working = d.apply(Action::CleanEntry, A, &p).unwrap();
        assert_eq!(
            refuse(&mut d, &p, &edit(A, "x")),
            DictationError::EntryBusy,
            "a redo runs on it"
        );
        assert_eq!(
            DictationError::EntryBusy.to_string(),
            "A recording is already being redone. Try again once it is finished.",
            "sentence"
        );
        let s = d.apply(Action::EditEntry, &edit(B, "edited"), &p).unwrap();
        assert_eq!(
            s.entry_status,
            status(B, EntryState::Done, SAVED),
            "another entry can be edited"
        );
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("words"),
            "untouched"
        );
    }

    #[test]
    fn a_failed_write_saves_nothing() {
        for suffix in ["transcript.raw.txt.partial", "transcript.txt.partial"] {
            let w = World::default();
            put_entry(&w, A, "before");
            *w.files.fail_write_suffix.borrow_mut() = Some(suffix.to_string());
            let p = w.library_ports();
            let mut d = Dictation::recover(&p);
            let before = d.snapshot(&p);
            let e = d
                .apply(Action::EditEntry, &edit(A, "after"), &p)
                .unwrap_err();
            assert_eq!(
                e.to_string(),
                "Could not save the transcript: disk full",
                "{suffix}"
            );
            assert_eq!(
                file(&w, A, "transcript.txt").as_deref(),
                Some("before"),
                "{suffix}: kept"
            );
            assert_eq!(d.snapshot(&p), before, "{suffix}: nothing changed");
        }
        let w = World::default();
        put_entry(&w, A, "before");
        w.files.fail_rename.set(true);
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        let refused = d
            .apply(Action::EditEntry, &edit(A, "after"), &p)
            .unwrap_err();
        assert_eq!(
            refused,
            DictationError::EditSave(scriber_core::ports::PortError(
                "read-only volume".to_string()
            )),
            "a rename that fails"
        );
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("before"),
            "kept"
        );
    }

    // ---- cleaning up again --------------------------------------------------

    #[test]
    fn cleaning_up_again_runs_from_whispers_text_as_a_job() {
        let w = World::default();
        w.files.set_vocabulary(Some("Talos\n"));
        put_entry(&w, A, "an edited transcript");
        put(&w, &entry_path(A, RAW), b"check the talus board");
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        let mut s = d.apply(Action::CleanEntry, A, &p).unwrap();
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Working, CLEANING_AGAIN),
            "working"
        );
        let job = queued(&w);
        assert!(!job.uses_speech_model(), "the cleanup does not use Whisper");
        w.cleaner
            .answers
            .borrow_mut()
            .push_back(Ok("check the Talos board".to_string()));
        let before = d.snapshot(&p);
        s = land(&w, &mut d, &job, &p);
        let (_, request) = w.cleaner.calls.borrow()[0].clone();
        assert_eq!(
            request, "Glossary:\nTalos\n\nTranscript:\ncheck the talus board",
            "from Whisper's text, with the current glossary"
        );
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("check the Talos board"),
            "the cleaned text replaces the transcript"
        );
        assert_eq!(
            file(&w, A, RAW).as_deref(),
            Some("check the talus board"),
            "Whisper's text stays"
        );
        let entry = entry_json(&w, A);
        assert_eq!(entry["cleanup"], "cleaned", "the outcome");
        assert_eq!(entry.get("cleanup_error"), None, "the old error goes");
        assert_eq!(
            entry["summary"], "check the Talos board",
            "the excerpt follows"
        );
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Done, CLEANED_AGAIN),
            "done"
        );
        assert_eq!(
            s.library_revision,
            before.library_revision + 1,
            "listed again"
        );
        assert_eq!(
            s.revision,
            before.revision + 2,
            "the outcome and the library"
        );
        assert_eq!(s.phase, Phase::Idle, "the session is untouched");
    }

    #[test]
    fn cleaning_up_again_from_the_transcript_keeps_it_as_raw_first() {
        let w = World::default();
        put_entry(&w, A, "press command k");
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::CleanEntry, A, &p).unwrap();
        let job = queued(&w);
        let s = land(&w, &mut d, &job, &p);
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("press ⌘K"),
            "the shortcut glyphs apply, as at finish"
        );
        assert_eq!(
            file(&w, A, RAW).as_deref(),
            Some("press command k"),
            "kept as raw"
        );
        assert_eq!(
            entry_json(&w, A)["cleanup"],
            "unchanged",
            "the model changed nothing"
        );
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Done, CLEANED_AGAIN),
            "done"
        );
    }

    #[test]
    fn a_cleanup_that_changes_nothing_writes_nothing() {
        let w = World::default();
        put_entry(&w, A, "already clean");
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::CleanEntry, A, &p).unwrap();
        let job = queued(&w);
        let before = d.snapshot(&p);
        let s = land(&w, &mut d, &job, &p);
        assert_eq!(file(&w, A, RAW), None, "nothing written");
        assert_eq!(
            entry_json(&w, A)["cleanup"],
            "failed",
            "entry.json untouched"
        );
        assert_eq!(
            s.library_revision, before.library_revision,
            "nothing to list"
        );
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Done, CLEANUP_UNCHANGED),
            "said"
        );
        assert_eq!(CLEANUP_UNCHANGED, "Cleanup changed nothing.", "pinned");
    }

    #[test]
    fn a_cleanup_redo_learns_its_terms_and_enforces_them() {
        let w = World::default();
        let raw = "I want a iju on the board, spelled A-I-J-U.";
        put_entry(&w, A, raw);
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::CleanEntry, A, &p).unwrap();
        let job = queued(&w);
        w.cleaner.answers.borrow_mut().push_back(Ok(
            r#"{"replacements":[],"learned":["Aiju"],"transcript":"I want a iju on the board, spelled A-I-J-U."}"#.to_string(),
        ));
        let s = land(&w, &mut d, &job, &p);
        assert_eq!(learned(&w).as_deref(), Some("Aiju\n"), "learned");
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("I want Aiju on the board, spelled A-I-J-U."),
            "enforced"
        );
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Done, "Cleaned up again. Learned: Aiju."),
            "said"
        );
        assert!(s.learned.is_empty(), "not the session's");
        assert_eq!(
            log_lines(&w).pop().unwrap()["started"],
            "2026-10-26 09:00:00",
            "logged"
        );
    }

    #[test]
    fn a_cleanup_redo_that_is_not_used_changes_nothing() {
        let w = World::default();
        put_entry(&w, A, "check the board and then let me know");
        let p = w.library_cleaner_ports();
        for (answer, why) in [
            (Ok(String::new()), "rejected-empty"),
            (Err("connection refused".to_string()), "connection refused"),
        ] {
            let mut d = Dictation::recover(&p);
            let _: Snapshot = d.apply(Action::CleanEntry, A, &p).unwrap();
            let job = queued(&w);
            w.cleaner.answers.borrow_mut().push_back(answer);
            let before = d.snapshot(&p);
            let s = land(&w, &mut d, &job, &p);
            assert_eq!(
                s.entry_status,
                status(A, EntryState::Failed, &clean_failed(why)),
                "{why}"
            );
            assert_eq!(file(&w, A, RAW), None, "{why}: nothing written");
            assert_eq!(
                s.library_revision, before.library_revision,
                "{why}: not listed again"
            );
        }
        assert_eq!(
            clean_failed("x"),
            "Could not clean up this recording again: x.",
            "sentence"
        );
    }

    #[test]
    fn a_redo_is_refused_while_dictating() {
        for phase in [Phase::Recording, Phase::Paused, Phase::Transcribing] {
            let w = World::default();
            put_entry(&w, A, "words");
            let p = w.library_cleaner_ports();
            let mut d = Dictation::recover(&p);
            d.new_session(&p).unwrap();
            d.record(&p).unwrap();
            if phase != Phase::Recording {
                let _job = d.pause(&p).unwrap();
            }
            if phase == Phase::Transcribing {
                let _none = d.done(&p).unwrap();
            }
            assert_eq!(d.snapshot(&p).phase, phase, "reached");
            for action in [Action::CleanEntry, Action::TranscribeEntry] {
                let before = d.snapshot(&p);
                let e = d.apply(action, A, &p).unwrap_err();
                assert_eq!(e, DictationError::Dictating(action), "{phase} {action:?}");
                assert_eq!(d.snapshot(&p), before, "{phase}: nothing changed");
            }
        }
        assert_eq!(
            DictationError::Dictating(Action::TranscribeEntry).to_string(),
            "Finish or discard the dictation first, then transcribe the recording again.",
            "sentence"
        );
    }

    #[test]
    fn a_redo_is_refused_without_an_entry_a_model_or_while_another_runs() {
        let w = World::default();
        put_entry(&w, A, "words");
        put_entry(&w, B, "more words");
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        assert_eq!(
            d.apply(Action::CleanEntry, "20261026-120000", &p)
                .unwrap_err(),
            DictationError::NotInLibrary,
            "no such entry"
        );
        assert_eq!(
            d.apply(Action::CleanEntry, A, &w.cleaner_ports())
                .unwrap_err(),
            DictationError::NotInLibrary,
            "the library is off"
        );
        assert_eq!(
            d.apply(Action::CleanEntry, A, &w.library_ports())
                .unwrap_err(),
            DictationError::NoCleaner,
            "no cleanup model"
        );
        assert_eq!(
            DictationError::NoCleaner.to_string(),
            "Cleanup with local AI is not available.",
            "sentence"
        );
        let _: Snapshot = d.apply(Action::CleanEntry, A, &p).unwrap();
        for action in [Action::CleanEntry, Action::TranscribeEntry] {
            assert_eq!(
                d.apply(action, B, &p).unwrap_err(),
                DictationError::EntryBusy,
                "{action:?}: one redo at a time"
            );
        }
        assert_eq!(w.queue.jobs.borrow().len(), 1, "one job");
    }

    #[test]
    fn a_redo_outcome_counts_only_for_its_own_redo() {
        let w = World::default();
        put_entry(&w, A, "first words");
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::CleanEntry, A, &p).unwrap();
        let first = queued(&w);
        w.cleaner
            .answers
            .borrow_mut()
            .push_back(Ok("first words".to_string()));
        let outcome = w.run_with(&first, &p);
        let _: Snapshot = d.complete(outcome.clone(), &p);
        let _: Snapshot = d.apply(Action::CleanEntry, A, &p).unwrap();
        let s = d.complete(outcome.clone(), &p);
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Working, CLEANING_AGAIN),
            "an old outcome does not end the new redo"
        );
        let again = d.complete(outcome, &p);
        assert_eq!(again, s, "ignored, revision and all");
    }

    #[test]
    fn a_redo_whose_entry_went_writes_nothing() {
        let w = World::default();
        put_entry(&w, A, "words");
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::CleanEntry, A, &p).unwrap();
        let job = queued(&w);
        w.cleaner
            .answers
            .borrow_mut()
            .push_back(Ok("cleaned words".to_string()));
        let outcome = w.run_with(&job, &p);
        let _: Snapshot = d.apply(Action::DeleteEntry, A, &p).unwrap();
        let mut s = d.complete(outcome, &p);
        assert_eq!(
            s.entry_status,
            status(
                A,
                EntryState::Failed,
                "That recording is no longer in the library."
            ),
            "said"
        );
        assert!(
            !w.files
                .files
                .borrow()
                .keys()
                .any(|k| k.starts_with("library/")),
            "nothing written into the library"
        );
        s = d.apply(Action::UndoDelete, "", &p).unwrap();
        assert!(s.library_revision > 0, "undone");
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("words"),
            "as it was"
        );
        let _: Snapshot = d.apply(Action::CleanEntry, A, &p).unwrap();
        assert_eq!(w.queue.jobs.borrow().len(), 1, "and a new redo may start");
    }

    #[test]
    fn a_refused_queue_fails_the_redo_at_once() {
        let w = World::default();
        put_entry(&w, A, "words");
        w.queue.fail.set(true);
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        let s = d.apply(Action::CleanEntry, A, &p).unwrap();
        assert_eq!(
            s.entry_status,
            status(
                A,
                EntryState::Failed,
                &clean_failed("it could not be queued: the worker stopped")
            ),
            "failed"
        );
        w.queue.fail.set(false);
        let _: Snapshot = d.apply(Action::CleanEntry, A, &p).unwrap();
        assert_eq!(w.queue.jobs.borrow().len(), 1, "another may start");
    }

    // ---- transcribing again -------------------------------------------------

    #[test]
    fn transcribing_again_reads_the_kept_wav_and_replaces_the_transcript() {
        let w = World::default();
        w.files.set_vocabulary(Some("Talos\n"));
        put_entry(&w, A, "the old text");
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        let mut s = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Working, TRANSCRIBING_AGAIN),
            "working"
        );
        let job = queued(&w);
        assert!(job.uses_speech_model(), "it uses Whisper");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(" press command k ".to_string()));
        let before = d.snapshot(&p);
        s = land(&w, &mut d, &job, &p);
        let (samples, prompt) = w.transcriber.calls.borrow()[0].clone();
        assert_eq!(samples, 16_000, "the entry's whole audio");
        assert!(
            prompt.unwrap().ends_with("Glossary: Talos."),
            "the current glossary's prompt"
        );
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("press ⌘K"),
            "as a finished session's, glyphs and all"
        );
        assert_eq!(
            file(&w, A, RAW).as_deref(),
            Some("press command k"),
            "Whisper's latest text"
        );
        let entry = entry_json(&w, A);
        assert_eq!(entry["cleanup"], "off", "cleanup is off");
        assert_eq!(entry["summary"], "press ⌘K", "the excerpt follows");
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Done, TRANSCRIBED_AGAIN),
            "done"
        );
        assert_eq!(
            s.library_revision,
            before.library_revision + 1,
            "listed again"
        );
        assert_eq!(
            w.transcriber.loaded_calls.borrow().len(),
            0,
            "eager: a lazy load is fine"
        );
    }

    #[test]
    fn transcribing_an_m4a_decodes_it_first() {
        let w = World::default();
        put_entry(&w, A, "the old text");
        let _gone = w.files.remove(&entry_path(A, "audio.wav"));
        put(&w, &entry_path(A, "audio.m4a"), b"aac");
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        let mut job = queued(&w);
        put(
            &w,
            &entry_path(A, "audio.decoded.wav"),
            &encode_wav(&speech(8_000)),
        );
        let mut s = land(&w, &mut d, &job, &p);
        assert_eq!(
            w.encoder.decodes.borrow().clone(),
            vec![(
                entry_path(A, "audio.m4a"),
                entry_path(A, "audio.decoded.wav")
            )],
            "decoded beside it"
        );
        assert_eq!(file(&w, A, "audio.decoded.wav"), None, "removed once read");
        assert_eq!(
            w.transcriber.calls.borrow()[0].0,
            8_000,
            "the decoded audio"
        );
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Done, TRANSCRIBED_AGAIN),
            "done"
        );
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("segment 0"),
            "replaced"
        );

        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        job = queued(&w);
        w.encoder.fail_decode.set(true);
        s = land(&w, &mut d, &job, &p);
        assert_eq!(
            s.entry_status,
            status(
                A,
                EntryState::Failed,
                &transcribe_failed("afconvert could not decode it")
            ),
            "a decoder that fails"
        );
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("segment 0"),
            "unchanged"
        );
        assert_eq!(
            transcribe_failed("x"),
            "Could not transcribe this recording again: x.",
            "sentence"
        );
    }

    #[test]
    fn unreadable_or_missing_audio_fails_the_redo() {
        let w = World::default();
        put_entry(&w, A, "the old text");
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        let mut job = queued(&w);
        put(&w, &entry_path(A, "audio.wav"), b"not a wav");
        let mut s = land(&w, &mut d, &job, &p);
        assert_eq!(
            s.entry_status,
            status(
                A,
                EntryState::Failed,
                &transcribe_failed("its audio could not be read: not a WAV file")
            ),
            "garbage"
        );
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        job = queued(&w);
        *w.files.fail_read_suffix.borrow_mut() = Some("audio.wav".to_string());
        s = land(&w, &mut d, &job, &p);
        assert_eq!(
            s.entry_status,
            status(
                A,
                EntryState::Failed,
                &transcribe_failed("its audio could not be read: permission denied")
            ),
            "unreadable"
        );
        *w.files.fail_read_suffix.borrow_mut() = None;
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        job = queued(&w);
        let _gone = w.files.remove(&entry_path(A, "audio.wav"));
        s = land(&w, &mut d, &job, &p);
        assert_eq!(
            s.entry_status,
            status(
                A,
                EntryState::Failed,
                &transcribe_failed("it keeps no audio")
            ),
            "gone by the time the job ran"
        );
        let out = w.run_with(&job, &w.ports());
        s = d.complete(out, &p);
        assert_eq!(
            s.entry_status.unwrap().state,
            EntryState::Failed,
            "ignored: the redo is over"
        );
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("the old text"),
            "kept"
        );
    }

    #[test]
    fn a_job_without_the_library_does_nothing() {
        let w = World::default();
        put_entry(&w, A, "the old text");
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        let job = queued(&w);
        let s = land(&w, &mut d, &job, &w.ports());
        assert_eq!(
            s.entry_status,
            status(
                A,
                EntryState::Failed,
                &transcribe_failed("the library is off")
            ),
            "the library is off"
        );
        assert!(
            w.transcriber.calls.borrow().is_empty(),
            "nothing transcribed"
        );
    }

    #[test]
    fn silence_or_a_failed_transcription_changes_nothing() {
        let w = World::default();
        put_entry(&w, A, "the old text");
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        put(
            &w,
            &entry_path(A, "audio.wav"),
            &encode_wav(&vec![0.0; 16_000]),
        );
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        let mut job = queued(&w);
        let mut s = land(&w, &mut d, &job, &p);
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Failed, NO_SPEECH_AGAIN),
            "silence"
        );
        assert!(
            w.transcriber.calls.borrow().is_empty(),
            "silence is never transcribed"
        );
        put(
            &w,
            &entry_path(A, "audio.wav"),
            &encode_wav(&speech(16_000)),
        );
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        job = queued(&w);
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Err("model exploded".to_string()));
        s = land(&w, &mut d, &job, &p);
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Failed, &transcribe_failed("model exploded")),
            "a failure"
        );
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        job = queued(&w);
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok("Thank you.".to_string()));
        s = land(&w, &mut d, &job, &p);
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Failed, NO_SPEECH_AGAIN),
            "a hallucination"
        );
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("the old text"),
            "kept"
        );
        assert_eq!(file(&w, A, RAW), None, "nothing written");
    }

    #[test]
    fn transcribing_again_then_cleans_up_when_cleanup_is_on() {
        let w = World::default();
        set_cleanup(&w, true);
        put_entry(&w, A, "the old text");
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        let job = queued(&w);
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok("check the talus board".to_string()));
        let mut s = land(&w, &mut d, &job, &p);
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Working, CLEANING_AGAIN),
            "cleaning"
        );
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("the old text"),
            "not yet"
        );
        let cleanup = queued(&w);
        assert_eq!(
            d.apply(Action::CleanEntry, A, &p).unwrap_err(),
            DictationError::EntryBusy,
            "still one redo"
        );
        w.cleaner
            .answers
            .borrow_mut()
            .push_back(Ok("check the Talos board".to_string()));
        s = land(&w, &mut d, &cleanup, &p);
        assert_eq!(
            w.cleaner.calls.borrow()[0].1,
            "Glossary: none\n\nTranscript:\ncheck the talus board",
            "the new Whisper text"
        );
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("check the Talos board"),
            "cleaned"
        );
        assert_eq!(
            file(&w, A, RAW).as_deref(),
            Some("check the talus board"),
            "Whisper's"
        );
        assert_eq!(entry_json(&w, A)["cleanup"], "cleaned", "label");
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Done, TRANSCRIBED_AGAIN),
            "done"
        );
    }

    #[test]
    fn a_cleanup_after_a_transcription_that_is_not_used_keeps_whispers_text() {
        for (answer, label, why) in [
            (Ok(String::new()), "failed", "rejected-empty"),
            (
                Err("connection refused".to_string()),
                "failed",
                "connection refused",
            ),
            (Ok("the new words".to_string()), "unchanged", ""),
        ] {
            let w = World::default();
            set_cleanup(&w, true);
            put_entry(&w, A, "the old text");
            let p = w.library_cleaner_ports();
            let mut d = Dictation::recover(&p);
            let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
            let job = queued(&w);
            w.transcriber
                .answers
                .borrow_mut()
                .push_back(Ok("the new words".to_string()));
            let _: Snapshot = land(&w, &mut d, &job, &p);
            let cleanup = queued(&w);
            w.cleaner.answers.borrow_mut().push_back(answer);
            let s = land(&w, &mut d, &cleanup, &p);
            assert_eq!(
                file(&w, A, "transcript.txt").as_deref(),
                Some("the new words"),
                "{why}: the new Whisper text"
            );
            assert_eq!(
                file(&w, A, RAW).as_deref(),
                Some("the new words"),
                "{why}: raw"
            );
            assert_eq!(entry_json(&w, A)["cleanup"], label, "{why}: label");
            let said = if why.is_empty() {
                TRANSCRIBED_AGAIN.to_string()
            } else {
                cleanup_not_used(why)
            };
            assert_eq!(s.entry_status, status(A, EntryState::Done, &said), "{why}");
        }
        assert_eq!(
            cleanup_not_used("x"),
            "Transcribed again, without the local AI's cleanup: x.",
            "sentence"
        );
    }

    #[test]
    fn a_refused_cleanup_after_a_transcription_keeps_whispers_text() {
        let w = World::default();
        set_cleanup(&w, true);
        put_entry(&w, A, "the old text");
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        let job = queued(&w);
        w.queue.fail.set(true);
        let s = land(&w, &mut d, &job, &p);
        assert_eq!(
            s.entry_status,
            status(
                A,
                EntryState::Done,
                &cleanup_not_used("it could not be queued: the worker stopped")
            ),
            "kept without cleanup"
        );
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("segment 0"),
            "Whisper's"
        );
    }

    #[test]
    fn a_transcription_is_refused_without_a_model_or_audio() {
        let w = World::default();
        put_entry(&w, A, "words");
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        *w.transcriber.missing.borrow_mut() = Some("/models/m.bin".to_string());
        let mut e = d.apply(Action::TranscribeEntry, A, &p).unwrap_err();
        assert_eq!(
            e.to_string(),
            "The speech model is missing from /models/m.bin.",
            "no model"
        );
        *w.transcriber.missing.borrow_mut() = None;
        let _gone = w.files.remove(&entry_path(A, "audio.wav"));
        e = d.apply(Action::TranscribeEntry, A, &p).unwrap_err();
        assert_eq!(e, DictationError::NoAudio, "no audio");
        assert_eq!(
            e.to_string(),
            "This recording keeps no audio to transcribe.",
            "sentence"
        );
        assert!(w.queue.jobs.borrow().is_empty(), "nothing queued");
        assert_eq!(d.snapshot(&p).entry_status, None, "no status");
    }

    #[test]
    fn a_managed_transcription_needs_the_loaded_model_and_never_loads_it() {
        let w = World::default();
        put_entry(&w, A, "words");
        let p = w.library_ports();
        let mut d = Dictation::launch_managed_local(&p);
        assert_eq!(
            d.apply(Action::TranscribeEntry, A, &p).unwrap_err(),
            DictationError::ModelNotLoaded,
            "not loaded"
        );
        w.transcriber.loaded.set(true);
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        let job = queued(&w);
        let s = land(&w, &mut d, &job, &p);
        assert_eq!(w.transcriber.loaded_calls.borrow().len(), 1, "loaded only");
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Done, TRANSCRIBED_AGAIN),
            "done"
        );
    }

    #[test]
    fn a_redo_leaves_the_live_session_alone() {
        let w = World::default();
        put_entry(&w, A, "the old text");
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        let redo = queued(&w);
        let _: Snapshot = d.apply(Action::New, "", &p).unwrap();
        let _: Snapshot = d.apply(Action::Record, "", &p).unwrap();
        let mut s = d.apply(Action::Pause, "", &p).unwrap();
        assert_eq!(
            s.phase,
            Phase::Paused,
            "dictation goes on while a redo runs"
        );
        let segment = queued(&w);
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok("the redo's words".to_string()));
        s = land(&w, &mut d, &redo, &p);
        assert_eq!(
            s.phase,
            Phase::Paused,
            "the redo's outcome does not move the session"
        );
        assert_eq!(s.pending, 1, "nor its parts");
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Done, TRANSCRIBED_AGAIN),
            "done"
        );
        s = land(&w, &mut d, &segment, &p);
        assert_eq!(s.partial, "segment 1", "the part lands as usual");
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("the redo's words"),
            "the entry has the redo's text"
        );
    }

    // ---- changes ------------------------------------------------------------

    #[test]
    fn the_sessions_changes_follow_its_transcript() {
        let w = World::default();
        let p = w.library_ports();
        let mut d = finished(&w, &p);
        let mut s = d.apply(Action::ShowChanges, SESSION, &p).unwrap();
        assert_eq!(
            s.changes,
            Some(Changes {
                id: SESSION.to_string(),
                parts: vec![Change {
                    kind: ChangeKind::Same,
                    text: "segment 0".to_string()
                }]
            }),
            "nothing changed yet"
        );
        s = d.apply(Action::Copy, "segment zero", &p).unwrap();
        assert_eq!(
            s.changes.unwrap().parts,
            diff("segment 0", "segment zero"),
            "a Copy's edit shows"
        );
        s = d.apply(Action::New, "", &p).unwrap();
        assert_eq!(s.changes, None, "gone with the session");
        assert_eq!(
            d.apply(Action::ShowChanges, SESSION, &p).unwrap_err(),
            DictationError::NoRaw,
            "not finished"
        );
        let relaunched = Dictation::recover(&p);
        let mut relaunched = relaunched;
        assert_eq!(
            relaunched
                .apply(Action::ShowChanges, SESSION, &p)
                .unwrap_err(),
            DictationError::NoRaw,
            "no raw text after a relaunch"
        );
        assert_eq!(
            DictationError::NoRaw.to_string(),
            "There is no text from before cleanup to compare with.",
            "sentence"
        );
    }

    #[test]
    fn changes_of_an_entry_follow_its_edits_until_hidden_or_gone() {
        let w = World::default();
        put_entry(&w, A, "check the Talos board");
        put(&w, &entry_path(A, RAW), b"check the talus board");
        put_entry(&w, B, "no raw text");
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        let mut s = d.apply(Action::ShowChanges, A, &p).unwrap();
        assert_eq!(
            s.changes.clone().unwrap(),
            Changes {
                id: A.to_string(),
                parts: diff("check the talus board", "check the Talos board")
            },
            "raw to transcript"
        );
        s = d
            .apply(Action::EditEntry, &edit(A, "check the Talos board now"), &p)
            .unwrap();
        assert_eq!(
            s.changes.unwrap().parts,
            diff("check the talus board", "check the Talos board now"),
            "an edit shows at once"
        );
        s = d.apply(Action::ShowChanges, "", &p).unwrap();
        assert_eq!(s.changes, None, "hidden");
        for (target, e) in [
            (B, DictationError::NoRaw),
            ("20261026-120000", DictationError::NotInLibrary),
            ("not an id", DictationError::NotInLibrary),
        ] {
            assert_eq!(
                d.apply(Action::ShowChanges, target, &p).unwrap_err(),
                e,
                "{target}"
            );
        }
        assert_eq!(
            d.apply(Action::ShowChanges, A, &w.ports()).unwrap_err(),
            DictationError::NotInLibrary,
            "the library is off"
        );
        let _: Snapshot = d.apply(Action::ShowChanges, A, &p).unwrap();
        s = d.apply(Action::DeleteEntry, A, &p).unwrap();
        assert_eq!(s.changes, None, "gone with the entry");
    }

    #[test]
    fn a_redo_updates_the_changes_shown() {
        let w = World::default();
        put_entry(&w, A, "the old text");
        put(&w, &entry_path(A, RAW), b"the old text");
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::ShowChanges, A, &p).unwrap();
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        let mut job = queued(&w);
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok("press command k".to_string()));
        let mut s = land(&w, &mut d, &job, &p);
        assert_eq!(
            s.changes.unwrap().parts,
            diff("press command k", "press ⌘K"),
            "after a transcription"
        );
        let _: Snapshot = d.apply(Action::CleanEntry, A, &p).unwrap();
        job = queued(&w);
        w.cleaner
            .answers
            .borrow_mut()
            .push_back(Ok("press command K".to_string()));
        s = land(&w, &mut d, &job, &p);
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Done, CLEANUP_UNCHANGED),
            "the glyphs make it the same text"
        );
        assert_eq!(
            s.changes.unwrap().parts,
            diff("press command k", "press ⌘K"),
            "after a cleanup"
        );
    }

    #[test]
    fn a_failed_write_of_a_redo_says_why() {
        let w = World::default();
        put_entry(&w, A, "the old text");
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::TranscribeEntry, A, &p).unwrap();
        let job = queued(&w);
        *w.files.fail_write_suffix.borrow_mut() = Some("transcript.txt.partial".to_string());
        let s = land(&w, &mut d, &job, &p);
        assert_eq!(
            s.entry_status,
            status(A, EntryState::Failed, &save_failed("disk full")),
            "said"
        );
        assert_eq!(
            file(&w, A, "transcript.txt").as_deref(),
            Some("the old text"),
            "kept"
        );
        assert_eq!(
            save_failed("x"),
            "Could not save the transcript: x.",
            "sentence"
        );
    }

    #[test]
    fn the_listing_says_whether_an_entry_keeps_raw_text() {
        let w = World::default();
        put_entry(&w, A, "a");
        put_entry(&w, B, "b");
        put(&w, &entry_path(B, RAW), b"raw b");
        put(
            &w,
            &entry_path(A, "segments/transcript.raw.txt"),
            b"not this one",
        );
        let raws: Vec<(String, bool)> = list(&w.files).into_iter().map(|e| (e.id, e.raw)).collect();
        assert_eq!(
            raws,
            vec![(B.to_string(), true), (A.to_string(), false)],
            "only the entry's own file counts"
        );
    }

    #[test]
    fn a_redo_status_lives_in_memory_and_phrases_are_kept() {
        let w = World::default();
        put_entry(&w, A, "words");
        let p = w.library_cleaner_ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::CleanEntry, A, &p).unwrap();
        assert_eq!(
            Dictation::recover(&p).snapshot(&p).entry_status,
            None,
            "a relaunch forgets it"
        );
        assert_eq!(
            [
                TRANSCRIBING_AGAIN,
                CLEANING_AGAIN,
                TRANSCRIBED_AGAIN,
                CLEANED_AGAIN,
                NO_SPEECH_AGAIN
            ],
            [
                "Transcribing this recording again…",
                "Cleaning up this recording with local AI…",
                "Transcribed again.",
                "Cleaned up again.",
                "No speech was heard in this recording, so its transcript is unchanged."
            ],
            "pinned"
        );
        let _phrase = Phrase {
            text: String::new(),
            start: 0,
            end: 0,
        };
    }
}
