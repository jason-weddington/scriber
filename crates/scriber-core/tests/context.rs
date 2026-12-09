//! The context extraction rules: how a turn is tokenized, what is discarded,
//! what is kept, and how the terms are deduped, ordered and truncated.

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use scriber_core::context::{MAX_TERMS, excerpt, spoken_forms, terms};
    use scriber_core::vocabulary::MAX_PROMPT_CHARS;

    fn strings(turns: &[&str]) -> Vec<String> {
        turns.iter().map(|s| (*s).to_string()).collect()
    }

    /// [`terms`] over `turns` with a lexicon that knows no word, which leaves keep
    /// rules (a)-(d) alone.
    fn kept(turns: &[&str]) -> Vec<String> {
        terms(&strings(turns), Some(&|_: &str| false), MAX_TERMS)
    }

    #[test]
    fn the_context_term_budget_is_thirty() {
        assert_eq!(scriber_core::context::MAX_TERMS, 30, "context terms");
        assert_eq!(MAX_TERMS, 30, "the constant");
    }

    #[test]
    fn a_turn_is_split_on_whitespace_and_backticks_and_trimmed_at_its_edges() {
        assert_eq!(
            terms(
                &["run `kb_search` and @tightbeam".to_string()],
                Some(&|word: &str| ["run", "and"].contains(&word)),
                MAX_TERMS
            ),
            ["kb_search", "@tightbeam"],
            "the pieces keep `kb_search` (rule c) and `@tightbeam` (symbol mention)"
        );
    }

    #[test]
    fn a_piece_that_starts_with_a_tilde_is_dropped_before_trimming() {
        assert_eq!(kept(&["~/notes.md"]), Vec::<String>::new(), "a path");
        assert_eq!(kept(&["~"]), Vec::<String>::new(), "bare ~");
        assert_eq!(
            kept(&["~ StreamRecorder"]),
            ["StreamRecorder"],
            "the other piece survives"
        );
    }

    #[test]
    fn a_slash_discards_a_token() {
        assert_eq!(
            kept(&["https://example.com"]),
            Vec::<String>::new(),
            "a URL"
        );
        assert_eq!(kept(&["src/lib/bridge.ts"]), Vec::<String>::new(), "a path");
    }

    #[test]
    fn a_www_prefix_discards_a_token() {
        assert_eq!(kept(&["www.example.com"]), Vec::<String>::new(), "a host");
    }

    #[test]
    fn a_backslash_discards_a_token() {
        assert_eq!(
            kept(&["C:\\StreamRecorder"]),
            Vec::<String>::new(),
            "a Windows path"
        );
    }

    #[test]
    fn a_token_of_digits_and_separators_alone_is_discarded() {
        for token in ["9:43", "9.43", "1,000.50", "2026-11-08"] {
            assert_eq!(kept(&[token]), Vec::<String>::new(), "{token}");
        }
    }

    #[test]
    fn a_token_with_a_long_hex_run_is_discarded() {
        assert_eq!(kept(&["f82e306a"]), Vec::<String>::new(), "a hash");
        assert_eq!(
            kept(&["tsk_01a1b2c3"]),
            Vec::<String>::new(),
            "an id with a hash in it"
        );
    }

    #[test]
    fn a_token_longer_than_forty_characters_is_discarded() {
        let long = format!("{}2", "a1".repeat(20));
        assert_eq!(long.len(), 41, "41 characters");
        assert_eq!(kept(&[&long]), Vec::<String>::new(), "too long");
    }

    #[test]
    fn both_boundaries_are_kept() {
        assert_eq!(
            terms(&["f82e306".to_string()], Some(&|_: &str| false), MAX_TERMS),
            ["f82e306"],
            "seven hex characters"
        );
        let forty = "a1".repeat(20);
        assert_eq!(forty.len(), 40, "40 characters");
        assert_eq!(
            terms(
                std::slice::from_ref(&forty),
                Some(&|_: &str| false),
                MAX_TERMS
            ),
            [forty],
            "exactly forty characters"
        );
    }

    #[test]
    fn a_one_character_token_is_kept_by_no_rule() {
        assert_eq!(kept(&["a"]), Vec::<String>::new(), "too short and no rule");
    }

    #[test]
    fn a_lowercase_followed_by_an_uppercase_keeps_a_token() {
        let known = ["streamrecorder", "iphone"];
        let ask = |word: &str| known.contains(&word);
        let is_word: Option<&dyn Fn(&str) -> bool> = Some(&ask);
        assert_eq!(
            terms(&["StreamRecorder iPhone".to_string()], is_word, MAX_TERMS),
            ["StreamRecorder", "iPhone"],
            "camel case needs no lexicon"
        );
        assert_eq!(
            terms(&["streamrecorder".to_string()], is_word, MAX_TERMS),
            Vec::<String>::new(),
            "the plain word is known"
        );
    }

    #[test]
    fn a_digit_and_a_letter_keeps_a_token() {
        assert_eq!(kept(&["qwen3.8 v4"]), ["qwen3.8", "v4"], "versions");
    }

    #[test]
    fn an_inner_separator_between_alphanumerics_keeps_a_token() {
        assert_eq!(
            terms(
                &strings(&["scriber-core kb_search node.js"]),
                Some(&|_: &str| true),
                MAX_TERMS
            ),
            ["scriber-core", "kb_search", "node.js"],
            "the separators"
        );
        assert_eq!(
            terms(&strings(&["a--b"]), Some(&|_: &str| true), MAX_TERMS),
            Vec::<String>::new(),
            "a double separator has a non-alphanumeric neighbour"
        );
        assert_eq!(
            terms(&strings(&["core-"]), Some(&|_: &str| false), MAX_TERMS),
            ["core"],
            "the trailing separator was trimmed"
        );
    }

    #[test]
    fn a_short_all_caps_acronym_keeps_a_token() {
        assert_eq!(
            terms(
                &strings(&["GTD RCA GTDS"]),
                Some(&|_: &str| true),
                MAX_TERMS
            ),
            ["GTD", "RCA", "GTDS"],
            "two to six capitals"
        );
        assert_eq!(
            terms(&strings(&["GTDSXZQ Gtd"]), Some(&|_: &str| true), MAX_TERMS),
            Vec::<String>::new(),
            "too long, and not all caps"
        );
    }

    #[test]
    fn the_lexicon_branch_needs_a_lexicon_and_three_letters() {
        assert_eq!(
            terms(&strings(&["yukara"]), Some(&|_: &str| false), MAX_TERMS),
            ["yukara"],
            "an unknown word"
        );
        assert_eq!(
            terms(&strings(&["yukara"]), Some(&|_: &str| true), MAX_TERMS),
            Vec::<String>::new(),
            "a known word"
        );
        assert_eq!(
            terms(&strings(&["yukara"]), None, MAX_TERMS),
            Vec::<String>::new(),
            "no lexicon disables the rule"
        );
        assert_eq!(
            terms(&strings(&["StreamRecorder"]), None, MAX_TERMS),
            ["StreamRecorder"],
            "rule (a) needs no lexicon"
        );
    }

    #[test]
    fn unicode_letters_are_alphabetic() {
        assert_eq!(
            terms(&strings(&["naïve"]), Some(&|_: &str| false), MAX_TERMS),
            ["naïve"],
            "a lowercase word"
        );
        assert_eq!(
            terms(&strings(&["Ñandú"]), Some(&|_: &str| false), MAX_TERMS),
            ["Ñandú"],
            "a capitalised word"
        );
    }

    #[test]
    fn the_lexicon_is_asked_only_for_an_unmatched_alphabetic_token_lowercased() {
        let asked = RefCell::new(Vec::new());
        let ask = |word: &str| {
            asked.borrow_mut().push(word.to_string());
            false
        };
        let _first = terms(
            &strings(&["Gtd streamrecorder a--b"]),
            Some(&ask),
            MAX_TERMS,
        );
        assert_eq!(*asked.borrow(), ["gtd", "streamrecorder"], "asked");

        let later = RefCell::new(Vec::new());
        let ask_later = |word: &str| {
            later.borrow_mut().push(word.to_string());
            false
        };
        let _second = terms(
            &strings(&["StreamRecorder kb_search"]),
            Some(&ask_later),
            MAX_TERMS,
        );
        assert_eq!(*later.borrow(), Vec::<String>::new(), "both kept earlier");
    }

    #[test]
    fn the_first_spelling_wins_and_every_occurrence_counts() {
        assert_eq!(
            kept(&["StreamRecorder streamrecorder"]),
            ["StreamRecorder"],
            "one key, the first spelling"
        );
    }

    #[test]
    fn terms_are_ordered_by_frequency_then_recency_then_first_appearance() {
        assert_eq!(kept(&["Alpha Beta"]), ["Alpha", "Beta"], "first appearance");
        assert_eq!(kept(&["Alpha", "Beta"]), ["Beta", "Alpha"], "most recent");
        assert_eq!(
            kept(&["Alpha Beta", "Beta"]),
            ["Beta", "Alpha"],
            "frequency first"
        );
        assert_eq!(
            terms(&strings(&["Alpha Beta Gamma"]), Some(&|_: &str| false), 2),
            ["Alpha", "Beta"],
            "truncated to max"
        );
        assert_eq!(kept(&[]), Vec::<String>::new(), "no turns");
        assert_eq!(kept(&[""]), Vec::<String>::new(), "an empty turn");
        assert_eq!(
            terms(&strings(&["Alpha"]), Some(&|_: &str| false), 0),
            Vec::<String>::new(),
            "no room"
        );
    }

    #[test]
    fn without_a_lexicon_only_the_shape_rules_keep_a_token() {
        assert_eq!(
            terms(&strings(&["Alpha Beta"]), None, MAX_TERMS),
            Vec::<String>::new(),
            "ordinary words"
        );
        assert_eq!(
            terms(&strings(&["Gamma"]), None, MAX_TERMS),
            Vec::<String>::new(),
            "one word"
        );
    }

    #[test]
    fn all_six_symbol_shapes_are_retained_verbatim_with_or_without_lexicon() {
        let turn = "route (/56), run `/model` and “/grill-me”? pass \"--release\" and '--no-verify'; edit .env, [.toml], and (.env.local)! check {$HOME} and <$XDG_CONFIG_HOME> then ping @vortac-lead: and ‘@tightbeam’.";
        let expected = [
            "/56",
            "/model",
            "/grill-me",
            "--release",
            "--no-verify",
            ".env",
            ".toml",
            ".env.local",
            "$HOME",
            "$XDG_CONFIG_HOME",
            "@vortac-lead",
            "@tightbeam",
        ];
        assert_eq!(
            terms(&strings(&[turn]), None, MAX_TERMS),
            expected,
            "retained verbatim with no lexicon"
        );
        assert_eq!(
            terms(&strings(&[turn]), Some(&|_: &str| true), MAX_TERMS),
            expected,
            "retained verbatim even when lexicon knows every body"
        );
        let asked = RefCell::new(Vec::new());
        let ask = |word: &str| {
            asked.borrow_mut().push(word.to_string());
            true
        };
        assert_eq!(
            terms(
                &strings(&["/0 /128 /ws --all .rs $PWD @n5"]),
                Some(&ask),
                MAX_TERMS
            ),
            ["/0", "/128", "/ws", "--all", ".rs", "$PWD", "@n5"],
            "boundary lengths and CIDR endpoints"
        );
        assert_eq!(
            *asked.borrow(),
            Vec::<String>::new(),
            "symbol tokens never query the lexicon"
        );
    }

    #[test]
    fn non_symbol_forms_never_yield_symbol_prefixed_terms() {
        let cases = [
            "/etc/hosts",
            "/usr/local/bin",
            "src/lib/bridge.ts",
            "~/notes.md",
            "~/.env",
            "(~/notes.md)",
            "https://example.com",
            "http://localhost:8080/api",
            "www.example.com",
            "2026-11-08",
            "12/05/2026",
            "foo/bar",
            "--",
            "---flag",
            "-p",
            "-rf",
            "-6",
            ".5",
            "...and",
            "$50",
            "$12.99",
            "user@example.com",
            "#42",
            "#general",
            ":8080",
            "/129",
            "/2026",
            "/08",
            "/+56",
            "/a",
            "//model",
            "/model/",
            "--a",
            "--foo-",
            "--foo--bar",
            ".a",
            ".env..local",
            ".env-",
            "*.toml",
            "$a",
            "$HOME_",
            "$foo-bar",
            "@a",
            "@10",
            "@@user",
            "@user-",
            "@example.com",
        ];
        let is_symbol_prefixed = |term: &String| {
            term.starts_with('/')
                || term.starts_with('-')
                || term.starts_with('.')
                || term.starts_with('$')
                || term.starts_with('@')
                || term.starts_with('#')
                || term.starts_with(':')
        };
        for case in cases {
            for found in [terms(&strings(&[case]), None, MAX_TERMS), kept(&[case])] {
                assert!(
                    !found.iter().any(is_symbol_prefixed),
                    "unexpected symbol term from {case:?}: {found:?}"
                );
            }
        }
        for empty_case in [
            "/etc/hosts",
            "~/notes.md",
            "~/.env",
            "(~/notes.md)",
            "https://example.com",
            "2026-11-08",
            "foo/bar",
            "--",
            "-p",
            "-rf",
            "-6",
            ".5",
            "$50",
            "$12.99",
            "#42",
            ":8080",
        ] {
            assert_eq!(
                kept(&[empty_case]),
                Vec::<String>::new(),
                "completely dropped: {empty_case}"
            );
        }
    }

    #[test]
    fn symbol_terms_share_length_hex_dedupe_ranking_and_cap_with_ordinary_terms() {
        let forty = format!("--{}", "g".repeat(38));
        let forty_one = format!("--{}", "g".repeat(39));
        assert_eq!(forty.len(), 40, "40 chars");
        assert_eq!(forty_one.len(), 41, "41 chars");
        assert_eq!(
            terms(
                &strings(&[&format!("{forty} {forty_one} /f82e306 /f82e306a @deadbeef")]),
                None,
                MAX_TERMS
            ),
            [forty.as_str(), "/f82e306"],
            "40-char and 7-hex symbol terms kept; 41-char and 8-hex discarded"
        );

        assert_eq!(
            terms(
                &strings(&[
                    "$HOME and StreamRecorder",
                    "$home and --release",
                    "--RELEASE"
                ]),
                None,
                MAX_TERMS
            ),
            ["--release", "$HOME", "StreamRecorder"],
            "case-insensitive dedupe keeps first spelling and ranks by frequency then recency"
        );

        assert_eq!(
            terms(
                &strings(&["StreamRecorder /56 kb_search --release .env"]),
                None,
                3
            ),
            ["StreamRecorder", "/56", "kb_search"],
            "ordinary and symbol terms share one max cap"
        );
    }

    #[test]
    fn spoken_forms_returns_ordered_aliases_for_all_six_shapes() {
        assert_eq!(
            spoken_forms("/56"),
            ["slash 56", "forward slash 56"],
            "cidr"
        );
        assert_eq!(
            spoken_forms("/0"),
            ["slash 0", "forward slash 0"],
            "cidr zero"
        );
        assert_eq!(
            spoken_forms("/128"),
            ["slash 128", "forward slash 128"],
            "cidr 128"
        );
        assert_eq!(
            spoken_forms("/model"),
            ["slash model", "forward slash model"],
            "slash command"
        );
        assert_eq!(
            spoken_forms("/grill-me"),
            ["slash grill me", "forward slash grill me"],
            "hyphenated slash command"
        );
        assert_eq!(
            spoken_forms("/kb_search"),
            ["slash kb search", "forward slash kb search"],
            "underscored slash command"
        );
        assert_eq!(
            spoken_forms("--release"),
            ["dash dash release", "double dash release"],
            "long flag"
        );
        assert_eq!(
            spoken_forms("--no-verify"),
            ["dash dash no verify", "double dash no verify"],
            "hyphenated long flag"
        );
        assert_eq!(spoken_forms(".env"), ["dot env"], "dotfile");
        assert_eq!(spoken_forms(".toml"), ["dot toml"], "extension");
        assert_eq!(
            spoken_forms(".env.local"),
            ["dot env dot local"],
            "multi-dot dotfile"
        );
        assert_eq!(
            spoken_forms(".pre-commit"),
            ["dot pre commit"],
            "hyphenated dotfile"
        );
        assert_eq!(
            spoken_forms("$HOME"),
            ["dollar home", "dollar sign home"],
            "env var"
        );
        assert_eq!(
            spoken_forms("$XDG_CONFIG_HOME"),
            ["dollar xdg config home", "dollar sign xdg config home"],
            "underscored env var"
        );
        assert_eq!(
            spoken_forms("@vortac-lead"),
            ["at vortac lead"],
            "hyphenated mention"
        );
        assert_eq!(spoken_forms("@tightbeam"), ["at tightbeam"], "mention");
    }

    #[test]
    fn spoken_forms_is_empty_for_unrecognized_spellings() {
        for invalid in [
            "",
            "model",
            "StreamRecorder",
            "/",
            "/129",
            "/08",
            "/+56",
            "/a",
            "/etc/hosts",
            "//model",
            "/model/",
            "--",
            "---flag",
            "--a",
            "--foo-",
            "--foo--bar",
            "-p",
            "-rf",
            "-6",
            ".",
            ".5",
            ".a",
            "...and",
            ".env.",
            ".env..local",
            "$",
            "$50",
            "$12.99",
            "$a",
            "$HOME_",
            "$foo-bar",
            "@",
            "@a",
            "@10",
            "user@example.com",
            "@example.com",
            "#42",
            "#general",
            ":8080",
            "(--release)",
        ] {
            assert_eq!(
                spoken_forms(invalid),
                Vec::<String>::new(),
                "unrecognized spelling {invalid:?}"
            );
        }
    }

    #[test]
    fn excerpt_trims_skips_blanks_joins_with_lf_and_bounds_newest_unicode_suffix() {
        assert_eq!(
            excerpt(&[], MAX_PROMPT_CHARS),
            None,
            "no turns produce None"
        );
        assert_eq!(
            excerpt(&strings(&["", "   ", "\t\r\n"]), MAX_PROMPT_CHARS),
            None,
            "blank turns produce None"
        );
        assert_eq!(
            excerpt(&strings(&["hello"]), 0),
            None,
            "zero budget produces None"
        );

        assert_eq!(
            excerpt(
                &strings(&[
                    "  first turn  ",
                    "   ",
                    "\t\n",
                    "\r\nsecond turn\t",
                    "  third turn  ",
                ]),
                MAX_PROMPT_CHARS,
            ),
            Some("first turn\nsecond turn\nthird turn".to_string()),
            "trims turns, skips blanks, joins with LF in chronological order"
        );

        // Newest-first retention with chronological output:
        // "oldest\nmiddle\nnewest" has 20 chars; "middle\nnewest" has 13 chars.
        let three = strings(&["oldest", "middle", "newest"]);
        assert_eq!(
            excerpt(&three, 20),
            Some("oldest\nmiddle\nnewest".to_string()),
            "exact full length is kept"
        );
        assert_eq!(
            excerpt(&three, 13),
            Some("middle\nnewest".to_string()),
            "newest suffix retains newer turns in chronological order"
        );
        assert_eq!(
            excerpt(&three, 14),
            Some("middle\nnewest".to_string()),
            "leading LF at suffix cut is trimmed"
        );
        assert_eq!(
            excerpt(&strings(&["prefix   newest"]), 8),
            Some("newest".to_string()),
            "leading whitespace at suffix cut inside a turn is trimmed"
        );

        // Oversized multi-byte Unicode turn counts Unicode scalar values, not bytes.
        let emoji_prefix = "🎉".repeat(MAX_PROMPT_CHARS + 25);
        let tail = "café";
        let oversized = vec![format!("{emoji_prefix}{tail}")];
        let got = excerpt(&oversized, MAX_PROMPT_CHARS).unwrap();
        assert_eq!(
            got.chars().count(),
            MAX_PROMPT_CHARS,
            "bounded by MAX_PROMPT_CHARS Unicode scalar values"
        );
        assert!(
            got.len() > MAX_PROMPT_CHARS,
            "byte length exceeds MAX_PROMPT_CHARS for multi-byte Unicode"
        );
        assert!(
            got.ends_with(tail),
            "retains the newest Unicode suffix verbatim"
        );
        assert_eq!(
            got,
            format!(
                "{}{tail}",
                "🎉".repeat(MAX_PROMPT_CHARS - tail.chars().count())
            ),
            "exact newest MAX_PROMPT_CHARS Unicode scalar values"
        );
    }
}
