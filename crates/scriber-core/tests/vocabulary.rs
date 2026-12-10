//! The transcriber prompt.

#[cfg(test)]
mod tests {
    use scriber_core::vocabulary::{
        MAX_PROMPT_CHARS, PREFIX, SEPARATOR, STYLE, VocabularyOrder, glossary, glossary_ordered,
        prompt, prompt_for, prompt_for_budget,
    };

    #[test]
    fn the_format_is_pinned() {
        assert_eq!(
            STYLE, "Here's what I need. First, check the board; then, once it's done, let me know.",
            "style"
        );
        assert_eq!(STYLE.chars().count(), 78, "style length");
        assert_eq!(PREFIX, "Glossary: ", "prefix");
        assert_eq!(SEPARATOR, ", ", "separator");
        assert_eq!(MAX_PROMPT_CHARS, 500, "limit");
    }

    #[test]
    fn terms_are_listed_in_file_order() {
        assert_eq!(
            prompt("talos\nagent-gtd\nPersonal KB\n"),
            "Here's what I need. First, check the board; then, once it's done, let me know. Glossary: talos, agent-gtd, Personal KB.",
            "three terms"
        );
        assert_eq!(
            prompt("one"),
            format!("{STYLE} Glossary: one."),
            "one term, no separator"
        );
    }

    #[test]
    fn blanks_comments_and_whitespace_are_ignored() {
        let file = "# my terms\n\n  talos  \r\n   # indented comment\n\tC#\n";
        assert_eq!(
            prompt(file),
            format!("{STYLE} Glossary: talos, C#."),
            "trimmed, comments gone"
        );
    }

    #[test]
    fn no_terms_gives_the_style_sentence_alone() {
        assert_eq!(prompt(""), STYLE, "empty file");
        assert_eq!(
            prompt("# only a comment\n\n   \n"),
            STYLE,
            "nothing but comments and blanks"
        );
        assert_eq!(prompt("\u{7}\n\u{0}\n"), STYLE, "only control characters");
    }

    #[test]
    fn control_characters_are_removed_and_a_term_of_nothing_else_is_skipped() {
        assert_eq!(
            prompt("a\u{0}b\n\u{7}\nc"),
            format!("{STYLE} Glossary: ab, c."),
            "stripped"
        );
    }

    #[test]
    fn a_term_ending_in_a_period_is_not_deduplicated() {
        assert_eq!(
            prompt("Inc."),
            format!("{STYLE} Glossary: Inc.."),
            "period appended regardless"
        );
    }

    #[test]
    fn the_prompt_stops_at_the_limit() {
        let fits = MAX_PROMPT_CHARS - STYLE.chars().count() - 1 - PREFIX.len() - 1;
        assert_eq!(fits, 410, "room for terms");
        let x = "x".repeat(fits);
        let got = prompt(&x);
        assert_eq!(got, format!("{STYLE} {PREFIX}{x}."), "exactly at the limit");
        assert_eq!(got.chars().count(), 500, "500 characters");
        assert_eq!(prompt(&"x".repeat(fits + 1)), STYLE, "one over");
    }

    #[test]
    fn the_separator_counts_and_the_first_term_that_overflows_ends_the_list() {
        let fits = MAX_PROMPT_CHARS - STYLE.chars().count() - 1 - PREFIX.len() - 1;
        let rest = fits - 1 - SEPARATOR.len();
        assert_eq!(rest, 407, "room after the first term");
        let b = "b".repeat(rest);
        let got = prompt(&format!("a\n{b}"));
        assert_eq!(
            got,
            format!("{STYLE} {PREFIX}a{SEPARATOR}{b}."),
            "fits exactly"
        );
        assert_eq!(got.chars().count(), 500, "500 characters");
        assert_eq!(
            prompt(&format!("a\n{}\nz", "b".repeat(rest + 1))),
            format!("{STYLE} {PREFIX}a."),
            "the overflowing term and everything after it are left out"
        );
    }

    #[test]
    fn the_limit_counts_characters_not_bytes() {
        let fits = MAX_PROMPT_CHARS - STYLE.chars().count() - 1 - PREFIX.len() - 1;
        let got = prompt(&"\u{e9}".repeat(fits));
        assert_ne!(got, STYLE, "kept");
        assert_eq!(got.chars().count(), 500, "500 characters");
        assert!(got.len() > 500, "more bytes than characters");
    }

