//! The recording library: titles and ids, excerpts and summaries, the
//! archive a finished session makes, listing, and the encode and summary
//! jobs.

#[expect(dead_code, reason = "these tests need no segment or glossary helpers")]
mod common;

#[cfg(test)]
mod tests {
    use scriber_core::audio::decode_wav;
    use scriber_core::dictation::{Dictation, DictationError, Job};
    use scriber_core::library::{
        base_id, clean_name, clean_summary, entry_path, excerpt, list, markdown, search, title,
        transcript, valid_id,
    };
    use scriber_core::model::{Action, EntryKind, LibraryEntry, Phase, Snapshot};
    use scriber_core::ports::{Files as _, Library, LocalTime, Ports};
    use serde_json::{Value, json};

    use crate::common::{World, at, speech};

    const ID: &str = "20261026-140309";

    #[test]
    fn titles_and_ids() {
        let t = LocalTime {
            year: 2026,
            month: 1,
            day: 5,
            hour: 9,
            minute: 3,
            second: 7,
        };
        assert_eq!(title(&t), "2026-01-05 09:03:07", "zero-padded");
        assert_eq!(base_id(&title(&t)), "20260105-090307", "id");
        let last = LocalTime {
            year: 2026,
            month: 12,
            day: 31,
            hour: 23,
            minute: 59,
            second: 59,
        };
        assert_eq!(title(&last), "2026-12-31 23:59:59", "the last second");
    }

    #[test]
    fn only_entry_ids_are_valid() {
        for id in ["20261026-090000", "20261026-090000-2", "20261026-090000-17"] {
            assert!(valid_id(id), "{id}");
        }
        for id in [
            "../segments",
            "20261026-090000/x",
            "",
            "20261026_090000",
            "20261026-09000",
            "2026102-090000",
            "202610260-090000",
            "20261026-0900000",
            "20261026-090000-",
            "20261026-090000-a",
            "20261026-090000-2-3",
            "2026102a-090000",
            "20261026-09000a",
            "20261026",
            "-",
        ] {
            assert!(!valid_id(id), "{id:?}");
        }
    }

    #[test]
    fn excerpts() {
        let a = |n| "a".repeat(n);
        let b = |n| "b".repeat(n);
        for (text, want) in [
            ("  Hello\n\n world  ".to_string(), "Hello world".to_string()),
            (
                "abcdefghij abcdefghij abcdefgh".to_string(),
                "abcdefghij abcdefghij abcdefgh".to_string(),
            ),
            (
                "This is part 1 of the dictation.".to_string(),
                "This is part 1 of the...".to_string(),
            ),
            (
                "Okay, here's what I need. First, check the board; then, once it's done, let me know."
                    .to_string(),
                "Okay, here's what I need...".to_string(),
            ),
            (
                format!("{} {}", a(19), b(20)),
                format!("{} {}...", a(19), b(10)),
            ),
            (format!("{} {}", a(20), b(20)), format!("{}...", a(20))),
            (
                "Supercalifragilisticexpialidocious is long".to_string(),
                "Supercalifragilisticexpialidoc...".to_string(),
            ),
            (
                "Abcdefghijklmnopqrstuvwxyzabc, more".to_string(),
                "Abcdefghijklmnopqrstuvwxyzabc...".to_string(),
            ),
            ("é".repeat(31), format!("{}...", "é".repeat(30))),
            (format!("{}😀bbb", a(29)), format!("{}😀...", a(29))),
            (
                format!("{} ,;:-. .-x", a(21)),
                format!("{}...", a(21)),
            ),
            (String::new(), String::new()),
        ] {
            assert_eq!(excerpt(&text), want, "{text:?}");
        }
    }

    #[test]
    fn summaries_are_cleaned() {
        for (raw, want) in [
            ("  A short note.\n", Some("A short note.")),
            ("\"Quoted.\"", Some("Quoted.")),
            ("\u{201c}Curly.\u{201d}", Some("Curly.")),
            ("\" Spaced \"", Some("Spaced")),
            ("\"\"", None),
            ("\"", Some("\"")),
            ("   ", None),
            ("", None),
            ("\"Only one", Some("\"Only one")),
            ("Only one\"", Some("Only one\"")),
            (
                "\u{201d}Backwards\u{201c}",
                Some("\u{201d}Backwards\u{201c}"),
            ),
        ] {
            assert_eq!(clean_summary(raw).as_deref(), want, "{raw:?}");
        }
    }

    fn put(w: &World, path: &str, bytes: &[u8]) {
        w.files.write(path, bytes).unwrap();
    }

    fn entry_json(w: &World, id: &str) -> Value {
        serde_json::from_slice(&w.files.read(&entry_path(id, "entry.json")).unwrap()).unwrap()
    }

    fn put_entry(w: &World, id: &str, title: &str, summary: &str) {
        let json = json!({"id": id, "title": title, "summary": summary});
        put(
            w,
            &entry_path(id, "entry.json"),
            json.to_string().as_bytes(),
        );
    }

    fn entry(id: &str, title: &str, summary: &str) -> LibraryEntry {
        LibraryEntry {
            id: id.to_string(),
            title: title.to_string(),
            summary: summary.to_string(),
            audio: None,
            raw: false,
            kind: EntryKind::Dictation,
            notes: None,
        }
    }

    /// `entry` with its audio kept in `file`.
    fn heard(id: &str, title: &str, summary: &str, file: &str) -> LibraryEntry {
        LibraryEntry {
            audio: Some(file.to_string()),
            ..entry(id, title, summary)
        }
    }

    /// `before` with the library's revision (and so the snapshot's) bumped once.
    fn bumped(before: &Snapshot) -> Snapshot {
        Snapshot {
            library_revision: before.library_revision.wrapping_add(1),
            revision: before.revision.wrapping_add(1),
            ..before.clone()
        }
    }

    #[test]
    fn an_entry_names_the_audio_it_keeps() {
        let w = World::default();
        put_entry(&w, "20261026-090000", "2026-10-26 09:00:00", "none");
        put_entry(&w, "20261026-100000", "2026-10-26 10:00:00", "wav");
        put(&w, &entry_path("20261026-100000", "audio.wav"), b"RIFF");
        put_entry(&w, "20261026-110000", "2026-10-26 11:00:00", "m4a");
        put(&w, &entry_path("20261026-110000", "audio.m4a"), b"m4a");
        put_entry(&w, "20261026-120000", "2026-10-26 12:00:00", "both");
        put(&w, &entry_path("20261026-120000", "audio.m4a"), b"half");
        put(&w, &entry_path("20261026-120000", "audio.wav"), b"RIFF");
        put(
            &w,
            &entry_path("20261026-120000", "segments/audio.m4a"),
            b"no",
        );
        put_entry(&w, "20261026-130000", "2026-10-26 13:00:00", "nested");
        put(
            &w,
            &entry_path("20261026-130000", "segments/audio.wav"),
            b"no",
        );
        assert_eq!(
            list(&w.files),
            [
                entry("20261026-130000", "2026-10-26 13:00:00", "nested"),
                heard(
                    "20261026-120000",
                    "2026-10-26 12:00:00",
                    "both",
                    "audio.wav"
                ),
                heard("20261026-110000", "2026-10-26 11:00:00", "m4a", "audio.m4a"),
                heard("20261026-100000", "2026-10-26 10:00:00", "wav", "audio.wav"),
                entry("20261026-090000", "2026-10-26 09:00:00", "none"),
            ],
            "the wav while it is there (an m4a beside it may be half written), else the m4a, else none"
        );
    }

