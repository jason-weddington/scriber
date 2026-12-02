//! The vocabulary editor: the rules for adding and removing glossary and
//! learned terms (comments and other lines kept byte for byte), and the
//! session's actions that apply them.

#[expect(dead_code, reason = "these tests need only some of the helpers")]
mod common;

#[cfg(test)]
mod rules {
    use scriber_core::learn::MAX_LEARNED;
    use scriber_core::model::{TermList, VocabularyTerm};
    use scriber_core::vocabulary_edit::{
        MAX_CHARS, TermError, add, add_learned, check, entries, entry, line, remove, remove_learned,
    };

    fn plain(term: &str) -> VocabularyTerm {
        VocabularyTerm {
            term: term.to_string(),
            spoken: None,
        }
    }

    fn said(term: &str, spoken: &str) -> VocabularyTerm {
        VocabularyTerm {
            term: term.to_string(),
            spoken: Some(spoken.to_string()),
        }
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_line_splits_into_its_term_and_spoken_form() {
        assert_eq!(entry("SQL (spoken: sequel)"), said("SQL", "sequel"));
        assert_eq!(
            entry("tight-beam (spoken:  tight beam )"),
            said("tight-beam", "tight beam")
        );
        assert_eq!(
            entry("a (spoken: b) (spoken: c)"),
            said("a (spoken: b)", "c"),
            "the last form wins"
        );
        for whole in [
            "Tauri",
            "x (spoken: y",
            "x (spoken: )",
            " (spoken: x)",
            "(spoken: x)",
            "x(spoken: y)",
            "x (said: y)",
        ] {
            assert_eq!(entry(whole), plain(whole), "{whole}");
        }
        assert_eq!(line(&said("SQL", "sequel")), "SQL (spoken: sequel)");
        assert_eq!(line(&plain("Tauri")), "Tauri");
        assert_eq!(
            entries("# Names\n\n  Tauri \nSQL (spoken: sequel)\r\n#x (spoken: y)\n"),
            vec![plain("Tauri"), said("SQL", "sequel")],
            "read like the glossary"
        );
    }

    #[test]
    fn a_term_is_checked_by_the_glossary_rules() {
        assert_eq!(MAX_CHARS, 64);
        assert_eq!(check(" Ta\u{7}uri\t", ""), Ok(plain("Tauri")), "cleaned");
        assert_eq!(check("\u{7} x", ""), Ok(plain("x")), "control, then trim");
        for empty in ["", "  ", "\u{7}\t"] {
            assert_eq!(check(empty, ""), Err(TermError::Empty), "{empty:?}");
        }
        let longest = "é".repeat(64);
        assert_eq!(check(&longest, ""), Ok(plain(&longest)), "64 characters");
        assert_eq!(check(&"é".repeat(65), ""), Err(TermError::TooLong));
        assert_eq!(check(" #x", ""), Err(TermError::Comment));
        assert_eq!(check("a#", ""), Ok(plain("a#")), "only a leading #");
        assert_eq!(
            check("SQL (spoken: sequel)", ""),
            Err(TermError::SpokenInTerm)
        );
        assert_eq!(
            check("C (x)", ""),
            Ok(plain("C (x)")),
            "parentheses are fine"
        );
        assert_eq!(check("SQL", " seq\u{7}uel "), Ok(said("SQL", "sequel")));
        for none in ["", "  ", "sql", " SQL "] {
            assert_eq!(check("SQL", none), Ok(plain("SQL")), "{none:?}");
        }
        assert_eq!(
            check("SQL", &"é".repeat(64)),
            Ok(said("SQL", &"é".repeat(64)))
        );
        assert_eq!(check("SQL", &"é".repeat(65)), Err(TermError::SpokenTooLong));
        for parens in ["(seq", "seq)", "se (q) l"] {
            assert_eq!(
                check("SQL", parens),
                Err(TermError::SpokenParentheses),
                "{parens}"
            );
        }
    }

    #[test]
    fn errors_are_sentences() {
        for (error, text) in [
            (TermError::Empty, "A term needs some text."),
            (TermError::TooLong, "A term is at most 64 characters."),
            (
                TermError::Comment,
                "A term cannot start with #, which marks a comment.",
            ),
            (
                TermError::SpokenInTerm,
                "Put how the term is said in the spoken form.",
            ),
            (
                TermError::SpokenTooLong,
                "A spoken form is at most 64 characters.",
            ),
            (
                TermError::SpokenParentheses,
                "A spoken form cannot contain parentheses.",
            ),
            (
                TermError::Taken(TermList::Vocabulary),
                "That term is already in the vocabulary.",
            ),
            (
                TermError::Taken(TermList::Learned),
                "That term is already in the learned vocabulary.",
            ),
            (
                TermError::Missing(TermList::Vocabulary),
                "That term is no longer in the vocabulary.",
            ),
            (
                TermError::NotText(TermList::Learned),
                "The learned vocabulary file is not UTF-8 text, so Scriber leaves it alone.",
            ),
        ] {
            assert_eq!(error.to_string(), text);
        }
    }

    const HAND: &str = "# My terms\r\n\n  Tauri  \n# Tauri\nSQL (spoken: sequel)\r\n\nlast";

    #[test]
    fn adding_keeps_every_other_byte() {
        assert_eq!(add(HAND, &plain("Zed")), Ok(format!("{HAND}\nZed\n")));
        assert_eq!(
            add("a\n", &said("SQL", "sequel")),
            Ok("a\nSQL (spoken: sequel)\n".to_string())
        );
        assert_eq!(add("", &plain("Zed")), Ok("Zed\n".to_string()));
        for taken in ["tauri", "sql", "LAST"] {
            assert_eq!(
                add(HAND, &plain(taken)),
                Err(TermError::Taken(TermList::Vocabulary)),
                "{taken}"
            );
        }
        assert_eq!(
            add("# Zed\n", &plain("Zed")),
            Ok("# Zed\nZed\n".to_string()),
            "a comment is not a term"
        );
    }

    #[test]
    fn removing_drops_only_the_first_line_with_the_term() {
        assert_eq!(
            remove(HAND, "Tauri"),
            Ok("# My terms\r\n\n# Tauri\nSQL (spoken: sequel)\r\n\nlast".to_string())
        );
        assert_eq!(
            remove(HAND, "SQL"),
            Ok("# My terms\r\n\n  Tauri  \n# Tauri\n\nlast".to_string()),
            "by its written form, with its CRLF"
        );
        assert_eq!(
            remove(HAND, "last"),
            Ok("# My terms\r\n\n  Tauri  \n# Tauri\nSQL (spoken: sequel)\r\n\n".to_string())
        );
        assert_eq!(
            remove("a\nb\na\n", "a"),
            Ok("b\na\n".to_string()),
            "first only"
        );
        for missing in ["tauri", "# Tauri", "My terms", "SQL (spoken: sequel)", ""] {
            assert_eq!(
                remove(HAND, missing),
                Err(TermError::Missing(TermList::Vocabulary)),
                "{missing:?}"
            );
        }
    }

    #[test]
    fn the_learned_list_takes_new_terms_at_its_head() {
        let list = strings(&["tightbeam", "Scriber"]);
        assert_eq!(
            add_learned(&list, "Zed", &[]),
            Ok(strings(&["Zed", "tightbeam", "Scriber"]))
        );
        assert_eq!(
            add_learned(&list, "SCRIBER", &[]),
            Err(TermError::Taken(TermList::Learned))
        );
        assert_eq!(
            add_learned(&list, "Zed", &[said("Zed", "zed")]),
            Err(TermError::Taken(TermList::Vocabulary)),
            "spelled exactly as a glossary term"
        );
        assert_eq!(
            add_learned(&list, "Zed", &[plain("zed")]),
            Ok(strings(&["Zed", "tightbeam", "Scriber"])),
            "a glossary term in another case is fine"
        );
        let full: Vec<String> = (0..MAX_LEARNED).map(|i| format!("t{i}")).collect();
        let added = add_learned(&full, "new", &[]).unwrap();
        assert_eq!(added.len(), MAX_LEARNED, "the newest kept");
        assert_eq!(added.first().map(String::as_str), Some("new"));
        assert_eq!(added.last().map(String::as_str), Some("t98"));
        assert_eq!(
            remove_learned(&list, "Scriber"),
            Ok(strings(&["tightbeam"]))
        );
        assert_eq!(
            remove_learned(&list, "scriber"),
            Err(TermError::Missing(TermList::Learned))
        );
    }
}

#[cfg(test)]
mod session {
    use scriber_core::dictation::{Dictation, DictationError};
    use scriber_core::model::{Action, Phase, Snapshot, TermList, VocabularyTerm, VocabularyView};
    use scriber_core::ports::Files as _;
    use scriber_core::settings;
    use scriber_core::store::{LEARNED, VOCABULARY};
    use scriber_core::vocabulary_edit::TermError;
    use serde_json::json;