    #[test]
    fn terms_are_cleaned_like_the_prompt() {
        assert_eq!(
            scriber_core::vocabulary::terms("  Claude \n# c\n\nAgent\u{7}GTD\n"),
            vec!["Claude".to_string(), "AgentGTD".to_string()],
            "trimmed, comments and blanks skipped, control characters removed"
        );
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn learned_terms_come_first_in_the_glossary() {
        assert_eq!(
            glossary(&strings(&["tightbeam"]), &strings(&["Rust", "TightBeam"])),
            strings(&["tightbeam", "Rust"]),
            "learned first, case-insensitive duplicates dropped"
        );
        assert_eq!(
            glossary(&[], &strings(&["Rust"])),
            strings(&["Rust"]),
            "vocabulary alone"
        );
        assert_eq!(prompt_for(&[]), prompt(""), "no terms");
        assert_eq!(
            prompt_for(&strings(&["a", "b"])),
            prompt("a\nb\n"),
            "the same rule"
        );
    }

    #[test]
    fn vocabulary_first_preserves_vocabulary_order_and_spelling_and_appends_learned() {
        assert_eq!(
            VocabularyOrder::default(),
            VocabularyOrder::LearnedFirst,
            "default order is LearnedFirst"
        );
        let learned = strings(&["tightbeam", "OnlyLearned", "VORTAC"]);
        let vocab = strings(&["Rust", "TightBeam", "Vortac"]);
        assert_eq!(
            glossary_ordered(VocabularyOrder::LearnedFirst, &learned, &vocab),
            glossary(&learned, &vocab),
            "LearnedFirst matches glossary"
        );
        assert_eq!(
            glossary_ordered(VocabularyOrder::VocabularyFirst, &learned, &vocab),
            strings(&["Rust", "TightBeam", "Vortac", "OnlyLearned"]),
            "vocabulary order and spelling preserved; absent learned terms appended"
        );
        assert_eq!(
            glossary_ordered(VocabularyOrder::VocabularyFirst, &learned, &[]),
            learned,
            "learned alone when vocabulary is empty"
        );
        assert_eq!(
            glossary_ordered(VocabularyOrder::VocabularyFirst, &[], &vocab),
            vocab,
            "vocabulary alone when learned is empty"
        );
    }

    #[test]
    fn prompt_for_budget_enforces_whole_term_unicode_character_limits() {
        // STYLE (78) + " " (1) + "Glossary: " (10) = 89 chars; + "." (1) = 90 chars overhead.
        // A budget of 100 leaves exactly 10 Unicode scalar values for terms and separators.
        let exact = "é".repeat(10);
        let got_exact = prompt_for_budget(std::slice::from_ref(&exact), 100);
        assert_eq!(
            got_exact,
            format!("{STYLE} {PREFIX}{exact}."),
            "10 multi-byte Unicode scalar values fit exactly within a 100-char budget"
        );
        assert_eq!(got_exact.chars().count(), 100, "exact char count");
        assert!(got_exact.len() > 100, "counts Unicode chars, not bytes");

        let too_long = "é".repeat(11);
        assert_eq!(
            prompt_for_budget(&[too_long, "z".to_string()], 100),
            STYLE,
            "first overflowing Unicode term stops list without splitting or skipping to shorter later terms"
        );

        let two_exact = vec!["αβ".to_string(), "é".repeat(6), "z".to_string()];
        let got_two = prompt_for_budget(&two_exact, 100);
        assert_eq!(
            got_two,
            format!("{STYLE} {PREFIX}αβ{SEPARATOR}{}.", "é".repeat(6)),
            "two Unicode terms + separator fit exactly at 100 chars; trailing term excluded"
        );
        assert_eq!(got_two.chars().count(), 100, "exact 100-char prompt");

        let second_overflows = vec!["αβ".to_string(), "é".repeat(7), "z".to_string()];
        assert_eq!(
            prompt_for_budget(&second_overflows, 100),
            format!("{STYLE} {PREFIX}αβ."),
            "second overflowing Unicode term stops list whole without adding later 'z'"
        );

        assert_eq!(
            prompt_for_budget(&strings(&["a"]), 90),
            STYLE,
            "90-char budget has no room for a 1-char term plus final period"
        );
        assert_eq!(
            prompt_for_budget(&strings(&["a"]), 91),
            format!("{STYLE} {PREFIX}a."),
            "91-char budget fits a 1-char term plus final period"
        );
        assert_eq!(
            prompt_for_budget(&strings(&["talos", "Scriber"]), MAX_PROMPT_CHARS),
            prompt_for(&strings(&["talos", "Scriber"])),
            "prompt_for matches prompt_for_budget at MAX_PROMPT_CHARS"
        );
    }
}
