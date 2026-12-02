//! Deleting recordings: the hold that makes Undo possible, deleting several
//! at once, Undo itself, the hold going on to the Trash, and the automatic
//! clearing of old recordings.

#[expect(dead_code, reason = "these tests need no segment or glossary helpers")]
mod common;

#[cfg(test)]
mod tests {
    use scriber_core::dictation::{Dictation, DictationError, Job};
    use scriber_core::library::{
        HOLDING, entry_path, expired, held, held_folder, list, title, title_seconds,
    };
    use scriber_core::model::{Action, Phase, Snapshot};
    use scriber_core::ports::{Files as _, LocalTime, PortError};
    use scriber_core::settings::{TRASH_AFTER_DAYS, load, save};
    use serde_json::json;

    use crate::common::{World, at};

    const A: &str = "20261026-090000";
    const B: &str = "20261026-100000";
    const C: &str = "20261026-110000";

    fn put(w: &World, path: &str, bytes: &[u8]) {
        w.files.write(path, bytes).unwrap();
    }

    fn put_entry(w: &World, id: &str, title: &str) {
        let json = json!({"id": id, "title": title, "summary": format!("about {id}")});
        put(
            w,
            &entry_path(id, "entry.json"),
            json.to_string().as_bytes(),
        );
        put(w, &entry_path(id, "transcript.txt"), b"words");
    }

    /// Entries A, B and C, at 09:00, 10:00 and 11:00 on 2026-10-26.
    fn three(w: &World) {
        put_entry(w, A, "2026-10-26 09:00:00");
        put_entry(w, B, "2026-10-26 10:00:00");
        put_entry(w, C, "2026-10-26 11:00:00");
    }

    fn ids(w: &World) -> Vec<String> {
        list(&w.files).into_iter().map(|e| e.id).collect()
    }

    fn json_ids(ids: &[&str]) -> String {
        serde_json::to_string(ids).unwrap()
    }

    fn keys(w: &World, prefix: &str) -> Vec<String> {
        w.files
            .files
            .borrow()
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect()
    }

    /// The same snapshot with its revisions taken from `before`.
    fn revisions_of(before: &Snapshot, s: &Snapshot) -> Snapshot {
        Snapshot {
            revision: before.revision,
            library_revision: before.library_revision,
            ..s.clone()
        }
    }

    // ---- moments ------------------------------------------------------------

    fn secs(title: &str) -> i64 {
        title_seconds(title).unwrap_or_else(|| panic!("{title} is a moment"))
    }