    use crate::common::World;

    const HAND: &str = "# My terms\n\nTauri\n# not this\nSQL (spoken: sequel)\n";

    fn text(w: &World, path: &str) -> Option<String> {
        w.files
            .files
            .borrow()
            .get(path)
            .map(|b| String::from_utf8(b.clone()).unwrap())
    }

    fn add(list: &str, term: &str, spoken: &str) -> String {
        json!({"list": list, "term": term, "spoken": spoken}).to_string()
    }

    fn removal(list: &str, term: &str) -> String {
        json!({"list": list, "term": term}).to_string()
    }

    fn view(s: &Snapshot) -> &VocabularyView {
        s.vocabulary_view.as_ref().unwrap()
    }

    fn plain(term: &str) -> VocabularyTerm {
        VocabularyTerm {
            term: term.to_string(),
            spoken: None,
        }
    }

    fn world() -> World {
        let w = World::default();
        w.files.set_vocabulary(Some(HAND));
        w.files.write(LEARNED, b"tightbeam\nScriber\n").unwrap();
        w
    }

    fn learned(w: &World) -> Option<String> {
        text(w, LEARNED)
    }

    /// A finished session whose Copy learned `tightbeam` over a list of
    /// `Scriber`, so Undo learning would write `Scriber` back.
    fn learned_session(w: &World) -> Dictation {
        w.files.write(LEARNED, b"Scriber\n").unwrap();
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        assert!(d.done(&p).unwrap().is_none(), "paused");
        w.transcriber
            .answers
            .borrow_mut()
            .push_back(Ok("Open TightBeam now.".to_string()));
        let _: Snapshot = d.complete(w.run(&job), &p);
        let s = d.apply(Action::Copy, "Open tightbeam now.", &p).unwrap();
        assert_eq!(s.learned, ["tightbeam"], "learned");
        assert_eq!(learned(w).as_deref(), Some("tightbeam\nScriber\n"));
        d
    }