    #[test]
    fn the_list_is_newest_first() {
        let w = World::default();
        put_entry(&w, "20261026-090000", "2026-10-26 09:00:00", "b");
        put_entry(&w, "20261027-080000", "2026-10-27 08:00:00", "c");
        put_entry(&w, "20261025-230000", "2026-10-25 23:00:00", "a");
        put_entry(&w, "20261026-090000-2", "2026-10-26 09:00:00", "b2");
        put_entry(&w, "20261026-090000-10", "2026-10-26 09:00:00", "b10");
        assert_eq!(
            list(&w.files),
            [
                entry("20261027-080000", "2026-10-27 08:00:00", "c"),
                entry("20261026-090000-10", "2026-10-26 09:00:00", "b10"),
                entry("20261026-090000-2", "2026-10-26 09:00:00", "b2"),
                entry("20261026-090000", "2026-10-26 09:00:00", "b"),
                entry("20261025-230000", "2026-10-25 23:00:00", "a"),
            ],
            "by time, then by suffix as a number"
        );
    }

    #[test]
    fn entries_that_cannot_be_read_are_skipped() {
        let w = World::default();
        put_entry(&w, ID, "2026-10-26 14:03:09", "kept");
        put(
            &w,
            "library/20261026-100000/transcript.txt",
            b"no entry.json",
        );
        put(&w, "library/20261026-110000/entry.json", b"not json");
        put(&w, "library/20261026-120000/entry.json", b"[1]");
        put(
            &w,
            "library/20261026-130000/entry.json",
            br#"{"title":"t"}"#,
        );
        put(
            &w,
            "library/20261026-130001/entry.json",
            br#"{"title":1,"summary":"s"}"#,
        );
        put(
            &w,
            "library/20261026-130002/entry.json",
            br#"{"title":"t","summary":null}"#,
        );
        put_entry(&w, "notes", "2026-10-26 14:03:09", "not an id");
        put(
            &w,
            "library/20261026-150000/entry.json",
            br#"{"id":"other","title":"2026-10-26 15:00:00","summary":"s","x":1}"#,
        );
        assert_eq!(
            list(&w.files),
            [
                entry("20261026-150000", "2026-10-26 15:00:00", "s"),
                entry(ID, "2026-10-26 14:03:09", "kept"),
            ],
            "the id is the folder's, extra keys are ignored"
        );
        w.files.fail_list.set(true);
        assert_eq!(list(&w.files), [], "an unreadable library lists empty");
    }

    #[test]
    fn a_transcript_is_read_by_id() {
        let w = World::default();
        put(&w, &entry_path(ID, "transcript.txt"), b"said");
        put(&w, "segments/transcript.txt", b"current");
        assert_eq!(transcript(&w.files, ID).as_deref(), Some("said"), "read");
        assert_eq!(transcript(&w.files, "../segments"), None, "not an id");
        assert_eq!(
            transcript(&w.files, "20261026-140310"),
            None,
            "not in the library"
        );
        put(&w, &entry_path(ID, "transcript.txt"), &[0xff]);
        assert_eq!(transcript(&w.files, ID), None, "not UTF-8");
    }

    /// A library-on session of `parts` segments, each heard as "Part N.",
    /// driven to done; the clock reads 14:03:09 throughout. The jobs are
    /// the transcriptions, for [`finish_parts`].
    fn record_parts(w: &World, d: &mut Dictation, parts: usize) -> Vec<Job> {
        let p = w.library_ports();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let mut jobs = Vec::new();
        for n in 1..=parts {
            if n > 1 {
                d.resume(&p).unwrap();
            }
            w.transcriber
                .answers
                .borrow_mut()
                .push_back(Ok(format!("Part {n}.")));
            jobs.push(d.pause(&p).unwrap().unwrap());
        }
        assert!(d.done(&p).unwrap().is_none(), "paused");
        jobs
    }

    /// Completes the transcriptions of [`record_parts`], finishing the session.
    fn finish_parts(w: &World, d: &mut Dictation, jobs: &[Job]) -> Snapshot {
        let p = w.library_ports();
        let mut last = None;
        for job in jobs {
            last = Some(d.complete(w.run(job), &p));
        }
        last.unwrap()
    }

    /// A library-on session of `parts` segments, driven to finished.
    fn session(w: &World, d: &mut Dictation, parts: usize) {
        let jobs = record_parts(w, d, parts);
        let _: Snapshot = finish_parts(w, d, &jobs);
    }

    fn library_jobs(w: &World) -> Vec<String> {
        w.queue
            .jobs
            .borrow()
            .iter()
            .map(|j| format!("{j:?}"))
            .collect()
    }

    fn ids(w: &World) -> Vec<String> {
        list(&w.files).into_iter().map(|e| e.id).collect()
    }

    #[test]
    fn a_finished_session_is_archived() {
        let w = World::default();
        let mut d = Dictation::default();
        session(&w, &mut d, 2);
        let s = d.snapshot(&w.library_ports());
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(s.library_revision, 1, "one entry added");
        let audio = decode_wav(&w.files.read(&entry_path(ID, "audio.wav")).unwrap()).unwrap();
        assert_eq!(audio, speech(32_000), "both segments, in order");
        assert_eq!(
            w.files.read(&entry_path(ID, "transcript.txt")).unwrap(),
            b"Part 1.\n\nPart 2.",
            "the transcript"
        );
        assert_eq!(
            w.files.read(&entry_path(ID, "entry.json")).unwrap(),
            br#"{"id":"20261026-140309","title":"2026-10-26 14:03:09","summary":"Part 1. Part 2.","summary_source":"excerpt","cleanup":"off","duration_ms":2000}"#,
            "entry.json, keys in order"
        );
        assert!(
            w.files.read(&entry_path(ID, "entry.json.partial")).is_err(),
            "no partial entry"
        );
        assert_eq!(w.files.segments(), 0, "the segments' audio is gone");
        assert!(
            w.files.read("segments/transcript.txt").is_ok(),
            "the transcript stays"
        );
        assert_eq!(
            list(&w.files),
            [heard(
                ID,
                "2026-10-26 14:03:09",
                "Part 1. Part 2.",
                "audio.wav"
            )],
            "listed, with its audio"
        );
        let jobs = library_jobs(&w);
        assert_eq!(jobs.len(), 2, "an encode and a summary: {jobs:?}");
        assert!(jobs.first().unwrap().contains("Encode"), "{jobs:?}");
        assert!(jobs.last().unwrap().contains("Summary"), "{jobs:?}");
    }