    #[test]
    fn a_title_is_a_moment_only_in_its_exact_shape() {
        for good in [
            "2026-10-26 14:03:09",
            "0001-01-01 00:00:00",
            "9999-12-31 23:59:59",
            "2026-02-31 00:00:00",
        ] {
            assert!(title_seconds(good).is_some(), "{good}");
        }
        for bad in [
            "",
            "2026-10-26",
            "2026-10-26T14:03:09",
            "2026-10-26 14:03",
            "2026-10-26 14:03:09:00",
            "2026-10 14:03:09",
            "2026-10-26-01 14:03:09",
            "26-10-26 14:03:09",
            "2026-1-26 14:03:09",
            "2026-10-6 14:03:09",
            "2026-10-26 4:03:09",
            "2026-10-26 14:3:09",
            "2026-10-26 14:03:9",
            "2026-1a-26 14:03:09",
            "+026-10-26 14:03:09",
            "2026-00-26 14:03:09",
            "2026-13-26 14:03:09",
            "2026-10-00 14:03:09",
            "2026-10-32 14:03:09",
            "2026-10-26 24:00:00",
            "2026-10-26 14:60:00",
            "2026-10-26 14:03:60",
            "2026-10-26 14:03:09 ",
        ] {
            assert_eq!(title_seconds(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn moments_count_real_calendar_seconds() {
        let gap = |later: &str, earlier: &str| secs(later) - secs(earlier);
        assert_eq!(
            gap("2026-10-26 14:03:10", "2026-10-26 14:03:09"),
            1,
            "a second"
        );
        assert_eq!(
            gap("2026-10-26 14:04:00", "2026-10-26 14:03:00"),
            60,
            "a minute"
        );
        assert_eq!(
            gap("2026-10-26 15:00:00", "2026-10-26 14:00:00"),
            3_600,
            "an hour"
        );
        assert_eq!(
            gap("2026-10-27 00:00:00", "2026-10-26 00:00:00"),
            86_400,
            "a day"
        );
        let month_days = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        for (i, days) in month_days.iter().enumerate() {
            let month = i + 1;
            let start = format!("2026-{month:02}-01 00:00:00");
            let next = if month == 12 {
                "2027-01-01 00:00:00".to_string()
            } else {
                format!("2026-{:02}-01 00:00:00", month + 1)
            };
            assert_eq!(gap(&next, &start), days * 86_400, "month {month}");
        }
        let year = |y: i32| {
            gap(
                &format!("{}-01-01 00:00:00", y + 1),
                &format!("{y}-01-01 00:00:00"),
            ) / 86_400
        };
        assert_eq!(year(2026), 365, "a common year");
        assert_eq!(year(2024), 366, "a leap year");
        assert_eq!(year(1900), 365, "a century is common");
        assert_eq!(year(2000), 366, "every fourth century leaps");
        assert_eq!(year(2100), 365, "2100 does not");
        let feb = |y: i32| {
            gap(
                &format!("{y}-03-01 00:00:00"),
                &format!("{y}-02-28 00:00:00"),
            ) / 86_400
        };
        assert_eq!(feb(2024), 2, "29 February 2024");
        assert_eq!(feb(2023), 1, "no 29 February 2023");
        assert_eq!(feb(2000), 2, "29 February 2000");
        assert_eq!(feb(1900), 1, "no 29 February 1900");
        assert_eq!(
            gap("2000-03-10 00:00:00", "1999-12-31 00:00:00"),
            70 * 86_400,
            "across a 400-year boundary"
        );
        assert_eq!(
            gap("2027-01-01 00:00:00", "2026-01-01 00:00:00")
                + gap("2026-01-01 00:00:00", "1026-01-01 00:00:00"),
            gap("2027-01-01 00:00:00", "1026-01-01 00:00:00"),
            "consistent over a thousand years"
        );
        assert_eq!(
            gap("2026-01-01 00:00:00", "1026-01-01 00:00:00"),
            365_243 * 86_400,
            "a thousand years of the Gregorian calendar"
        );
    }

    #[test]
    fn an_entry_expires_a_second_after_its_cutoff() {
        let w = World::default();
        let now = at(14, 3, 9);
        put_entry(&w, "20260926-140309", "2026-09-26 14:03:09");
        put_entry(&w, "20260926-140308", "2026-09-26 14:03:08");
        put_entry(&w, "20260801-000000", "2026-08-01 00:00:00");
        put_entry(&w, "20261026-000000", "2026-10-26 00:00:00");
        put_entry(&w, "20200101-000000", "not a moment");
        assert_eq!(
            expired(&w.files, &now, 30),
            ["20260926-140308", "20260801-000000"],
            "older than 30 days, newest first; exactly 30 days and a bad title stay"
        );
        assert_eq!(
            expired(&w.files, &now, 90),
            Vec::<String>::new(),
            "nothing is 90 days old"
        );
        assert_eq!(
            expired(&w.files, &LocalTime { year: 2027, ..now }, 365),
            [
                "20261026-000000",
                "20260926-140309",
                "20260926-140308",
                "20260801-000000"
            ],
            "a year on, by days"
        );
        let unreadable = LocalTime { month: 13, ..now };
        assert_eq!(
            expired(&w.files, &unreadable, 30),
            Vec::<String>::new(),
            "a clock that is not a moment clears nothing"
        );
        assert_eq!(
            expired(&w.files, &now, u64::MAX),
            Vec::<String>::new(),
            "a span too long for the calendar clears nothing"
        );
    }

    // ---- the hold -----------------------------------------------------------

    #[test]
    fn a_delete_holds_the_entry_whole_and_lists_it_no_more() {
        let w = World::default();
        three(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        let before = d.snapshot(&p);
        let s = d.apply(Action::DeleteEntry, B, &p).unwrap();
        assert_eq!(ids(&w), [C, A], "B no longer lists");
        assert_eq!(
            keys(&w, HOLDING),
            [
                format!("{HOLDING}/{B}/entry.json"),
                format!("{HOLDING}/{B}/transcript.txt")
            ],
            "held whole"
        );
        assert_eq!(held(&w.files), [B], "held");
        assert_eq!(held_folder(B), format!("library-trash/{B}"), "where");
        assert!(w.files.trashed.borrow().is_empty(), "not in the Trash yet");
        assert_eq!(s.library_revision, before.library_revision + 1, "relisted");
        assert_eq!(
            s.revision,
            before.revision + 2,
            "bumped for the library and the action"
        );
        assert_eq!(
            revisions_of(&before, &s),
            before,
            "the session is untouched"
        );
    }

    #[test]
    fn several_entries_are_checked_first_and_then_each_moved_once() {
        let w = World::default();
        three(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        let s = d
            .apply(Action::DeleteEntries, &json_ids(&[C, A, C]), &p)
            .unwrap();
        assert_eq!(ids(&w), [B], "C and A are gone");
        assert_eq!(
            *w.files.moved.borrow(),
            [
                (format!("library/{C}"), format!("{HOLDING}/{C}")),
                (format!("library/{A}"), format!("{HOLDING}/{A}")),
            ],
            "exactly the checked ids, each once, in order"
        );
        assert_eq!(s.library_revision, 1, "one relisting");
        assert_eq!(s.revision, 2, "and one action");
    }

    #[test]
    fn one_id_the_library_does_not_list_refuses_the_whole_delete() {
        let w = World::default();
        three(&w);
        put(
            &w,
            "library/20261026-120000/transcript.txt",
            b"no entry.json",
        );
        let mut d = Dictation::default();
        let p = w.library_ports();
        let before = d.snapshot(&p);
        for text in [
            json_ids(&[A, "20261026-120000"]),
            json_ids(&[A, "../segments"]),
            json_ids(&["20261026-130000", A]),
        ] {
            assert_eq!(
                d.apply(Action::DeleteEntries, &text, &p),
                Err(DictationError::NotInLibrary),
                "{text}"
            );
        }
        assert_eq!(ids(&w), [C, B, A], "nothing moved");
        assert!(w.files.moved.borrow().is_empty(), "nothing held");
        assert_eq!(d.snapshot(&p), before, "nothing bumped");
        let off = w.ports();
        assert_eq!(
            d.apply(Action::DeleteEntries, &json_ids(&[A]), &off),
            Err(DictationError::NotInLibrary),
            "the library off"
        );
        assert_eq!(ids(&w), [C, B, A], "still nothing moved");
    }

    #[test]
    fn a_delete_that_is_not_a_list_of_ids_is_a_bad_request() {
        let w = World::default();
        three(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        for text in ["", A, "[]", r#"{"ids":[]}"#, "[1]", r#"["a",null]"#] {
            assert_eq!(
                d.apply(Action::DeleteEntries, text, &p),
                Err(DictationError::BadRequest(Action::DeleteEntries)),
                "{text:?}"
            );
        }
        assert_eq!(
            DictationError::BadRequest(Action::DeleteEntries).to_string(),
            "That request to delete the recordings is not valid.",
            "the sentence"
        );
        assert_eq!(ids(&w), [C, B, A], "nothing moved");
    }

    #[test]
    fn a_delete_that_moves_some_says_how_many_and_holds_them() {
        let w = World::default();
        three(&w);
        *w.files.fail_move_suffix.borrow_mut() = Some(B.to_string());
        let mut d = Dictation::default();
        let p = w.library_ports();
        let before = d.snapshot(&p);
        let partly = d
            .apply(Action::DeleteEntries, &json_ids(&[A, B, C]), &p)
            .unwrap_err();
        assert_eq!(
            partly,
            DictationError::PartlyTrashed {
                moved: 2,
                of: 3,
                reason: PortError("the folder is in use".to_string())
            },
            "partly"
        );
        assert_eq!(
            partly.to_string(),
            "Moved 2 of 3 to the Trash: the folder is in use.",
            "the sentence"
        );
        assert_eq!(ids(&w), [B], "B stays");
        let s = d.snapshot(&p);
        assert_eq!(s.library_revision, before.library_revision + 1, "relisted");
        let _: Option<String> = w.files.fail_move_suffix.borrow_mut().take();
        assert_eq!(
            d.apply(Action::UndoDelete, "", &p).map(|_| ()),
            Ok(()),
            "undone"
        );
        assert_eq!(ids(&w), [C, B, A], "the two moved are back");
    }

    #[test]
    fn a_delete_that_moves_none_is_refused_and_bumps_nothing() {
        let w = World::default();
        three(&w);
        w.files.fail_move.set(true);
        let mut d = Dictation::default();
        let p = w.library_ports();
        let before = d.snapshot(&p);
        assert_eq!(
            d.apply(Action::DeleteEntries, &json_ids(&[A, B]), &p),
            Err(DictationError::Trash(PortError(
                "the folder is in use".to_string()
            ))),
            "refused"
        );
        assert_eq!(d.snapshot(&p), before, "not bumped");
        assert_eq!(
            d.apply(Action::UndoDelete, "", &p),
            Err(DictationError::NothingToUndo),
            "nothing held"
        );
    }

    #[test]
    fn the_next_delete_sends_the_last_one_on_to_the_trash() {
        let w = World::default();
        three(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        let _: Snapshot = d.apply(Action::DeleteEntry, A, &p).unwrap();
        let _: Snapshot = d.apply(Action::DeleteEntry, B, &p).unwrap();
        assert_eq!(
            *w.files.trashed.borrow(),
            [format!("{HOLDING}/{A}")],
            "the first goes on to the Trash"
        );
        assert_eq!(held(&w.files), [B], "only the newest is held");
        let _: Snapshot = d.apply(Action::UndoDelete, "", &p).unwrap();
        assert_eq!(ids(&w), [C, B], "Undo brings back the newest only");
    }

    #[test]
    fn an_earlier_delete_the_trash_refuses_stays_held_for_next_launch() {
        let w = World::default();
        three(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        let _: Snapshot = d.apply(Action::DeleteEntry, A, &p).unwrap();
        w.files.fail_trash.set(true);
        let _: Snapshot = d.apply(Action::DeleteEntry, B, &p).unwrap();
        assert_eq!(held(&w.files), [A, B], "both held, none lost");
        let _: Snapshot = d.apply(Action::UndoDelete, "", &p).unwrap();
        assert_eq!(ids(&w), [C, B], "Undo brings back the newest");
        assert_eq!(held(&w.files), [A], "the earlier one waits");
        w.files.fail_trash.set(false);
        let _relaunched = Dictation::recover(&p);
        assert_eq!(held(&w.files), Vec::<String>::new(), "launch sends it on");
        assert_eq!(
            *w.files.trashed.borrow(),
            [format!("{HOLDING}/{A}")],
            "to the Trash"
        );
    }

    // ---- Undo ---------------------------------------------------------------

    #[test]
    fn undo_puts_the_entries_back_and_only_once() {
        let w = World::default();
        three(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        let _: Snapshot = d
            .apply(Action::DeleteEntries, &json_ids(&[A, C]), &p)
            .unwrap();
        let before = d.snapshot(&p);
        let s = d.apply(Action::UndoDelete, "", &p).unwrap();
        assert_eq!(ids(&w), [C, B, A], "back");
        assert_eq!(
            keys(&w, &format!("library/{A}/")),
            [entry_path(A, "entry.json"), entry_path(A, "transcript.txt")],
            "whole"
        );
        assert_eq!(keys(&w, HOLDING), Vec::<String>::new(), "nothing held");
        assert_eq!(s.library_revision, before.library_revision + 1, "relisted");
        assert_eq!(s.revision, before.revision + 2, "bumped");
        assert_eq!(
            d.apply(Action::UndoDelete, "", &p),
            Err(DictationError::NothingToUndo),
            "nothing more to undo"
        );
        assert_eq!(
            DictationError::NothingToUndo.to_string(),
            "There is nothing to undo.",
            "the sentence"
        );
        assert!(w.files.trashed.borrow().is_empty(), "nothing in the Trash");
    }

    #[test]
    fn undo_refuses_when_an_id_is_in_the_library_again_and_moves_nothing() {
        let w = World::default();
        three(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        let _: Snapshot = d
            .apply(Action::DeleteEntries, &json_ids(&[A, B]), &p)
            .unwrap();
        // Any folder by that name, even one that is not an entry.
        put(&w, &entry_path(B, "stray.txt"), b"new");
        let before = d.snapshot(&p);
        let e = d.apply(Action::UndoDelete, "", &p).unwrap_err();
        assert_eq!(e, DictationError::UndoTaken(B.to_string()), "refused");
        assert_eq!(
            e.to_string(),
            "Could not undo: a recording with the id 20261026-100000 is in the library again.",
            "says why"
        );
        assert_eq!(held(&w.files), [A, B], "both still held");
        assert_eq!(d.snapshot(&p), before, "nothing bumped");
        assert!(w.files.moved.borrow().len() == 2, "nothing moved back");
    }

    #[test]
    fn undo_with_an_unreadable_library_moves_nothing() {
        let w = World::default();
        three(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        let _: Snapshot = d.apply(Action::DeleteEntry, A, &p).unwrap();
        w.files.fail_list.set(true);
        assert_eq!(
            d.apply(Action::UndoDelete, "", &p),
            Err(DictationError::Undo(PortError(
                "permission denied".to_string()
            ))),
            "refused"
        );
        w.files.fail_list.set(false);
        assert_eq!(held(&w.files), [A], "still held");
        let _: Snapshot = d.apply(Action::UndoDelete, "", &p).unwrap();
        assert_eq!(ids(&w), [C, B, A], "and undone later");
    }

    #[test]
    fn an_undo_that_fails_part_way_keeps_the_rest_held() {
        let w = World::default();
        three(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        let _: Snapshot = d
            .apply(Action::DeleteEntries, &json_ids(&[A, B]), &p)
            .unwrap();
        *w.files.fail_move_suffix.borrow_mut() = Some(format!("{HOLDING}/{B}"));
        let before = d.snapshot(&p);
        let e = d.apply(Action::UndoDelete, "", &p).unwrap_err();
        assert_eq!(e.to_string(), "Could not undo: the folder is in use", "why");
        assert_eq!(ids(&w), [C, A], "A is back");
        assert_eq!(
            d.snapshot(&p).library_revision,
            before.library_revision + 1,
            "relisted for A"
        );
        let _: Option<String> = w.files.fail_move_suffix.borrow_mut().take();
        let _: Snapshot = d.apply(Action::UndoDelete, "", &p).unwrap();
        assert_eq!(ids(&w), [C, B, A], "B follows");
    }

    #[test]
    fn an_undo_that_fails_at_once_bumps_nothing() {
        let w = World::default();
        three(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        let _: Snapshot = d
            .apply(Action::DeleteEntries, &json_ids(&[A, B]), &p)
            .unwrap();
        w.files.fail_move.set(true);
        let before = d.snapshot(&p);
        assert!(d.apply(Action::UndoDelete, "", &p).is_err(), "refused");
        assert_eq!(d.snapshot(&p), before, "nothing bumped");
        w.files.fail_move.set(false);
        let _: Snapshot = d.apply(Action::UndoDelete, "", &p).unwrap();
        assert_eq!(ids(&w), [C, B, A], "both back later");
    }

    #[test]
    fn a_new_recording_never_takes_an_id_that_is_held() {
        let w = World::default();
        let mut d = Dictation::default();
        let p = w.library_ports();
        put_entry(&w, "20261026-140309", "2026-10-26 14:03:09");
        let _: Snapshot = d.apply(Action::DeleteEntry, "20261026-140309", &p).unwrap();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok("Hello.".to_string()));
        let job: Job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        let s = d.complete(w.run(&job), &p);
        assert_eq!(s.phase, Phase::Finished, "finished");
        assert_eq!(ids(&w), ["20261026-140309-2"], "the next id");
        let _: Snapshot = d.apply(Action::UndoDelete, "", &p).unwrap();
        assert_eq!(
            ids(&w),
            ["20261026-140309-2", "20261026-140309"],
            "so Undo still works"
        );
    }

    // ---- on to the Trash ----------------------------------------------------

    #[test]
    fn finishing_sends_what_is_held_to_the_trash() {
        let w = World::default();
        three(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        let _: Snapshot = d
            .apply(Action::DeleteEntries, &json_ids(&[A, B]), &p)
            .unwrap();
        let before = d.snapshot(&p);
        let s = d.apply(Action::FinishDelete, "", &p).unwrap();
        assert_eq!(
            *w.files.trashed.borrow(),
            [format!("{HOLDING}/{A}"), format!("{HOLDING}/{B}")],
            "both to the Trash"
        );
        assert_eq!(keys(&w, HOLDING), Vec::<String>::new(), "nothing held");
        assert_eq!(
            s.library_revision, before.library_revision,
            "the library did not change"
        );
        assert_eq!(s.revision, before.revision + 1, "the action");
        assert_eq!(
            d.apply(Action::UndoDelete, "", &p),
            Err(DictationError::NothingToUndo),
            "too late to undo"
        );
        assert_eq!(
            d.apply(Action::FinishDelete, "", &p).map(|_| ()),
            Ok(()),
            "a second finish does nothing"
        );
        assert_eq!(w.files.trashed.borrow().len(), 2, "nothing more trashed");
    }

    #[test]
    fn a_finish_the_trash_refuses_keeps_the_entries_held_for_undo() {
        let w = World::default();
        three(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        let _: Snapshot = d
            .apply(Action::DeleteEntries, &json_ids(&[A, B]), &p)
            .unwrap();
        *w.files.fail_trash_suffix.borrow_mut() = Some(B.to_string());
        assert_eq!(
            d.apply(Action::FinishDelete, "", &p),
            Err(DictationError::Trash(PortError(
                "the Trash is unavailable".to_string()
            ))),
            "refused"
        );
        assert_eq!(held(&w.files), [B], "B stays held");
        let _: Snapshot = d.apply(Action::UndoDelete, "", &p).unwrap();
        assert_eq!(ids(&w), [C, B], "and can still come back");
    }

    #[test]
    fn launch_sends_every_held_entry_to_the_trash() {
        let w = World::default();
        put(&w, &format!("{HOLDING}/{A}/entry.json"), b"{}");
        put(&w, &format!("{HOLDING}/{B}/transcript.txt"), b"words");
        put(&w, &format!("{HOLDING}/notes/keep.txt"), b"not an id");
        let p = w.library_ports();
        let d = Dictation::recover(&p);
        assert_eq!(
            *w.files.trashed.borrow(),
            [format!("{HOLDING}/{A}"), format!("{HOLDING}/{B}")],
            "the ids"
        );
        assert_eq!(
            keys(&w, HOLDING),
            [format!("{HOLDING}/notes/keep.txt")],
            "what is not an id is left alone"
        );
        let s = d.snapshot(&p);
        assert_eq!(
            (s.revision, s.library_revision),
            (0, 0),
            "nothing bumped at launch"
        );
    }

    #[test]
    fn launch_with_the_library_off_leaves_what_is_held() {
        let w = World::default();
        put(&w, &format!("{HOLDING}/{A}/entry.json"), b"{}");
        let _d = Dictation::recover(&w.ports());
        assert!(w.files.trashed.borrow().is_empty(), "nothing trashed");
        assert_eq!(held(&w.files), [A], "held");
    }

    #[test]
    fn launch_keeps_what_the_trash_refuses_held() {
        let w = World::default();
        put(&w, &format!("{HOLDING}/{A}/entry.json"), b"{}");
        w.files.fail_trash.set(true);
        let _d = Dictation::recover(&w.library_ports());
        assert_eq!(held(&w.files), [A], "still held, for the next launch");
    }

    #[test]
    fn delete_undo_finish_and_show_are_legal_while_recording() {
        let w = World::default();
        three(&w);
        let mut d = Dictation::default();
        let p = w.library_ports();
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        for (action, text) in [
            (Action::DeleteEntries, json_ids(&[A])),
            (Action::UndoDelete, String::new()),
            (Action::DeleteEntry, B.to_string()),
            (Action::FinishDelete, String::new()),
            (Action::ShowEntry, C.to_string()),
        ] {
            let s = d.apply(action, &text, &p).unwrap();
            assert_eq!(s.phase, Phase::Recording, "{action:?}: still recording");
        }
        assert_eq!(ids(&w), [C, A], "B deleted, A back");
    }

    // ---- the automatic clearing ---------------------------------------------

    fn set_days(w: &World, days: u64) {
        let mut s = load(&w.files);
        s.trash_after_days = days;
        save(&w.files, &s).unwrap();
    }

    /// Entries a second either side of 30 days before 2026-10-26 14:03:09.
    fn around_the_cutoff(w: &World) {
        put_entry(w, "20260926-140309", "2026-09-26 14:03:09");
        put_entry(w, "20260926-140308", "2026-09-26 14:03:08");
    }

    #[test]
    fn launch_clears_entries_older_than_the_setting() {
        let w = World::default();
        around_the_cutoff(&w);
        set_days(&w, 30);
        let p = w.library_ports();
        let d = Dictation::recover(&p);
        assert_eq!(ids(&w), ["20260926-140309"], "exactly 30 days stays");
        assert_eq!(
            *w.files.trashed.borrow(),
            [entry_path("20260926-140308", "")
                .trim_end_matches('/')
                .to_string()],
            "one second over goes straight to the Trash"
        );
        let s = d.snapshot(&p);
        assert_eq!(
            (s.revision, s.library_revision),
            (0, 0),
            "nothing bumped at launch"
        );
    }

    #[test]
    fn with_the_setting_off_nothing_is_cleared_and_the_clock_is_not_read() {
        let w = World::default();
        put_entry(&w, "20000101-000000", "2000-01-01 00:00:00");
        w.clock.script(&[at(1, 0, 0), at(2, 0, 0)]);
        for days in [0, 7, 45] {
            set_days(&w, days);
            let _d = Dictation::recover(&w.library_ports());
            assert_eq!(ids(&w), ["20000101-000000"], "{days}: kept");
        }
        assert_eq!(w.clock.times.borrow().len(), 2, "never asked the time");
        set_days(&w, 90);
        let _d = Dictation::recover(&w.ports());
        assert_eq!(ids(&w), ["20000101-000000"], "the library off: kept");
    }

    #[test]
    fn each_setting_clears_by_its_own_age() {
        for (days, kept) in [(30, 1), (90, 2), (365, 3)] {
            let w = World::default();
            // 29, 89 and 364 days old, and one older than a year.
            put_entry(&w, "20261027-000000", "2025-10-27 00:00:00");
            put_entry(&w, "20260728-000000", "2026-07-28 14:03:09");
            put_entry(&w, "20260927-000000", "2026-09-27 14:03:09");
            put_entry(&w, "20251001-000000", "2025-10-01 00:00:00");
            set_days(&w, days);
            let _d = Dictation::recover(&w.library_ports());
            assert_eq!(ids(&w).len(), kept, "{days} days");
        }
    }

    /// A one-part session recorded at 14:03:09 and finished with the clock
    /// then at `later`.
    fn finish_at(w: &World, d: &mut Dictation, later: LocalTime) -> Snapshot {
        let p = w.library_ports();
        w.clock.script(&[at(14, 3, 9), later]);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok("Hello.".to_string()));
        let job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        d.complete(w.run(&job), &p)
    }

    #[test]
    fn each_new_entry_clears_old_ones_but_never_the_one_shown() {
        let w = World::default();
        around_the_cutoff(&w);
        put_entry(&w, "20260801-000000", "2026-08-01 00:00:00");
        set_days(&w, 30);
        w.clock.script(&[LocalTime {
            month: 8,
            ..at(14, 3, 9)
        }]);
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        assert_eq!(ids(&w).len(), 3, "a clock in August clears nothing");
        let _: Snapshot = d.apply(Action::ShowEntry, "20260801-000000", &p).unwrap();
        let before = d.snapshot(&p);
        let s = finish_at(&w, &mut d, at(14, 3, 9));
        assert_eq!(
            ids(&w),
            ["20261026-140309", "20260926-140309", "20260801-000000"],
            "the new one, the one at the cutoff and the one shown stay"
        );
        assert_eq!(
            s.library_revision,
            before.library_revision + 2,
            "relisted for the new entry and the clearing"
        );
        let _: Snapshot = d.apply(Action::ShowEntry, "", &p).unwrap();
        let s2 = finish_at(
            &w,
            &mut d,
            LocalTime {
                day: 27,
                ..at(14, 3, 9)
            },
        );
        assert_eq!(
            ids(&w),
            ["20261026-140309-2", "20261026-140309"],
            "nothing shown, so both old ones go"
        );
        assert_eq!(
            s2.library_revision,
            s.library_revision + 2,
            "relisted twice"
        );
    }

    #[test]
    fn a_clearing_that_moves_nothing_bumps_nothing_more() {
        let w = World::default();
        around_the_cutoff(&w);
        set_days(&w, 30);
        w.clock.script(&[LocalTime {
            month: 9,
            ..at(14, 3, 9)
        }]);
        let p = w.library_ports();
        let mut d = Dictation::recover(&p);
        w.files.fail_trash.set(true);
        let before = d.snapshot(&p);
        let s = finish_at(&w, &mut d, at(14, 3, 9));
        assert_eq!(ids(&w).len(), 3, "the Trash refused: kept for next time");
        assert_eq!(
            s.library_revision,
            before.library_revision + 1,
            "only the new entry"
        );
    }

    // ---- the setting --------------------------------------------------------

    #[test]
    fn the_setting_keeps_only_the_offered_ages() {
        assert_eq!(TRASH_AFTER_DAYS, [30, 90, 365], "the offered ages");
        let w = World::default();
        for (stored, want) in [
            ("30", 30),
            ("90", 90),
            ("365", 365),
            ("0", 0),
            ("31", 0),
            ("-30", 0),
            ("30.5", 0),
            ("\"30\"", 0),
            ("null", 0),
        ] {
            put(
                &w,
                "settings.json",
                format!(r#"{{"trash_after_days":{stored}}}"#).as_bytes(),
            );
            assert_eq!(load(&w.files).trash_after_days, want, "{stored}");
        }
        put(&w, "settings.json", b"{}");
        assert_eq!(load(&w.files).trash_after_days, 0, "missing: off");
    }

    #[test]
    fn the_setting_is_written_last_and_only_when_on() {
        let w = World::default();
        set_days(&w, 0);
        let off = String::from_utf8(w.files.read("settings.json").unwrap()).unwrap();
        assert!(
            !off.contains("trash_after_days"),
            "off leaves it out: {off}"
        );
        assert!(
            off.ends_with(r#""copy_sound":true,"paste_into_app":false}"#),
            "as before: {off}"
        );
        set_days(&w, 365);
        let on = String::from_utf8(w.files.read("settings.json").unwrap()).unwrap();
        assert!(
            on.ends_with(r#""copy_sound":true,"paste_into_app":false,"trash_after_days":365}"#),
            "last: {on}"
        );
        assert_eq!(load(&w.files).trash_after_days, 365, "read back");
    }

    #[test]
    fn the_sentences() {
        assert_eq!(
            DictationError::Undo(PortError("x".to_string())).to_string(),
            "Could not undo: x",
            "undo"
        );
        assert_eq!(title(&at(9, 0, 0)), "2026-10-26 09:00:00", "a title");
    }
}