    #[test]
    fn the_view_shows_both_lists_while_open_in_every_phase() {
        let w = world();
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        assert_eq!(d.snapshot(&p).vocabulary_view, None, "closed at launch");
        for phase in [Phase::Idle, Phase::Ready, Phase::Recording] {
            match phase {
                Phase::Ready => d.new_session(&p).unwrap(),
                Phase::Recording => d.record(&p).unwrap(),
                Phase::Idle
                | Phase::Paused
                | Phase::Transcribing
                | Phase::Finished
                | Phase::Failed => {}
            }
            let before = d.snapshot(&p).revision;
            let s = d.apply(Action::OpenVocabulary, "", &p).unwrap();
            assert_eq!(s.revision, before.wrapping_add(1), "{phase}: revision");
            assert_eq!(
                s.vocabulary_view,
                Some(VocabularyView {
                    vocabulary: vec![
                        plain("Tauri"),
                        VocabularyTerm {
                            term: "SQL".to_string(),
                            spoken: Some("sequel".to_string()),
                        },
                    ],
                    learned: vec!["tightbeam".to_string(), "Scriber".to_string()],
                }),
                "{phase}"
            );
            let closed = d.apply(Action::CloseVocabulary, "", &p).unwrap();
            assert_eq!(closed.vocabulary_view, None, "{phase}: closed");
            assert_eq!(closed.phase, phase, "{phase}: unchanged");
        }
    }

