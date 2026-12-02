//! The word-level changes from Whisper's text to a transcript.

#[cfg(test)]
mod tests {
    use scriber_core::diff::{MAX_CELLS, diff};
    use scriber_core::model::{Change, ChangeKind};

    fn same(text: &str) -> Change {
        Change {
            kind: ChangeKind::Same,
            text: text.to_string(),
        }
    }

    fn ins(text: &str) -> Change {
        Change {
            kind: ChangeKind::Inserted,
            text: text.to_string(),
        }
    }

    fn del(text: &str) -> Change {
        Change {
            kind: ChangeKind::Deleted,
            text: text.to_string(),
        }
    }

    /// The new text, from the kept and inserted runs.
    fn rebuilt(parts: &[Change]) -> String {
        parts
            .iter()
            .filter(|c| c.kind != ChangeKind::Deleted)
            .map(|c| c.text.as_str())
            .collect()
    }

    /// The old text, from the kept and deleted runs (whitespace aside).
    fn old_words(parts: &[Change]) -> Vec<String> {
        parts
            .iter()
            .filter(|c| c.kind != ChangeKind::Inserted)
            .flat_map(|c| c.text.split_whitespace().map(str::to_string))
            .collect()
    }

    #[test]
    fn equal_texts_are_one_kept_run_and_blank_ones_none() {
        assert_eq!(
            diff("one two\n\nthree", "one two\n\nthree"),
            vec![same("one two\n\nthree")],
            "kept whole, paragraph break included"
        );
        assert_eq!(diff("", ""), vec![], "nothing");
        assert_eq!(diff("  \n ", " "), vec![], "only whitespace");
    }

    #[test]
    fn a_replaced_word_is_deleted_then_inserted_in_place() {
        assert_eq!(
            diff("the tight beam board", "the tightbeam board"),
            vec![
                same("the "),
                del("tight beam "),
                ins("tightbeam "),
                same("board")
            ],
            "deletion first, then insertion, between kept words"
        );
    }

    #[test]
    fn insertions_and_deletions_alone() {
        assert_eq!(
            diff("check the board", "check the whole board"),
            vec![same("check the "), ins("whole "), same("board")],
            "an insertion"
        );
        assert_eq!(
            diff("um check the board", "check the board"),
            vec![del("um "), same("check the board")],
            "a deletion at the start"
        );
        assert_eq!(
            diff("check the board", "check the board now"),
            vec![same("check the board "), ins("now")],
            "an insertion at the end keeps the space before it on the kept word"
        );
        assert_eq!(
            diff("", "all new"),
            vec![ins("all new")],
            "everything inserted"
        );
        assert_eq!(
            diff("all gone", ""),
            vec![del("all gone")],
            "everything deleted"
        );
    }

    #[test]
    fn a_deletion_of_the_last_word_before_an_insertion_gets_a_space() {
        assert_eq!(
            diff(
                "First thought.\n\nsecond thought",
                "First thought.\n\nSecond thought."
            ),
            vec![
                same("First thought.\n\n"),
                del("second thought "),
                ins("Second thought.")
            ],
            "the deletion and the insertion never run together"
        );
        assert_eq!(
            diff("a b", "a"),
            vec![same("a"), del(" b")],
            "after the new text's last word, the deletion starts with a space"
        );
        assert_eq!(
            diff("a b c", "a x"),
            vec![same("a "), del("b c "), ins("x")],
            "one space between, not two"
        );
    }

    #[test]
    fn whitespace_follows_each_side() {
        assert_eq!(
            diff("one   two", "one two"),
            vec![same("one two")],
            "kept words carry the new whitespace"
        );
        assert_eq!(
            diff("  lead in", "lead in"),
            vec![same("lead in")],
            "leading whitespace is dropped"
        );
        assert_eq!(
            diff("keep gone\n\nend", "keep end"),
            vec![same("keep "), del("gone\n\n"), same("end")],
            "a deleted word carries the old whitespace"
        );
    }

    #[test]
    fn words_compare_exactly() {
        assert_eq!(
            diff("Hello world", "hello world"),
            vec![del("Hello "), ins("hello "), same("world")],
            "case counts"
        );
        assert_eq!(
            diff("board.", "board"),
            vec![del("board. "), ins("board")],
            "punctuation counts"
        );
    }

    #[test]
    fn scattered_changes_align_on_the_longest_common_run() {
        let from = "so I think we should check the board and then once it is done let me know";
        let to = "So I think we should check the Talos board, and once it is done, let me know.";
        let parts = diff(from, to);
        assert_eq!(rebuilt(&parts), to, "kept and inserted give the new text");
        assert_eq!(
            old_words(&parts),
            from.split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>(),
            "kept and deleted give the old words"
        );
        assert_eq!(
            parts,
            vec![
                del("so "),
                ins("So "),
                same("I think we should check the "),
                del("board "),
                ins("Talos board, "),
                same("and "),
                del("then "),
                same("once it is "),
                del("done "),
                ins("done, "),
                same("let me "),
                del("know "),
                ins("know."),
            ],
            "each change in place"
        );
        for pair in parts.windows(2) {
            assert_ne!(pair[0].kind, pair[1].kind, "no two neighbours of one kind");
        }
    }

    #[test]
    fn a_change_between_repeated_words_prefers_deleting_first() {
        assert_eq!(
            diff("a x a", "a y a"),
            vec![same("a "), del("x "), ins("y "), same("a")],
            "aligned on both a's"
        );
        assert_eq!(
            diff("x a b", "a b x"),
            vec![del("x "), same("a b "), ins("x")],
            "a moved word is a deletion and an insertion"
        );
        assert_eq!(
            diff("a b", "b a"),
            vec![del("a "), same("b "), ins("a")],
            "a tie deletes first"
        );
    }

    /// `first`, then the words `w1` to `w<n-2>`, then `last`: n words, each
    /// followed by a space.
    fn framed(first: &str, n: usize, last: &str) -> String {
        let mut text = format!("{first} ");
        for i in 1..n.saturating_sub(1) {
            text.push('w');
            text.push_str(&i.to_string());
            text.push(' ');
        }
        text.push_str(last);
        text.push(' ');
        text
    }

    #[test]
    fn a_middle_past_the_cell_limit_is_replaced_whole() {
        assert_eq!(MAX_CELLS, 4_000_000, "pinned");
        let at_limit = diff(&framed("x0", 2_000, "y0"), &framed("x1", 2_000, "y1"));
        assert_eq!(
            at_limit.iter().map(|c| c.kind).collect::<Vec<_>>(),
            vec![
                ChangeKind::Deleted,
                ChangeKind::Inserted,
                ChangeKind::Same,
                ChangeKind::Deleted,
                ChangeKind::Inserted
            ],
            "2,000 by 2,000 words still align"
        );
        let (from, to) = (framed("x0", 2_001, "y0"), framed("x1", 2_001, "y1"));
        assert_eq!(
            diff(&from, &to),
            vec![del(&from), ins(&to)],
            "2,001 by 2,001 words are replaced whole"
        );
        let wide = diff(&format!("start {from}end"), &format!("start {to}end"));
        assert_eq!(
            wide.first(),
            Some(&same("start ")),
            "the common start stays"
        );
        assert_eq!(wide.last(), Some(&same("end")), "and the common end");
        assert_eq!(wide.len(), 4, "around one deletion and one insertion");
    }
}