    fn keep_on(w: &World) {
        put(w, "settings.json", br#"{"keep_segments":true}"#);
    }

    fn kept(id: &str, n: u32) -> String {
        entry_path(id, &format!("segments/segment-{n:04}.wav"))
    }

    fn source(w: &World, n: u32) -> Vec<u8> {
        w.files
            .read(&format!("segments/segment-{n:04}.wav"))
            .unwrap()
    }

    const COPIED: &str = "Copied to the clipboard.";

    #[test]
    fn kept_segments_are_byte_identical_copies() {
        let w = World::default();
        keep_on(&w);
        let mut d = Dictation::default();
        let jobs = record_parts(&w, &mut d, 2);
        let (first, second) = (source(&w, 0), source(&w, 1));
        let done = finish_parts(&w, &mut d, &jobs);
        assert_eq!(w.files.read(&kept(ID, 0)).unwrap(), first, "segment 0");
        assert_eq!(w.files.read(&kept(ID, 1)).unwrap(), second, "segment 1");
        assert_eq!(w.files.segments(), 0, "the sources are gone");
        assert_eq!(done.notice.as_deref(), Some(COPIED), "no suffix");
    }

    #[test]
    fn a_missing_segment_is_not_kept() {
        let w = World::default();
        keep_on(&w);
        let mut d = Dictation::default();
        let jobs = record_parts(&w, &mut d, 3);
        let (a, c) = (source(&w, 0), source(&w, 2));
        let _removed = w
            .files
            .files
            .borrow_mut()
            .remove("segments/segment-0001.wav");
        let _: Snapshot = finish_parts(&w, &mut d, &jobs);
        assert_eq!(w.files.read(&kept(ID, 0)).unwrap(), a, "segment 0");
        assert_eq!(w.files.read(&kept(ID, 2)).unwrap(), c, "segment 2");
        assert!(w.files.read(&kept(ID, 1)).is_err(), "no segment 1");
    }

    #[test]
    fn a_failed_keep_write_is_reported_not_fatal() {
        let w = World::default();
        keep_on(&w);
        *w.files.fail_write_suffix.borrow_mut() = Some(format!("{ID}/segments/segment-0001.wav"));
        let mut d = Dictation::default();
        let jobs = record_parts(&w, &mut d, 2);
        let a = source(&w, 0);
        let s = finish_parts(&w, &mut d, &jobs);
        assert_eq!(ids(&w), [ID], "listed");
        assert!(w.files.read(&entry_path(ID, "entry.json")).is_ok(), "entry");
        assert_eq!(w.files.read(&kept(ID, 0)).unwrap(), a, "segment 0 kept");
        assert_eq!(
            s.notice.as_deref(),
            Some(
                "Copied to the clipboard. Could not keep the exact audio of the parts: disk full."
            ),
            "notice"
        );
        assert_eq!(w.files.segments(), 0, "the sources are removed");
    }

    #[test]
    fn a_failed_keep_read_is_reported_not_fatal() {
        let w = World::default();
        keep_on(&w);
        let mut d = Dictation::default();
        let jobs = record_parts(&w, &mut d, 2);
        let a = source(&w, 0);
        *w.files.fail_read_suffix.borrow_mut() = Some("segments/segment-0001.wav".to_string());
        let s = finish_parts(&w, &mut d, &jobs);
        *w.files.fail_read_suffix.borrow_mut() = None;
        assert_eq!(ids(&w), [ID], "listed");
        assert_eq!(w.files.read(&kept(ID, 0)).unwrap(), a, "segment 0 kept");
        assert!(w.files.read(&kept(ID, 1)).is_err(), "no segment 1");
        assert_eq!(
            s.notice.as_deref(),
            Some(
                "Copied to the clipboard. Could not keep the exact audio of the parts: permission denied."
            ),
            "notice"
        );
    }

    #[test]
    fn every_segment_is_attempted_after_a_failure() {
        let w = World::default();
        keep_on(&w);
        *w.files.fail_write_suffix.borrow_mut() = Some(format!("{ID}/segments/segment-0000.wav"));
        let mut d = Dictation::default();
        let jobs = record_parts(&w, &mut d, 2);
        let b = source(&w, 1);
        let _: Snapshot = finish_parts(&w, &mut d, &jobs);
        assert_eq!(w.files.read(&kept(ID, 1)).unwrap(), b, "segment 1 kept");
        assert!(w.files.read(&kept(ID, 0)).is_err(), "segment 0 failed");
    }

    #[test]
    fn the_first_keep_error_wins() {
        let w = World::default();
        keep_on(&w);
        *w.files.fail_write_suffix.borrow_mut() = Some(format!("{ID}/segments/segment-0001.wav"));
        let mut d = Dictation::default();
        let jobs = record_parts(&w, &mut d, 2);
        *w.files.fail_read_suffix.borrow_mut() = Some("segments/segment-0000.wav".to_string());
        let s = finish_parts(&w, &mut d, &jobs);
        let notice = s.notice.unwrap();
        assert!(notice.ends_with("parts: permission denied."), "{notice}");
    }

    #[test]
    fn a_keep_failure_follows_a_clipboard_failure() {
        let w = World::default();
        keep_on(&w);
        *w.files.fail_write_suffix.borrow_mut() = Some(format!("{ID}/segments/segment-0000.wav"));
        w.clipboard.fail.set(true);
        let mut d = Dictation::default();
        let s = {
            let jobs = record_parts(&w, &mut d, 1);
            finish_parts(&w, &mut d, &jobs)
        };
        assert_eq!(
            s.notice.as_deref(),
            Some(
                "Could not copy to the clipboard: pasteboard unavailable. Use Copy to try again. Could not keep the exact audio of the parts: disk full."
            ),
        );
    }

    #[test]
    fn segments_are_kept_after_a_cleanup_too() {
        let w = World::default();
        put(
            &w,
            "settings.json",
            br#"{"keep_segments":true,"cleanup":true}"#,
        );
        let p = w.library_cleaner_ports();
        let mut d = Dictation::default();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        let first = source(&w, 0);
        let heard = d.complete(w.run(&job), &p);
        assert_eq!(heard.phase, Phase::Transcribing, "waiting for the cleanup");
        let cleanup = w.queue.jobs.borrow_mut().pop().unwrap();
        let done = d.complete(w.run_with(&cleanup, &p), &p);
        assert_eq!(done.phase, Phase::Finished, "finished");
        assert_eq!(w.files.read(&kept(ID, 0)).unwrap(), first, "kept");
    }

    #[test]
    fn an_undecodable_segment_is_kept_as_it_is() {
        let w = World::default();
        keep_on(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        d.resume(&p).unwrap();
        let job2 = d.pause(&p).unwrap().unwrap();
        w.files.put_segment(1, b"not a wav".to_vec());
        assert!(d.done(&p).unwrap().is_none(), "paused");
        let _: Snapshot = d.complete(w.run(&job), &p);
        let _: Snapshot = d.complete(w.run(&job2), &p);
        assert_eq!(w.files.read(&kept(ID, 1)).unwrap(), b"not a wav", "as is");
        let audio = decode_wav(&w.files.read(&entry_path(ID, "audio.wav")).unwrap()).unwrap();
        assert_eq!(audio.len(), 16_000, "audio.wav still skips it");
    }

    #[test]
    fn nothing_is_kept_by_default() {
        for settings in [None, Some(&br#"{"keep_segments":false}"#[..])] {
            let w = World::default();
            if let Some(bytes) = settings {
                put(&w, "settings.json", bytes);
            }
            let mut d = Dictation::default();
            session(&w, &mut d, 2);
            let prefix = format!("library/{ID}/segments/");
            assert!(
                w.files
                    .files
                    .borrow()
                    .keys()
                    .all(|k| !k.starts_with(&prefix)),
                "nothing under {prefix}"
            );
        }
    }

    #[test]
    fn keeping_with_no_stored_segments_writes_nothing() {
        let w = World::default();
        keep_on(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        w.files.fail_write.set(true);
        let job = d.pause(&p).unwrap().unwrap();
        w.files.fail_write.set(false);
        assert!(d.done(&p).unwrap().is_none(), "paused");
        let s = d.complete(w.run(&job), &p);
        let prefix = format!("library/{ID}/segments/");
        assert!(
            w.files
                .files
                .borrow()
                .keys()
                .all(|k| !k.starts_with(&prefix)),
            "none written"
        );
        assert_eq!(s.notice.as_deref(), Some(COPIED), "notice unchanged");
    }

    #[test]
    fn kept_segments_change_nothing_else_about_the_entry() {
        let off = World::default();
        session(&off, &mut Dictation::default(), 2);
        let w = World::default();
        keep_on(&w);
        session(&w, &mut Dictation::default(), 2);
        assert_eq!(list(&w.files), list(&off.files), "the listing");
        assert_eq!(
            transcript(&w.files, ID).as_deref(),
            Some("Part 1.\n\nPart 2."),
            "the transcript"
        );
        assert_eq!(
            w.files.read(&entry_path(ID, "entry.json")).unwrap(),
            br#"{"id":"20261026-140309","title":"2026-10-26 14:03:09","summary":"Part 1. Part 2.","summary_source":"excerpt","cleanup":"off","duration_ms":2000}"#,
            "entry.json"
        );
        assert_eq!(library_jobs(&w), library_jobs(&off), "the jobs");
        let jobs = library_jobs(&w);
        assert!(jobs.first().unwrap().contains("Encode"), "{jobs:?}");
        assert!(jobs.last().unwrap().contains("Summary"), "{jobs:?}");
    }

    #[test]
    fn colliding_ids_take_a_suffix() {
        let w = World::default();
        let mut d = Dictation::default();
        for _ in 0..3 {
            session(&w, &mut d, 1);
        }
        assert_eq!(
            ids(&w),
            ["20261026-140309-3", "20261026-140309-2", ID],
            "-2, then -3"
        );
        assert_eq!(
            entry_json(&w, "20261026-140309-3").get("id"),
            Some(&json!("20261026-140309-3")),
            "the file names its own id"
        );
        assert_eq!(
            d.snapshot(&w.library_ports()).library_revision,
            3,
            "kept across New"
        );
    }

    #[test]
    fn an_unreadable_segment_is_skipped() {
        let w = World::default();
        let mut d = Dictation::default();
        let p = w.library_ports();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        d.resume(&p).unwrap();
        let job2 = d.pause(&p).unwrap().unwrap();
        w.files.put_segment(1, b"not a wav".to_vec());
        assert!(d.done(&p).unwrap().is_none(), "paused");
        let _: Snapshot = d.complete(w.run(&job), &p);
        let _: Snapshot = d.complete(w.run(&job2), &p);
        let audio = decode_wav(&w.files.read(&entry_path(ID, "audio.wav")).unwrap()).unwrap();
        assert_eq!(audio.len(), 16_000, "only the readable segment");
    }

    #[test]
    fn a_session_with_no_audio_kept_writes_no_wav() {
        let w = World::default();
        let mut d = Dictation::default();
        let p = w.library_ports();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        w.files.fail_write.set(true);
        let job = d.pause(&p).unwrap().unwrap();
        w.files.fail_write.set(false);
        assert!(d.done(&p).unwrap().is_none(), "paused");
        let _: Snapshot = d.complete(w.run(&job), &p);
        assert!(
            w.files.read(&entry_path(ID, "audio.wav")).is_err(),
            "no audio"
        );
        assert_eq!(
            entry_json(&w, ID).get("duration_ms"),
            Some(&json!(0)),
            "no duration"
        );
        let jobs = library_jobs(&w);
        assert_eq!(jobs.len(), 1, "a summary only: {jobs:?}");
        assert!(jobs.first().unwrap().contains("Summary"), "{jobs:?}");
    }

    #[test]
    fn a_failed_archive_keeps_the_segments() {
        for fail in ["write", "rename", "list"] {
            let w = World::default();
            let mut d = Dictation::default();
            let p = w.library_ports();
            d.new_session(&p).unwrap();
            d.record(&p).unwrap();
            let job = d.pause(&p).unwrap().unwrap();
            assert!(d.done(&p).unwrap().is_none(), "paused");
            match fail {
                "write" => w.files.fail_write.set(true),
                "rename" => w.files.fail_rename.set(true),
                _ => w.files.fail_list.set(true),
            }
            let s = d.complete(w.run(&job), &p);
            w.files.fail_write.set(false);
            w.files.fail_rename.set(false);
            w.files.fail_list.set(false);
            assert_eq!(w.files.segments(), 1, "{fail}: the segment stays");
            assert!(
                w.files.read(&entry_path(ID, "entry.json")).is_err(),
                "{fail}: no entry.json"
            );
            assert_eq!(s.library_revision, 0, "{fail}: not bumped");
            assert_eq!(s.phase, Phase::Finished, "{fail}: finished");
            assert_eq!(s.text, "segment 0", "{fail}: the text");
            assert_eq!(
                s.notice.as_deref(),
                Some("Copied to the clipboard."),
                "{fail}: the notice"
            );
            assert!(library_jobs(&w).is_empty(), "{fail}: nothing queued");
        }
    }

    #[test]
    fn with_summaries_off_only_the_encode_is_queued() {
        let w = World::default();
        put(&w, "settings.json", br#"{"summaries":false}"#);
        let mut d = Dictation::default();
        session(&w, &mut d, 1);
        let jobs = library_jobs(&w);
        assert_eq!(jobs.len(), 1, "one job: {jobs:?}");
        assert!(jobs.first().unwrap().contains("Encode"), "{jobs:?}");
    }

    fn library_ports_without_summarizer(w: &World) -> Ports<'_> {
        w.ports().with_library(Library {
            clock: &w.clock,
            encoder: &w.encoder,
            summarizer: None,
        })
    }

    fn job_kinds(w: &World) -> Vec<&'static str> {
        w.queue
            .jobs
            .borrow()
            .iter()
            .map(|j| {
                let debug = format!("{j:?}");
                if debug.starts_with("Job(Encode") {
                    "Encode"
                } else if debug.starts_with("Job(Summary") {
                    "Summary"
                } else {
                    "Other"
                }
            })
            .collect()
    }

    #[test]
    fn summary_queueing_requires_saved_setting_and_summarizer() {
        for (saved_summaries, with_summarizer, want) in [
            (true, true, &["Encode", "Summary"][..]),
            (true, false, &["Encode"][..]),
            (false, true, &["Encode"][..]),
            (false, false, &["Encode"][..]),
        ] {
            let w = World::default();
            put(
                &w,
                "settings.json",
                format!(r#"{{"summaries":{saved_summaries}}}"#).as_bytes(),
            );
            let p = if with_summarizer {
                w.library_ports()
            } else {
                library_ports_without_summarizer(&w)
            };
            let mut d = Dictation::default();
            d.new_session(&p).unwrap();
            d.record(&p).unwrap();
            w.transcriber
                .answers
                .borrow_mut()
                .push_back(Ok("Part 1.".to_string()));
            let transcribe = d.pause(&p).unwrap().unwrap();
            assert!(d.done(&p).unwrap().is_none(), "paused");
            let s = d.complete(w.run(&transcribe), &p);
            assert_eq!(
                s.phase,
                Phase::Finished,
                "summaries={saved_summaries} summarizer={with_summarizer}: finished"
            );
            assert_eq!(
                s.library_revision, 1,
                "summaries={saved_summaries} summarizer={with_summarizer}: archived"
            );
            assert_eq!(
                job_kinds(&w),
                want,
                "summaries={saved_summaries} summarizer={with_summarizer}: queued job kinds"
            );
            if saved_summaries && !with_summarizer {
                let encode = w.queue.jobs.borrow_mut().pop().unwrap();
                let before = d.snapshot(&p);
                let after = d.complete(w.run_with(&encode, &p), &p);
                assert_eq!(
                    after,
                    bumped(&before),
                    "an encode without a summarizer only relists the library"
                );
                assert_eq!(
                    *w.encoder.calls.borrow(),
                    [(
                        format!("library/{ID}/audio.wav"),
                        format!("library/{ID}/audio.m4a")
                    )],
                    "the encode paths"
                );
                assert!(
                    w.files.read(&entry_path(ID, "audio.wav")).is_err(),
                    "the wav is removed"
                );
            }
        }
    }

    #[test]
    fn an_empty_transcript_is_not_archived() {
        let w = World::default();
        let mut d = Dictation::default();
        let p = w.library_ports();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok(String::new()));
        let job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        let s = d.complete(w.run(&job), &p);
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert!(
            w.files
                .files
                .borrow()
                .keys()
                .all(|k| !k.starts_with("library/")),
            "nothing under library/"
        );
        assert_eq!(s.library_revision, 0, "not bumped");
        assert_eq!(w.files.segments(), 1, "the segment stays");
    }

    /// The queued library jobs, after one archived session.
    fn archived(w: &World) -> (Dictation, Job, Job) {
        let mut d = Dictation::default();
        session(w, &mut d, 1);
        let mut jobs = w.queue.jobs.borrow_mut();
        let summary = jobs.pop().unwrap();
        let encode = jobs.pop().unwrap();
        (d, encode, summary)
    }

    #[test]
    fn an_encode_replaces_the_wav() {
        let w = World::default();
        let (mut d, encode, _) = archived(&w);
        let before = d.snapshot(&w.library_ports());
        put(&w, &entry_path(ID, "audio.m4a"), b"m4a");
        let s = d.complete(w.run_with(&encode, &w.library_ports()), &w.library_ports());
        assert_eq!(
            s,
            bumped(&before),
            "an encode changes nothing in the session but relists the library"
        );
        assert_eq!(
            list(&w.files)
                .first()
                .and_then(|e| e.audio.clone())
                .as_deref(),
            Some("audio.m4a"),
            "the entry now names its m4a"
        );
        assert_eq!(
            *w.encoder.calls.borrow(),
            [(
                format!("library/{ID}/audio.wav"),
                format!("library/{ID}/audio.m4a")
            )],
            "the paths"
        );
        assert!(
            w.files.read(&entry_path(ID, "audio.wav")).is_err(),
            "the wav is gone"
        );
    }

    #[test]
    fn a_failed_encode_keeps_the_wav() {
        let w = World::default();
        let (mut d, encode, _) = archived(&w);
        w.encoder.fail.set(true);
        put(&w, &entry_path(ID, "audio.m4a"), b"partial");
        let before = d.snapshot(&w.library_ports());
        let s = d.complete(w.run_with(&encode, &w.library_ports()), &w.library_ports());
        assert_eq!(s, before, "a failed encode changes nothing in the session");
        assert!(
            w.files.read(&entry_path(ID, "audio.wav")).is_ok(),
            "the wav stays"
        );
        assert!(
            w.files.read(&entry_path(ID, "audio.m4a")).is_err(),
            "a partial m4a is removed"
        );
    }

    #[test]
    fn a_wav_that_cannot_be_removed_stays_beside_the_m4a() {
        let w = World::default();
        let (_, encode, _) = archived(&w);
        w.files.fail_remove.set(true);
        let _outcome = w.run_with(&encode, &w.library_ports());
        assert!(
            w.files.read(&entry_path(ID, "audio.wav")).is_ok(),
            "the wav stays"
        );
    }

    #[test]
    fn a_summary_replaces_the_excerpt() {
        let w = World::default();
        let (mut d, _, summary) = archived(&w);
        let mut entry = entry_json(&w, ID);
        let _: Option<Value> = entry
            .as_object_mut()
            .unwrap()
            .insert("x".to_string(), json!(1));
        put(
            &w,
            &entry_path(ID, "entry.json"),
            entry.to_string().as_bytes(),
        );
        w.summarizer
            .answers
            .borrow_mut()
            .push_back(Ok("\"A note about the board.\"".to_string()));
        let before = d.snapshot(&w.library_ports());
        let s = d.complete(w.run_with(&summary, &w.library_ports()), &w.library_ports());
        assert_eq!(
            *w.summarizer.transcripts.borrow(),
            ["Part 1."],
            "the transcript"
        );
        assert_eq!(
            entry_json(&w, ID),
            json!({
                "id": ID,
                "title": "2026-10-26 14:03:09",
                "summary": "A note about the board.",
                "summary_source": "ollama",
                "summary_model": "",
                "cleanup": "off",
                "duration_ms": 1000,
                "x": 1,
            }),
            "only the summary changed"
        );
        assert!(
            w.files.read(&entry_path(ID, "entry.json.partial")).is_err(),
            "no partial entry"
        );
        assert_eq!(
            s.library_revision,
            before.library_revision + 1,
            "the library changed"
        );
        assert_eq!(s.revision, before.revision + 1, "so did the snapshot");
    }

    #[test]
    fn a_summary_records_its_model_beside_the_other_keys() {
        let w = World::default();
        let (mut d, _, summary) = archived(&w);
        let before = entry_json(&w, ID);
        put(
            &w,
            "settings.json",
            br#"{"summaries":true,"summary_model":"gemma3:4b"}"#,
        );
        let _: Snapshot = d.complete(w.run_with(&summary, &w.library_ports()), &w.library_ports());
        let after = entry_json(&w, ID);
        let after = after.as_object().unwrap();
        assert_eq!(
            after.get("summary_model"),
            Some(&json!("gemma3:4b")),
            "the model"
        );
        for (key, value) in before.as_object().unwrap() {
            if key != "summary" && key != "summary_source" {
                assert_eq!(after.get(key), Some(value), "{key} kept");
            }
        }
        assert_eq!(*w.summarizer.models.borrow(), ["gemma3:4b"], "sent");
    }

    #[test]
    fn a_summary_keeps_the_cleanup_keys() {
        let w = World::default();
        let (mut d, _, summary) = archived(&w);
        let mut entry = entry_json(&w, ID);
        let _: Option<Value> = entry
            .as_object_mut()
            .unwrap()
            .insert("cleanup_error".to_string(), json!("down"));
        put(
            &w,
            &entry_path(ID, "entry.json"),
            entry.to_string().as_bytes(),
        );
        let _: Snapshot = d.complete(w.run_with(&summary, &w.library_ports()), &w.library_ports());
        let after = entry_json(&w, ID);
        assert_eq!(
            after.get("summary_source"),
            Some(&json!("ollama")),
            "summarized"
        );
        assert_eq!(after.get("cleanup"), Some(&json!("off")), "cleanup kept");
        assert_eq!(
            after.get("cleanup_error"),
            Some(&json!("down")),
            "cleanup_error kept"
        );
    }

    #[test]
    fn a_failed_summary_keeps_the_excerpt() {
        for answer in [
            Err("connection refused".to_string()),
            Ok(String::new()),
            Ok("\"\"".to_string()),
        ] {
            let w = World::default();
            let (mut d, _, summary) = archived(&w);
            let original = w.files.read(&entry_path(ID, "entry.json")).unwrap();
            w.summarizer.answers.borrow_mut().push_back(answer.clone());
            let before = d.snapshot(&w.library_ports());
            let s = d.complete(w.run_with(&summary, &w.library_ports()), &w.library_ports());
            assert_eq!(s, before, "{answer:?}: nothing changed");
            assert_eq!(
                w.files.read(&entry_path(ID, "entry.json")).unwrap(),
                original,
                "{answer:?}: the entry is untouched"
            );
        }
    }

    #[test]
    fn a_summary_without_a_summarizer_fails_and_keeps_the_entry() {
        let w = World::default();
        let (mut d, _, summary) = archived(&w);
        let original = w.files.read(&entry_path(ID, "entry.json")).unwrap();
        let p = library_ports_without_summarizer(&w);
        let before = d.snapshot(&p);
        let outcome = w.run_with(&summary, &p);
        assert_eq!(
            format!("{outcome:?}"),
            r#"Outcome { mark: Summary, result: Err("the library summarizer is unavailable") }"#,
            "missing summarizer error"
        );
        let after = d.complete(outcome, &p);
        assert_eq!(after, before, "nothing changed");
        assert_eq!(
            after.library_revision, before.library_revision,
            "library revision unchanged"
        );
        assert_eq!(
            w.files.read(&entry_path(ID, "entry.json")).unwrap(),
            original,
            "the entry is untouched"
        );
        assert!(
            w.summarizer.transcripts.borrow().is_empty(),
            "no summarizer call"
        );
    }

    #[test]
    fn a_summary_that_cannot_be_written_keeps_the_entry() {
        for (fail, entry) in [
            ("read", None),
            ("write", None),
            ("rename", None),
            ("none", Some(&b"[1]"[..])),
            ("none", Some(b"not json")),
        ] {
            let w = World::default();
            let (mut d, _, summary) = archived(&w);
            if let Some(bytes) = entry {
                put(&w, &entry_path(ID, "entry.json"), bytes);
            }
            let original = w.files.read(&entry_path(ID, "entry.json")).unwrap();
            match fail {
                "read" => w.files.fail_read.set(true),
                "write" => w.files.fail_write.set(true),
                "rename" => w.files.fail_rename.set(true),
                _ => {}
            }
            let before = d.snapshot(&w.library_ports());
            let s = d.complete(w.run_with(&summary, &w.library_ports()), &w.library_ports());
            w.files.fail_read.set(false);
            assert_eq!(s, before, "{fail} {entry:?}: nothing changed");
            assert_eq!(
                w.files.read(&entry_path(ID, "entry.json")).unwrap(),
                original,
                "{fail} {entry:?}: the entry is untouched"
            );
        }
    }

    #[test]
    fn a_summary_after_new_still_updates_its_entry() {
        let w = World::default();
        let (mut d, _, summary) = archived(&w);
        let p = w.library_ports();
        d.new_session(&p).unwrap();
        let before = d.snapshot(&p);
        let s = d.complete(w.run_with(&summary, &p), &p);
        assert_eq!(
            list(&w.files),
            [heard(ID, "2026-10-26 14:03:09", "A summary.", "audio.wav")],
            "the entry is summarized"
        );
        assert_eq!(s.library_revision, before.library_revision + 1, "bumped");
        assert_eq!(s.phase, Phase::Ready, "the new session is untouched");
    }

    #[test]
    fn library_jobs_without_the_library_do_nothing() {
        let w = World::default();
        let (mut d, encode, summary) = archived(&w);
        let before = d.snapshot(&w.ports());
        for job in [&encode, &summary] {
            let s = d.complete(w.run(job), &w.ports());
            assert_eq!(s, before, "{job:?}: nothing changed");
        }
        assert!(w.encoder.calls.borrow().is_empty(), "no encode");
        assert!(w.summarizer.transcripts.borrow().is_empty(), "no summary");
        assert_eq!(
            entry_json(&w, ID).get("summary_source"),
            Some(&json!("excerpt")),
            "the excerpt stays"
        );
    }

    #[test]
    fn the_clock_is_read_once_per_session() {
        let w = World::default();
        w.clock.script(&[at(9, 0, 0), at(9, 0, 1), at(9, 0, 2)]);
        let mut d = Dictation::default();
        session(&w, &mut d, 3);
        assert_eq!(ids(&w), ["20261026-090000"], "titled at the first Record");
    }

    #[test]
    fn library_jobs_for_an_id_outside_the_library_do_nothing() {
        let w = World::default();
        // A clock past year 9999 gives an id that is not an entry's.
        w.clock.script(&[LocalTime {
            year: 10_000,
            ..at(9, 0, 0)
        }]);
        let (mut d, encode, summary) = archived(&w);
        let before = d.snapshot(&w.library_ports());
        for job in [&encode, &summary] {
            let s = d.complete(w.run_with(job, &w.library_ports()), &w.library_ports());
            assert_eq!(s, before, "{job:?}: nothing changed");
        }
        assert!(w.encoder.calls.borrow().is_empty(), "no encode");
        assert!(w.summarizer.transcripts.borrow().is_empty(), "no summary");
    }

    fn library_files(w: &World) -> Vec<String> {
        w.files
            .files
            .borrow()
            .keys()
            .filter(|k| k.starts_with("library/"))
            .cloned()
            .collect()
    }

    #[test]
    fn deleting_moves_an_entry_to_the_trash() {
        let w = World::default();
        let (mut d, _, _) = archived(&w);
        let before = d.snapshot(&w.library_ports());
        assert_eq!(d.delete_entry(ID, &w.library_ports()), Ok(()), "deleted");
        assert_eq!(
            *w.files.moved.borrow(),
            [(format!("library/{ID}"), format!("library-trash/{ID}"))],
            "held for Undo"
        );
        assert!(w.files.trashed.borrow().is_empty(), "not in the Trash yet");
        assert_eq!(ids(&w), Vec::<String>::new(), "no longer listed");
        assert_eq!(
            library_files(&w),
            Vec::<String>::new(),
            "nothing left behind"
        );
        let s = d.snapshot(&w.library_ports());
        assert_eq!(s.library_revision, before.library_revision + 1, "relisted");
        assert_eq!(s.revision, before.revision + 1, "a new snapshot");
        assert_eq!(
            Snapshot {
                revision: before.revision,
                library_revision: before.library_revision,
                ..s
            },
            before,
            "the session is untouched"
        );
    }

    #[test]
    fn only_a_listed_entry_is_deleted() {
        let w = World::default();
        let (mut d, _, _) = archived(&w);
        put(
            &w,
            "library/20261026-150000/transcript.txt",
            b"no entry.json",
        );
        put(&w, "segments/entry.json", b"{}");
        let files = library_files(&w);
        let before = d.snapshot(&w.library_ports());
        for id in [
            "../segments",
            "segments",
            "20261026-150000",
            "20261026-160000",
            "",
        ] {
            assert_eq!(
                d.delete_entry(id, &w.library_ports()),
                Err(DictationError::NotInLibrary),
                "{id:?}"
            );
        }
        assert!(w.files.trashed.borrow().is_empty(), "nothing trashed");
        assert_eq!(library_files(&w), files, "nothing moved");
        assert_eq!(d.snapshot(&w.library_ports()), before, "not bumped");
    }

    #[test]
    fn with_the_library_off_nothing_is_deleted() {
        let w = World::default();
        let (mut d, _, _) = archived(&w);
        let before = d.snapshot(&w.ports());
        assert_eq!(
            d.delete_entry(ID, &w.ports()),
            Err(DictationError::NotInLibrary),
            "library off"
        );
        assert!(w.files.trashed.borrow().is_empty(), "nothing trashed");
        assert_eq!(ids(&w), [ID], "still listed");
        assert_eq!(d.snapshot(&w.ports()), before, "not bumped");
    }

    #[test]
    fn a_failed_trash_keeps_the_entry() {
        let w = World::default();
        let (mut d, _, _) = archived(&w);
        w.files.fail_move.set(true);
        let before = d.snapshot(&w.library_ports());
        let e = d.delete_entry(ID, &w.library_ports()).unwrap_err();
        assert_eq!(
            e.to_string(),
            "Could not move the recording to the Trash: the folder is in use",
            "the reason"
        );
        assert_eq!(ids(&w), [ID], "still listed");
        assert_eq!(d.snapshot(&w.library_ports()), before, "not bumped");
    }

    #[test]
    fn library_jobs_for_a_deleted_entry_leave_nothing_behind() {
        let w = World::default();
        let (mut d, encode, summary) = archived(&w);
        assert_eq!(d.delete_entry(ID, &w.library_ports()), Ok(()), "deleted");
        w.encoder.fail.set(true);
        w.summarizer
            .answers
            .borrow_mut()
            .push_back(Ok("A note.".to_string()));
        let before = d.snapshot(&w.library_ports());
        for job in [&encode, &summary] {
            let s = d.complete(w.run_with(job, &w.library_ports()), &w.library_ports());
            assert_eq!(s, before, "{job:?}: nothing changed");
        }
        assert_eq!(
            library_files(&w),
            Vec::<String>::new(),
            "no folder made again"
        );
    }

    #[test]
    fn delete_entry_is_an_action_legal_while_recording() {
        let w = World::default();
        let (mut d, _, _) = archived(&w);
        let p = w.library_ports();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let before = d.snapshot(&p);
        let s = d.apply(Action::DeleteEntry, ID, &p).unwrap();
        assert_eq!(s.phase, Phase::Recording, "still recording");
        assert_eq!(s.library_revision, before.library_revision + 1, "relisted");
        assert!(s.revision > before.revision, "a newer snapshot");
        assert_eq!(ids(&w), Vec::<String>::new(), "deleted");
        assert_eq!(
            d.apply(Action::DeleteEntry, ID, &p),
            Err(DictationError::NotInLibrary),
            "gone"
        );
        assert_eq!(
            DictationError::NotInLibrary.to_string(),
            "That recording is no longer in the library.",
            "the sentence"
        );
    }

    fn rename_text(id: &str, name: &str) -> String {
        json!({"id": id, "name": name}).to_string()
    }

    fn export_text(id: &str, path: &str) -> String {
        json!({"id": id, "path": path}).to_string()
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(
            clean_name("  Board\n\t notes  ").as_deref(),
            Some("Board notes"),
            "one line"
        );
        assert_eq!(
            clean_name("\"Quoted\"").as_deref(),
            Some("\"Quoted\""),
            "quotes kept"
        );
        assert_eq!(clean_name(" \n "), None, "blank");
        assert_eq!(clean_name(""), None, "empty");
    }

    #[test]
    fn renaming_names_an_entry_for_good() {
        let w = World::default();
        let (mut d, _, summary) = archived(&w);
        let original = entry_json(&w, ID);
        let before = d.snapshot(&w.library_ports());
        let s = d
            .apply(
                Action::RenameEntry,
                &rename_text(ID, "  Board\n notes "),
                &w.library_ports(),
            )
            .unwrap();
        assert_eq!(s.library_revision, before.library_revision + 1, "relisted");
        assert!(s.revision > before.revision, "a newer snapshot");
        assert_eq!(
            Snapshot {
                revision: before.revision,
                library_revision: before.library_revision,
                ..s.clone()
            },
            before,
            "the session is untouched"
        );
        let mut want = original.as_object().unwrap().clone();
        let _: Option<Value> = want.insert("summary".to_string(), json!("Board notes"));
        let _: Option<Value> = want.insert("summary_source".to_string(), json!("user"));
        assert_eq!(entry_json(&w, ID), Value::Object(want), "only the name");
        assert!(
            w.files.read(&entry_path(ID, "entry.json.partial")).is_err(),
            "no partial entry"
        );
        assert_eq!(
            list(&w.files),
            [heard(ID, "2026-10-26 14:03:09", "Board notes", "audio.wav")],
            "listed by its name"
        );
        w.summarizer
            .answers
            .borrow_mut()
            .push_back(Ok("A note from the model.".to_string()));
        let after = d.complete(w.run_with(&summary, &w.library_ports()), &w.library_ports());
        assert_eq!(after, s, "a later summary changes nothing");
        assert_eq!(
            entry_json(&w, ID).get("summary"),
            Some(&json!("Board notes")),
            "the name stays"
        );
        assert_eq!(
            entry_json(&w, ID).get("summary_source"),
            Some(&json!("user")),
            "named by the user"
        );
    }

    #[test]
    fn a_rename_needs_a_request_a_name_and_a_listed_entry() {
        let w = World::default();
        let (mut d, _, _) = archived(&w);
        put(
            &w,
            "library/20261026-150000/transcript.txt",
            b"no entry.json",
        );
        let original = entry_json(&w, ID);
        let before = d.snapshot(&w.library_ports());
        for (text, want) in [
            (
                "not json".to_string(),
                DictationError::BadRequest(Action::RenameEntry),
            ),
            (
                json!({"id": ID}).to_string(),
                DictationError::BadRequest(Action::RenameEntry),
            ),
            (
                json!({"id": ID, "name": "x", "extra": 1}).to_string(),
                DictationError::BadRequest(Action::RenameEntry),
            ),
            (rename_text(ID, " \n "), DictationError::EmptyName),
            (
                rename_text("../segments", "x"),
                DictationError::NotInLibrary,
            ),
            (
                rename_text("20261026-150000", "x"),
                DictationError::NotInLibrary,
            ),
            (
                rename_text("20261026-160000", "x"),
                DictationError::NotInLibrary,
            ),
        ] {
            assert_eq!(
                d.apply(Action::RenameEntry, &text, &w.library_ports()),
                Err(want),
                "{text}"
            );
        }
        assert_eq!(
            d.apply(Action::RenameEntry, &rename_text(ID, "x"), &w.ports()),
            Err(DictationError::NotInLibrary),
            "library off"
        );
        assert_eq!(entry_json(&w, ID), original, "untouched");
        assert_eq!(d.snapshot(&w.library_ports()), before, "not bumped");
        assert_eq!(
            DictationError::BadRequest(Action::RenameEntry).to_string(),
            "That request to rename the recording is not valid.",
            "bad request sentence"
        );
        assert_eq!(
            DictationError::EmptyName.to_string(),
            "A recording needs a name.",
            "empty sentence"
        );
    }

    #[test]
    fn a_failed_rename_keeps_the_entry() {
        let w = World::default();
        let (mut d, _, _) = archived(&w);
        let original = entry_json(&w, ID);
        let before = d.snapshot(&w.library_ports());
        w.files.fail_rename.set(true);
        let e = d
            .rename_entry(&rename_text(ID, "Board notes"), &w.library_ports())
            .unwrap_err();
        assert!(
            e.to_string()
                .starts_with("Could not rename the recording: "),
            "{e}"
        );
        assert!(matches!(e, DictationError::Rename(_)), "{e:?}");
        assert_eq!(entry_json(&w, ID), original, "untouched");
        assert_eq!(d.snapshot(&w.library_ports()), before, "not bumped");
    }

    #[test]
    fn a_rename_keeps_a_model_summary_written_before_it_out() {
        let w = World::default();
        let (mut d, _, summary) = archived(&w);
        let _: Snapshot = d.complete(w.run_with(&summary, &w.library_ports()), &w.library_ports());
        assert_eq!(
            entry_json(&w, ID).get("summary_source"),
            Some(&json!("ollama")),
            "summarized first"
        );
        d.rename_entry(&rename_text(ID, "Mine"), &w.library_ports())
            .unwrap();
        let after = entry_json(&w, ID);
        assert_eq!(after.get("summary"), Some(&json!("Mine")), "renamed");
        assert_eq!(after.get("summary_source"), Some(&json!("user")), "user");
    }

    fn search_world() -> World {
        let w = World::default();
        put_entry(
            &w,
            "20261026-090000",
            "2026-10-26 09:00:00",
            "Budget review",
        );
        put(
            &w,
            &entry_path("20261026-090000", "transcript.txt"),
            b"We went over the numbers.",
        );
        put_entry(&w, "20261026-100000", "2026-10-26 10:00:00", "Standup");
        put(
            &w,
            &entry_path("20261026-100000", "transcript.txt"),
            b"The BUDGET is\nfine for   next quarter.",
        );
        put_entry(&w, "20261026-110000", "2026-10-26 11:00:00", "Lunch");
        w
    }

    fn found(w: &World, query: &str) -> Vec<String> {
        search(&w.files, query).into_iter().map(|e| e.id).collect()
    }

    #[test]
    fn search_matches_summaries_and_transcripts_ignoring_case_and_spacing() {
        let w = search_world();
        assert_eq!(
            found(&w, "  "),
            ["20261026-110000", "20261026-100000", "20261026-090000"],
            "blank lists all, newest first"
        );
        assert_eq!(found(&w, ""), found(&w, "  "), "empty too");
        assert_eq!(
            found(&w, "budget"),
            ["20261026-100000", "20261026-090000"],
            "summary or transcript"
        );
        assert_eq!(found(&w, "LUNCH"), ["20261026-110000"], "summary, any case");
        assert_eq!(
            found(&w, " is  fine\tfor "),
            ["20261026-100000"],
            "transcript, whitespace runs as one space"
        );
        assert_eq!(found(&w, "numbers"), ["20261026-090000"], "transcript only");
        assert_eq!(found(&w, "nowhere"), Vec::<String>::new(), "no match");
        assert_eq!(
            search(&w.files, "lunch"),
            [entry("20261026-110000", "2026-10-26 11:00:00", "Lunch")],
            "the entries as listed"
        );
    }

    #[test]
    fn a_summary_match_reads_no_transcript() {
        let w = search_world();
        w.files.reads.borrow_mut().clear();
        assert_eq!(found(&w, "standup"), ["20261026-100000"], "found");
        let transcripts: Vec<String> = w
            .files
            .reads
            .borrow()
            .iter()
            .filter(|p| p.ends_with("transcript.txt"))
            .cloned()
            .collect();
        assert_eq!(
            transcripts,
            [
                entry_path("20261026-110000", "transcript.txt"),
                entry_path("20261026-090000", "transcript.txt"),
            ],
            "only the entries whose summary did not match"
        );
    }

    #[test]
    fn markdown_is_the_name_then_the_transcript() {
        let w = World::default();
        put_entry(
            &w,
            "20261026-090000",
            "2026-10-26 09:00:00",
            "Budget review",
        );
        put(
            &w,
            &entry_path("20261026-090000", "transcript.txt"),
            b"First line.\n\nSecond line. \n\n",
        );
        assert_eq!(
            markdown(&w.files, "20261026-090000").as_deref(),
            Some("# Budget review\n\nFirst line.\n\nSecond line.\n"),
            "heading, blank line, transcript"
        );
        put_entry(
            &w,
            "20261026-100000",
            "2026-10-26 10:00:00",
            "No transcript",
        );
        put(
            &w,
            "library/segments/entry.json",
            br#"{"title":"t","summary":"s"}"#,
        );
        put(&w, "library/segments/transcript.txt", b"x");
        for id in [
            "20261026-100000",
            "20261026-110000",
            "segments",
            "../segments",
        ] {
            assert_eq!(markdown(&w.files, id), None, "{id}");
        }
    }

    #[test]
    fn exporting_writes_the_markdown_where_asked() {
        let w = World::default();
        let (mut d, _, _) = archived(&w);
        let before = d.snapshot(&w.library_ports());
        let s = d
            .apply(
                Action::ExportEntry,
                &export_text(ID, "/Users/me/Notes/Part.MD"),
                &w.library_ports(),
            )
            .unwrap();
        assert_eq!(
            w.files.read("/Users/me/Notes/Part.MD").unwrap(),
            b"# Part 1.\n\nPart 1.\n",
            "the markdown"
        );
        assert_eq!(s.revision, before.revision + 1, "a new snapshot");
        assert_eq!(
            Snapshot {
                revision: before.revision,
                ..s
            },
            before,
            "nothing else changed, the library included"
        );
    }

    #[test]
    fn an_export_needs_a_request_a_markdown_path_and_a_listed_entry() {
        let w = World::default();
        let (mut d, _, _) = archived(&w);
        let files = w.files.files.borrow().clone();
        let before = d.snapshot(&w.library_ports());
        for (text, want) in [
            (
                "{}".to_string(),
                DictationError::BadRequest(Action::ExportEntry),
            ),
            (export_text(ID, "Notes/x.md"), DictationError::ExportPath),
            (
                export_text(ID, "/Users/me/x.txt"),
                DictationError::ExportPath,
            ),
            (
                export_text(ID, "/Users/me/x.md.txt"),
                DictationError::ExportPath,
            ),
            (
                export_text("20261026-160000", "/Users/me/x.md"),
                DictationError::NotInLibrary,
            ),
            (
                export_text("../segments", "/Users/me/x.md"),
                DictationError::NotInLibrary,
            ),
        ] {
            assert_eq!(
                d.apply(Action::ExportEntry, &text, &w.library_ports()),
                Err(want),
                "{text}"
            );
        }
        assert_eq!(
            d.apply(
                Action::ExportEntry,
                &export_text(ID, "/Users/me/x.md"),
                &w.ports()
            ),
            Err(DictationError::NotInLibrary),
            "library off"
        );
        assert_eq!(*w.files.files.borrow(), files, "nothing written");
        assert_eq!(d.snapshot(&w.library_ports()), before, "not bumped");
        w.files.fail_write.set(true);
        let e = d
            .apply(
                Action::ExportEntry,
                &export_text(ID, "/Users/me/x.md"),
                &w.library_ports(),
            )
            .unwrap_err();
        assert!(matches!(e, DictationError::Export(_)), "{e:?}");
        assert!(
            e.to_string()
                .starts_with("Could not export the recording: "),
            "{e}"
        );
        assert_eq!(
            DictationError::ExportPath.to_string(),
            "A recording is exported to a Markdown file (.md).",
            "path sentence"
        );
        assert_eq!(
            DictationError::BadRequest(Action::ExportEntry).to_string(),
            "That request to export the recording is not valid.",
            "bad request sentence"
        );
    }

    #[test]
    fn revealing_shows_the_entry_folder() {
        let w = World::default();
        let (mut d, _, _) = archived(&w);
        let before = d.snapshot(&w.library_ports());
        let s = d
            .apply(Action::RevealEntry, ID, &w.library_ports())
            .unwrap();
        assert_eq!(
            *w.files.revealed.borrow(),
            [format!("library/{ID}")],
            "the folder"
        );
        assert_eq!(
            Snapshot {
                revision: before.revision,
                ..s
            },
            before,
            "nothing else changed"
        );
        put(
            &w,
            "library/20261026-150000/transcript.txt",
            b"no entry.json",
        );
        for id in ["20261026-150000", "20261026-160000", "../segments", ""] {
            assert_eq!(
                d.apply(Action::RevealEntry, id, &w.library_ports()),
                Err(DictationError::NotInLibrary),
                "{id:?}"
            );
        }
        assert_eq!(
            d.apply(Action::RevealEntry, ID, &w.ports()),
            Err(DictationError::NotInLibrary),
            "library off"
        );
        w.files.fail_reveal.set(true);
        assert_eq!(
            d.apply(Action::RevealEntry, ID, &w.library_ports())
                .unwrap_err()
                .to_string(),
            "Could not show the recording in the Finder: the Finder is unavailable",
            "the reason"
        );
        assert_eq!(w.files.revealed.borrow().len(), 1, "once");
    }

    #[test]
    fn rename_export_and_reveal_are_legal_while_recording() {
        let w = World::default();
        let (mut d, _, _) = archived(&w);
        let p = w.library_ports();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        for (action, text) in [
            (Action::RenameEntry, rename_text(ID, "Mine")),
            (Action::ExportEntry, export_text(ID, "/Users/me/x.md")),
            (Action::RevealEntry, ID.to_string()),
        ] {
            let s = d.apply(action, &text, &p).unwrap();
            assert_eq!(s.phase, Phase::Recording, "{action:?}: still recording");
        }
    }
}