    #[test]
    fn the_view_is_read_again_after_every_action_and_outcome() {
        let w = world();
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        d.new_session(&p).unwrap();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        let _: Snapshot = d.apply(Action::OpenVocabulary, "", &p).unwrap();
        w.files.set_vocabulary(Some("Zed\n"));
        let s = d.apply(Action::ShowEntry, "", &p).unwrap();
        assert_eq!(view(&s).vocabulary, [plain("Zed")], "after an action");
        w.files.set_vocabulary(Some("Yak\n"));
        w.files.write(LEARNED, b"\xff").unwrap();
        let outcome = d.complete(w.run(&job), &p);
        assert_eq!(
            view(&outcome).vocabulary,
            [plain("Yak")],
            "after an outcome"
        );
        assert!(view(&outcome).learned.is_empty(), "not UTF-8 lists nothing");
        w.files.set_vocabulary(None);
        let _: Snapshot = d.apply(Action::CloseVocabulary, "", &p).unwrap();
        w.files.set_vocabulary(Some("Zed\n"));
        let later = d.complete(w.run(&job), &p);
        assert_eq!(later.vocabulary_view, None, "a closed view stays closed");
    }

    #[test]
    fn adding_to_the_glossary_keeps_the_file_and_writes_atomically() {
        let w = world();
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::OpenVocabulary, "", &p).unwrap();
        let s = d
            .apply(Action::AddTerm, &add("vocabulary", " Zed ", "zedd"), &p)
            .unwrap();
        assert_eq!(
            text(&w, VOCABULARY).as_deref(),
            Some(format!("{HAND}Zed (spoken: zedd)\n").as_str())
        );
        assert_eq!(text(&w, "vocabulary.txt.partial"), None, "renamed");
        assert_eq!(
            view(&s).vocabulary.last(),
            Some(&VocabularyTerm {
                term: "Zed".to_string(),
                spoken: Some("zedd".to_string()),
            })
        );
        let before = d.snapshot(&p);
        for (request, error) in [
            (
                add("vocabulary", "tauri", ""),
                "That term is already in the vocabulary.",
            ),
            (
                add("vocabulary", "#x", ""),
                "A term cannot start with #, which marks a comment.",
            ),
            (
                add("vocabulary", "x", "(y"),
                "A spoken form cannot contain parentheses.",
            ),
            (
                "{}".to_string(),
                "That request to add the term is not valid.",
            ),
        ] {
            assert_eq!(
                d.apply(Action::AddTerm, &request, &p)
                    .unwrap_err()
                    .to_string(),
                error
            );
        }
        assert_eq!(d.snapshot(&p), before, "refusals change nothing");
    }

    #[test]
    fn a_glossary_write_that_fails_changes_nothing() {
        let w = world();
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        *w.files.fail_write_suffix.borrow_mut() = Some("vocabulary.txt.partial".to_string());
        let e = d
            .apply(Action::AddTerm, &add("vocabulary", "Zed", ""), &p)
            .unwrap_err();
        assert_eq!(e.to_string(), "Could not save the vocabulary: disk full");
        assert_eq!(text(&w, VOCABULARY).as_deref(), Some(HAND));
        *w.files.fail_write_suffix.borrow_mut() = None;
        w.files.fail_rename.set(true);
        let renamed = d
            .apply(Action::RemoveTerm, &removal("vocabulary", "Tauri"), &p)
            .unwrap_err();
        assert_eq!(
            renamed,
            DictationError::TermSave(
                TermList::Vocabulary,
                scriber_core::ports::PortError("read-only volume".to_string())
            )
        );
        assert_eq!(text(&w, VOCABULARY).as_deref(), Some(HAND));
    }

    #[test]
    fn a_glossary_that_is_not_text_is_left_alone_and_a_missing_one_is_made() {
        let w = world();
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        w.files.write(VOCABULARY, b"\xffTauri\n").unwrap();
        for (action, request) in [
            (Action::AddTerm, add("vocabulary", "Zed", "")),
            (Action::RemoveTerm, removal("vocabulary", "Tauri")),
            (Action::PromoteTerm, "Scriber".to_string()),
            (Action::AddTerm, add("learned", "Zed", "")),
        ] {
            assert_eq!(
                d.apply(action, &request, &p).unwrap_err(),
                DictationError::Term(TermError::NotText(TermList::Vocabulary)),
                "{action:?}"
            );
        }
        assert_eq!(
            w.files.files.borrow().get(VOCABULARY).map(Vec::as_slice),
            Some(&b"\xffTauri\n"[..])
        );
        assert_eq!(learned(&w).as_deref(), Some("tightbeam\nScriber\n"));
        w.files.set_vocabulary(None);
        let _: Snapshot = d
            .apply(Action::AddTerm, &add("vocabulary", "Zed", ""), &p)
            .unwrap();
        assert_eq!(text(&w, VOCABULARY).as_deref(), Some("Zed\n"), "made");
    }

    #[test]
    fn the_configured_glossary_and_learned_list_are_the_ones_edited() {
        let w = world();
        let mut s = settings::load(&w.files);
        s.vocabulary = "/Users/me/words.txt".to_string();
        s.learned_vocabulary = "/Users/me/learned.txt".to_string();
        settings::save(&w.files, &s).unwrap();
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d
            .apply(Action::AddTerm, &add("vocabulary", "Zed", ""), &p)
            .unwrap();
        let _: Snapshot = d
            .apply(Action::AddTerm, &add("learned", "Yak", ""), &p)
            .unwrap();
        assert_eq!(text(&w, "/Users/me/words.txt").as_deref(), Some("Zed\n"));
        assert_eq!(text(&w, "/Users/me/learned.txt").as_deref(), Some("Yak\n"));
        assert_eq!(
            text(&w, VOCABULARY).as_deref(),
            Some(HAND),
            "default untouched"
        );
    }

    #[test]
    fn removing_from_the_glossary_drops_only_that_line() {
        let w = world();
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        let _: Snapshot = d.apply(Action::OpenVocabulary, "", &p).unwrap();
        let s = d
            .apply(Action::RemoveTerm, &removal("vocabulary", "SQL"), &p)
            .unwrap();
        assert_eq!(
            text(&w, VOCABULARY).as_deref(),
            Some("# My terms\n\nTauri\n# not this\n")
        );
        assert_eq!(view(&s).vocabulary, [plain("Tauri")]);
        assert_eq!(
            d.apply(Action::RemoveTerm, &removal("vocabulary", "SQL"), &p)
                .unwrap_err()
                .to_string(),
            "That term is no longer in the vocabulary."
        );
        assert_eq!(
            d.apply(Action::RemoveTerm, "Tauri", &p)
                .unwrap_err()
                .to_string(),
            "That request to remove the term is not valid."
        );
    }

    #[test]
    fn adding_a_learned_term_puts_it_first_and_undo_keeps_it() {
        let w = World::default();
        let mut d = learned_session(&w);
        let p = w.ports();
        let s = d
            .apply(Action::AddTerm, &add("learned", " Zed ", ""), &p)
            .unwrap();
        assert_eq!(learned(&w).as_deref(), Some("Zed\ntightbeam\nScriber\n"));
        assert_eq!(s.learned, ["tightbeam"], "the Copy's terms are unchanged");
        let _: Snapshot = d.apply(Action::UndoLearn, "", &p).unwrap();
        assert_eq!(
            learned(&w).as_deref(),
            Some("Zed\nScriber\n"),
            "Undo removes only what the Copy learned"
        );
        for (request, error) in [
            (
                add("learned", "zed", ""),
                "That term is already in the learned vocabulary.",
            ),
            (
                add("learned", "Zed", "zedd"),
                "That request to add the term is not valid.",
            ),
            (add("learned", "", ""), "A term needs some text."),
        ] {
            assert_eq!(
                d.apply(Action::AddTerm, &request, &p)
                    .unwrap_err()
                    .to_string(),
                error
            );
        }
        w.files.set_vocabulary(Some("Yak\n"));
        assert_eq!(
            d.apply(Action::AddTerm, &add("learned", "Yak", ""), &p)
                .unwrap_err()
                .to_string(),
            "That term is already in the vocabulary."
        );
        w.files.write(LEARNED, b"\xff").unwrap();
        assert_eq!(
            d.apply(Action::AddTerm, &add("learned", "Kit", ""), &p)
                .unwrap_err(),
            DictationError::Term(TermError::NotText(TermList::Learned))
        );
    }

    #[test]
    fn a_learned_term_added_without_an_undo_changes_no_undo() {
        let w = world();
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        d.new_session(&p).unwrap();
        let _: Snapshot = d
            .apply(Action::AddTerm, &add("learned", "Zed", ""), &p)
            .unwrap();
        assert_eq!(learned(&w).as_deref(), Some("Zed\ntightbeam\nScriber\n"));
    }

    #[test]
    fn removing_a_learned_term_forgets_it_so_undo_never_writes_it_back() {
        let w = World::default();
        let mut d = learned_session(&w);
        let p = w.ports();
        let s = d
            .apply(Action::RemoveTerm, &removal("learned", "Scriber"), &p)
            .unwrap();
        assert_eq!(learned(&w).as_deref(), Some("tightbeam\n"));
        assert_eq!(s.learned, ["tightbeam"]);
        let all = d
            .apply(Action::RemoveTerm, &removal("learned", "tightbeam"), &p)
            .unwrap();
        assert!(all.learned.is_empty(), "the Copy's term is forgotten too");
        assert_eq!(learned(&w).as_deref(), Some(""));
        let _: Snapshot = d.apply(Action::UndoLearn, "", &p).unwrap();
        assert_eq!(learned(&w).as_deref(), Some(""), "Scriber is not re-added");
        assert_eq!(
            d.apply(Action::RemoveTerm, &removal("learned", "Scriber"), &p)
                .unwrap_err()
                .to_string(),
            "That term is no longer in the learned vocabulary."
        );
    }

    #[test]
    fn removing_one_learned_term_keeps_the_others_in_memory() {
        let w = World::default();
        let mut d = learned_session(&w);
        let p = w.ports();
        let _: Snapshot = d
            .apply(Action::RemoveTerm, &removal("learned", "tightbeam"), &p)
            .unwrap();
        let _: Snapshot = d.apply(Action::UndoLearn, "", &p).unwrap();
        assert_eq!(
            learned(&w).as_deref(),
            Some("Scriber\n"),
            "the rest restored"
        );
        *w.files.fail_write_suffix.borrow_mut() = Some("learned.txt.partial".to_string());
        assert_eq!(
            d.apply(Action::RemoveTerm, &removal("learned", "Scriber"), &p)
                .unwrap_err()
                .to_string(),
            "Could not save the learned vocabulary: disk full"
        );
    }

    #[test]
    fn promoting_moves_a_learned_term_into_the_glossary() {
        let w = World::default();
        let mut d = learned_session(&w);
        w.files.set_vocabulary(Some("# Mine\nTauri"));
        let p = w.ports();
        let _: Snapshot = d.apply(Action::OpenVocabulary, "", &p).unwrap();
        let s = d.apply(Action::PromoteTerm, "tightbeam", &p).unwrap();
        assert_eq!(
            text(&w, VOCABULARY).as_deref(),
            Some("# Mine\nTauri\ntightbeam\n")
        );
        assert_eq!(learned(&w).as_deref(), Some("Scriber\n"));
        assert!(s.learned.is_empty(), "forgotten");
        assert_eq!(view(&s).learned, ["Scriber"]);
        assert_eq!(view(&s).vocabulary, [plain("Tauri"), plain("tightbeam")]);
        assert_eq!(
            d.apply(Action::PromoteTerm, "tightbeam", &p)
                .unwrap_err()
                .to_string(),
            "That term is no longer in the learned vocabulary."
        );
        w.files.set_vocabulary(Some("scriber\n"));
        assert_eq!(
            d.apply(Action::PromoteTerm, "Scriber", &p)
                .unwrap_err()
                .to_string(),
            "That term is already in the vocabulary."
        );
        assert_eq!(learned(&w).as_deref(), Some("Scriber\n"), "kept");
        w.files.write(LEARNED, b"\xff").unwrap();
        assert_eq!(
            d.apply(Action::PromoteTerm, "Scriber", &p).unwrap_err(),
            DictationError::Term(TermError::NotText(TermList::Learned))
        );
    }

    #[test]
    fn a_promotion_whose_learned_write_fails_keeps_the_glossary_line() {
        let w = world();
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        *w.files.fail_write_suffix.borrow_mut() = Some("learned.txt.partial".to_string());
        assert_eq!(
            d.apply(Action::PromoteTerm, "Scriber", &p)
                .unwrap_err()
                .to_string(),
            "Could not save the learned vocabulary: disk full"
        );
        assert_eq!(
            text(&w, VOCABULARY).as_deref(),
            Some(format!("{HAND}Scriber\n").as_str())
        );
        assert_eq!(learned(&w).as_deref(), Some("tightbeam\nScriber\n"));
        *w.files.fail_write_suffix.borrow_mut() = Some("vocabulary.txt.partial".to_string());
        assert_eq!(
            d.apply(Action::PromoteTerm, "tightbeam", &p)
                .unwrap_err()
                .to_string(),
            "Could not save the vocabulary: disk full"
        );
        assert_eq!(learned(&w).as_deref(), Some("tightbeam\nScriber\n"));
    }

    /// The prompt the transcriber got for the session's first part.
    fn first_prompt(w: &World, d: &mut Dictation) -> String {
        let p = w.ports();
        d.record(&p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        let _: scriber_core::dictation::Outcome = w.run(&job);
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
    fn an_edit_in_ready_is_used_by_the_first_recording() {
        let w = World::default();
        w.files.set_vocabulary(Some("Tauri\n"));
        let p = w.ports();
        let mut d = Dictation::recover(&p);
        d.new_session(&p).unwrap();
        let _: Snapshot = d
            .apply(Action::AddTerm, &add("vocabulary", "Zed", ""), &p)
            .unwrap();
        assert!(
            first_prompt(&w, &mut d).ends_with("Glossary: Tauri, Zed."),
            "read again in ready"
        );
        let _: Snapshot = d
            .apply(Action::AddTerm, &add("learned", "Yak", ""), &p)
            .unwrap();
        let _: Snapshot = d.apply(Action::Resume, "", &p).unwrap();
        let job = d.pause(&p).unwrap().unwrap();
        let _: scriber_core::dictation::Outcome = w.run(&job);
        let prompt = w.transcriber.calls.borrow().last().unwrap().1.clone();
        assert!(
            prompt.unwrap().ends_with("Glossary: Tauri, Zed."),
            "a recording keeps its prompt; the next New reads the edit"
        );
    }
}
