//! The cleanup pass's request and the sanity check on the model's reply.

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use scriber_core::cleanup::{
        CLEANED, FAILED, MAX_TERMS, MIN_WORDS_FOR_RATIO, NEW_WORDS_MIN, NEW_WORDS_PER, OFF, PROMPT,
        Reject, Replacement, Reply, UNCHANGED, accept, accept_reply, accept_reply_with_lexicon,
        filter, learned_terms, learned_terms_with_lexicon, request, spelled,
    };
    use scriber_core::ports::Lexicon;

    struct FakeLexicon(BTreeSet<String>);

    impl FakeLexicon {
        fn new(words: &[&str]) -> Self {
            Self(words.iter().map(|w| w.to_lowercase()).collect())
        }
    }

    impl Lexicon for FakeLexicon {
        fn is_word(&self, word: &str) -> bool {
            self.0.contains(word)
        }
    }

    struct AlwaysLexicon;

    impl Lexicon for AlwaysLexicon {
        fn is_word(&self, _word: &str) -> bool {
            true
        }
    }

    const RAW30: &str = "Tell the team I mean, I mean, what they really meant was, but what I actually meant was the deploy moves to Wednesday and the release notes go out Thursday.";

    const CLAWED: &str = "Ask Clawed to check the board.";

    const TWENTY: &str = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty.";

    fn terms(list: &[&str]) -> Vec<String> {
        list.iter().map(|t| (*t).to_string()).collect()
    }

    #[test]
    fn the_constants_are_pinned() {
        const S1: &str = "You correct a dictated transcript. Make only five kinds of change.";
        const S2: &str = "First, where a word or phrase was misheard and sounds closely like one of the glossary terms (and fits the sentence), replace it with that term spelled exactly as in the glossary; never replace an unrelated name or foreign word just because it starts with a similar sound.";
        const S_APP: &str = "A glossary line of the form \"TERM (spoken: WORDS)\" means the speaker says WORDS aloud for TERM (multiple alternatives are separated by \" or \"), so where the transcript has any of those spoken forms, or something that sounds closely like them, write TERM spelled exactly as it appears before the parenthesis; never write \"(spoken:\" or the parenthesis in the transcript.";
        const S3: &str = "Second, where the speaker explicitly spells out a word or name inside the transcript (for example, \"X is spelled A-B-C\"), use that spelling in normal title case (not all-caps unless it is an acronym) everywhere that word or name appears in the transcript (fixing any phonetic mishearing, including when joined to another word), while keeping the speaker's spelling sentence intact unless they were correcting a false start.";
        const S4: &str = "Third, where the speaker corrected themselves while speaking (a false start, a repeated phrase, or words such as \"I mean\" or \"what I actually meant was\"), work out what they were trying to say. If their final restatement says it cleanly, keep that restatement exactly as spoken. If it does not, write what they were trying to say in words that match the rest of the transcript, its vocabulary and its tone, adding as few words they did not say as you can. Either way, delete the abandoned words.";
        const S5: &str = "Fourth, where a clock time followed by a.m. or p.m. has a dot between the hour and the minutes, change the dot to a colon: 9.43 a.m. becomes 9:43 a.m. Leave every other number unchanged, including version numbers and decimals.";
        const S_EMAIL: &str = "Fifth, where the speaker dictates an email address, write it in standard lowercase local@domain form with no spaces: \"jane.doe at example.com\" becomes \"jane.doe@example.com\", \"jane dot doe at example dot com\" becomes \"jane.doe@example.com\", \"alex underscore smith at company dot org\" becomes \"alex_smith@company.org\", and \"sam plus billing at acme dot io\" becomes \"sam+billing@acme.io\". Keep surrounding sentence punctuation, and leave non-email phrases like \"look at example.com\" or \"hosted at github.com\" unchanged.";
        const S6: &str = "Change nothing else: keep every other word, the word order, the spelling, the punctuation and the paragraph breaks exactly as they are. Do not rephrase, summarize, add, explain or answer anything else in the transcript.";
        const S7: &str = "Record every change you make (or any spelled-out word, with `from` and `to` equal when already spelled right) in `replacements`, every new word or proper name the speaker spelled out in `learned` in normal title case (never email addresses), and the corrected transcript in `transcript` (unchanged when nothing needs changing).";
        assert_eq!(MAX_TERMS, 200, "terms");
        assert_eq!(MIN_WORDS_FOR_RATIO, 20, "ratio floor");
        assert_eq!(NEW_WORDS_MIN, 3, "new words min");
        assert_eq!(NEW_WORDS_PER, 20, "new words per");
        assert_eq!(
            [OFF, CLEANED, UNCHANGED, FAILED],
            ["off", "cleaned", "unchanged", "failed"],
            "labels"
        );
        assert_eq!(
            PROMPT,
            [S1, S2, S_APP, S3, S4, S5, S_EMAIL, S6, S7].join(" "),
            "prompt"
        );
        assert!(
            PROMPT
                .starts_with("You correct a dictated transcript. Make only five kinds of change."),
            "opens with rule one"
        );
        assert!(!PROMPT.contains("four kinds"), "five rules");
        assert!(
            !PROMPT.contains("Reply with the corrected transcript only"),
            "no closing reply sentence"
        );
    }

    #[test]
    fn the_reply_shape_is_pinned() {
        assert_eq!(
            Reply::new("a"),
            Reply {
                replacements: vec![],
                learned: vec![],
                transcript: "a".to_string(),
            },
            "new"
        );
        assert_eq!(Reply::default(), Reply::new(""), "default");
        assert_eq!(
            serde_json::from_str::<Reply>(r#"{"transcript":"t"}"#).unwrap(),
            Reply::new("t"),
            "absent arrays"
        );
        assert_eq!(
            serde_json::to_string(&Reply::new("t")).unwrap(),
            r#"{"replacements":[],"learned":[],"transcript":"t"}"#,
            "order"
        );
        let full = Reply {
            replacements: vec![Replacement {
                from: "Clawed".to_string(),
                to: "Claude".to_string(),
            }],
            learned: vec!["Claude".to_string()],
            transcript: "Ask Claude to check the board.".to_string(),
        };
        assert_eq!(
            serde_json::from_str::<Reply>(&serde_json::to_string(&full).unwrap()).unwrap(),
            full,
            "round trip"
        );
    }

    #[test]
    fn spelled_finds_spelled_out_words() {
        assert_eq!(spelled("Y-A-G-U-R-A."), ["yagura"], "one");
        assert_eq!(
            spelled("spell it A-I-J-U and the A-I-J-U again"),
            ["aiju"],
            "de-duplicated"
        );
        assert_eq!(spelled("A-B"), Vec::<String>::new(), "two parts");
        assert_eq!(
            spelled("a-1-c"),
            Vec::<String>::new(),
            "a part that is not a letter"
        );
        assert_eq!(spelled("X-Y-Z-th"), Vec::<String>::new(), "a long part");
        assert_eq!(spelled("Zed"), Vec::<String>::new(), "no dashes");
        assert_eq!(spelled(""), Vec::<String>::new(), "empty");
    }

    fn replacement(from: &str, to: &str) -> Replacement {
        Replacement {
            from: from.to_string(),
            to: to.to_string(),
        }
    }

    fn reply_with(replacements: Vec<Replacement>, transcript: &str) -> Reply {
        Reply {
            replacements,
            learned: vec![],
            transcript: transcript.to_string(),
        }
    }

    #[test]
    fn filter_leaves_long_or_numeric_replacements_alone() {
        let raw = "The deploy moves to Wednesday.";
        for from_to in [
            ("the deploy moves to Wednesday", "Deploy is Wednesday"),
            ("two", "2"),
            ("", "x"),
            ("", "alice@example.com"),
        ] {
            let reply = reply_with(vec![replacement(from_to.0, from_to.1)], raw);
            assert_eq!(filter(raw, &reply, &[]), reply, "{from_to:?}");
        }
    }

    #[test]
    fn filter_normalizes_spoken_digits_and_checks_distance_thresholds() {
        for (from, to) in [
            ("zero", "0"),
            ("oh", "0"),
            ("one", "1"),
            ("two", "2"),
            ("three", "3"),
            ("four", "4"),
            ("five", "5"),
            ("six", "6"),
            ("seven", "7"),
            ("eight", "8"),
            ("nine", "9"),
            ("9.43 a.m.", "9:43 a.m."),
            ("pironman zero one", "pironman01"),
            ("pironman oh one", "pironman01"),
            ("n five pro", "n5-pro"),
            ("r seven server", "r7-server"),
            // Exact 2/5 boundary (inclusive): equal length and asymmetric lengths.
            ("ab123", "ab199"),
            ("123", "12345"),
            ("12345", "123"),
        ] {
            let raw = format!("Check {from} now.");
            let reply = reply_with(vec![replacement(from, to)], &format!("Check {to} now."));
            assert_eq!(
                filter(&raw, &reply, &[]),
                reply,
                "valid numeric/threshold replacement {from:?} -> {to:?} is kept"
            );
        }

        for (from, to) in [
            ("two", "3"),
            ("ab123", "ab999"),
            ("source pin won't", "pironman01"),
            ("new projects", "n5-pro"),
            ("land from", "n5-pro"),
        ] {
            let raw = format!("Check {from} now.");
            let reply = reply_with(vec![replacement(from, to)], &format!("Check {to} now."));
            assert_eq!(
                filter(&raw, &reply, &[]),
                Reply::new(raw),
                "distant replacement {from:?} -> {to:?} is reverted"
            );
        }
    }

    #[test]
    fn filter_reverts_all_boundary_safe_occurrences_from_a_single_record() {
        let cases = [
            (
                "OpenCode -> Codex x6 with edges and punctuation",
                "OpenCode, OpenCode! (OpenCode) OpenCode's OpenCode? OpenCode",
                replacement("OpenCode", "Codex"),
                "Codex, Codex! (Codex) Codex's Codex? Codex",
            ),
            (
                "lasso -> Tauri x2",
                "Use lasso then lasso.",
                replacement("lasso", "Tauri"),
                "Use Tauri then Tauri.",
            ),
            (
                "film strip -> PhotoQueue x3",
                "film strip shows film strip and film strip.",
                replacement("film strip", "PhotoQueue"),
                "PhotoQueue shows PhotoQueue and PhotoQueue.",
            ),
            (
                "J -> Cleanr x2 with embedded substrings and Unicode neighbors",
                "J and Cleanrly and myCleanr and Cleanr\u{03b1} and \u{00e9}Cleanr and \u{201c}J\u{201d}\u{2014}ok.",
                replacement("J", "Cleanr"),
                "Cleanr and Cleanrly and myCleanr and Cleanr\u{03b1} and \u{00e9}Cleanr and \u{201c}Cleanr\u{201d}\u{2014}ok.",
            ),
        ];
        for (label, expected, bogus, transcript) in cases {
            let reply = Reply {
                replacements: vec![bogus, replacement("Talus", "Talos")],
                learned: strings(&["Aiju"]),
                transcript: format!("{transcript} Talos."),
            };
            let raw = format!("{expected} Talus.");
            assert_eq!(
                filter(&raw, &reply, &[]),
                Reply {
                    replacements: vec![replacement("Talus", "Talos")],
                    learned: strings(&["Aiju"]),
                    transcript: format!("{expected} Talos."),
                },
                "{label}"
            );
        }
    }

    #[test]
    fn accept_reply_rejects_mixed_raw_target_ambiguity_and_keeps_unambiguous_repairs() {
        let mixed_raw = "Codex works but OpenCode failed";
        let mixed_reply = reply_with(
            vec![replacement("OpenCode", "Codex")],
            "Codex works but Codex failed",
        );
        let filtered = filter(mixed_raw, &mixed_reply, &[]);
        assert_eq!(
            filtered.transcript, "OpenCode works but OpenCode failed",
            "filter reverts every boundary-safe occurrence"
        );
        assert_eq!(
            accept(mixed_raw, &filtered.transcript, &[]),
            Ok("OpenCode works but OpenCode failed".to_string()),
            "mixed filtered candidate passes standalone accept"
        );
        assert_eq!(
            accept_reply(mixed_raw, &mixed_reply, &[], &[]),
            Err(Reject::NewWords),
            "mixed repair with exact-case whole target in raw is rejected"
        );

        let shifted_raw = "codex works but OpenCode failed";
        let shifted_reply = reply_with(
            vec![replacement("OpenCode", "Codex")],
            "codex works but Codex failed",
        );
        assert_eq!(
            accept_reply(shifted_raw, &shifted_reply, &[], &[]),
            Err(Reject::NewWords),
            "mixed repair with case-shifted whole target in raw is rejected"
        );

        let repeat_raw = "OpenCode works and OpenCode failed";
        let repeat_reply = reply_with(
            vec![replacement("OpenCode", "Codex")],
            "Codex works and Codex failed",
        );
        assert_eq!(
            accept_reply(repeat_raw, &repeat_reply, &[], &[]),
            Ok((repeat_raw.to_string(), Vec::new())),
            "repaired non-mixed repeats without whole raw target are accepted"
        );

        let embedded_raw = "Codexing works and OpenCode failed";
        let embedded_reply = reply_with(
            vec![replacement("OpenCode", "Codex")],
            "Codexing works and Codex failed",
        );
        assert_eq!(
            accept_reply(embedded_raw, &embedded_reply, &[], &[]),
            Ok((embedded_raw.to_string(), Vec::new())),
            "raw containing target only as embedded substring is preserved and accepted"
        );

        let spelled_raw = "I want Claude spelled C-L-A-U-D-E.";
        let spelled_reply = reply_with(
            vec![replacement("Claude", "CLAUDE")],
            "I want CLAUDE spelled C-L-A-U-D-E.",
        );
        assert_eq!(
            accept_reply(spelled_raw, &spelled_reply, &[], &[]),
            Ok((spelled_raw.to_string(), Vec::new())),
            "same-key spelled-case reversion is not treated as mixed ambiguity"
        );

        let unreplaced_raw = "Codex works.";
        let unreplaced_reply = reply_with(vec![replacement("OpenCode", "Codex")], "codex works.");
        assert_eq!(
            accept_reply(unreplaced_raw, &unreplaced_reply, &[], &[]),
            Ok(("codex works.".to_string(), Vec::new())),
            "bogus record that replaced nothing in transcript is not ambiguous"
        );
    }

    #[test]
    fn accept_reply_rejects_shared_target_replacement_collisions() {
        let raw = "Check Jason Gaming and Ubuntu-vesttop today.";
        let valid = replacement("Jason Gaming", "jason-gaming");
        let bogus = replacement("Ubuntu-vesttop", "jason-gaming");
        let expected_filtered = "Check Ubuntu-vesttop and Ubuntu-vesttop today.";
        for (label, replacements) in [
            ("valid before bogus", vec![valid.clone(), bogus.clone()]),
            ("bogus before valid", vec![bogus.clone(), valid.clone()]),
        ] {
            let reply = reply_with(replacements, "Check jason-gaming and jason-gaming today.");
            let filtered = filter(raw, &reply, &[]);
            assert_eq!(
                filtered,
                reply_with(vec![valid.clone()], expected_filtered),
                "filter keeps exact replace-all result ({label})"
            );
            assert_eq!(
                accept(raw, &filtered.transcript, &[]),
                Ok(expected_filtered.to_string()),
                "standalone accept succeeds on filtered output ({label})"
            );
            assert_eq!(
                accept_reply(raw, &reply, &[], &[]),
                Err(Reject::NewWords),
                "accept_reply rejects shared-target collision ({label})"
            );
        }
        let valid_first = reply_with(
            vec![valid, bogus],
            "Check jason-gaming and jason-gaming today.",
        );
        assert_eq!(
            accept_reply_with_lexicon(raw, &valid_first, &[], &[], Some(&AlwaysLexicon)),
            Err(Reject::NewWords),
            "accept_reply_with_lexicon rejects shared-target collision"
        );

        let two_bogus_raw = "Check OpenCode and Windsurf today.";
        let bogus_a = replacement("OpenCode", "Codex");
        let bogus_b = replacement("Windsurf", "Codex");
        for (label, replacements, expected) in [
            (
                "bogus A before bogus B",
                vec![bogus_a.clone(), bogus_b.clone()],
                "Check OpenCode and OpenCode today.",
            ),
            (
                "bogus B before bogus A",
                vec![bogus_b, bogus_a],
                "Check Windsurf and Windsurf today.",
            ),
        ] {
            let reply = reply_with(replacements, "Check Codex and Codex today.");
            let filtered = filter(two_bogus_raw, &reply, &[]);
            assert_eq!(
                accept(two_bogus_raw, &filtered.transcript, &[]),
                Ok(expected.to_string()),
                "standalone accept succeeds for unequal bogus pair ({label})"
            );
            assert_eq!(
                accept_reply(two_bogus_raw, &reply, &[], &[]),
                Err(Reject::NewWords),
                "accept_reply rejects unequal bogus pair sharing target ({label})"
            );
        }
    }

    #[test]
    fn accept_reply_rejects_case_shifted_and_boundary_target_collisions() {
        let raw = "Check Jason Gaming and Ubuntu-vesttop today.";
        let shifted_reply = reply_with(
            vec![
                replacement("Jason Gaming", "Jason-Gaming"),
                replacement("Ubuntu-vesttop", "jason-gaming"),
            ],
            "Check Jason-Gaming and jason-gaming today.",
        );
        let shifted_filtered = filter(raw, &shifted_reply, &[]);
        assert_eq!(
            shifted_filtered.transcript, "Check Jason-Gaming and Ubuntu-vesttop today.",
            "exact reversion only replaces the exact-case occurrence"
        );
        assert_eq!(
            accept(raw, &shifted_filtered.transcript, &[]),
            Ok("Check Jason-Gaming and Ubuntu-vesttop today.".to_string()),
            "standalone accept succeeds on case-shifted filtered output"
        );
        assert_eq!(
            accept_reply(raw, &shifted_reply, &[], &[]),
            Err(Reject::NewWords),
            "accept_reply rejects case-shifted target collision"
        );

        let boundary_raw = "Check Jayson Gaiming and Ubuntu today.";
        let space_reply = reply_with(
            vec![
                replacement("Jayson Gaiming", "Jason Gaming"),
                replacement("Ubuntu", "Jason"),
            ],
            "Check Jason Gaming and Jason today.",
        );
        let space_filtered = filter(boundary_raw, &space_reply, &[]);
        assert_eq!(
            accept(boundary_raw, &space_filtered.transcript, &[]),
            Ok("Check Ubuntu Gaming and Ubuntu today.".to_string()),
            "standalone accept succeeds on space-boundary filtered output"
        );
        assert_eq!(
            accept_reply(boundary_raw, &space_reply, &[], &[]),
            Err(Reject::NewWords),
            "accept_reply rejects space-boundary containment collision"
        );

        let hyphen_reply = reply_with(
            vec![
                replacement("Jayson Gaiming", "jason-gaming"),
                replacement("Ubuntu", "jason"),
            ],
            "Check jason-gaming and jason today.",
        );
        let hyphen_filtered = filter(boundary_raw, &hyphen_reply, &[]);
        assert_eq!(
            accept(boundary_raw, &hyphen_filtered.transcript, &[]),
            Ok("Check Ubuntu-gaming and Ubuntu today.".to_string()),
            "standalone accept succeeds on hyphen-boundary filtered output"
        );
        assert_eq!(
            accept_reply(boundary_raw, &hyphen_reply, &[], &[]),
            Err(Reject::NewWords),
            "accept_reply rejects hyphen-boundary containment collision"
        );
    }

    #[test]
    fn accept_reply_accepts_non_colliding_multi_replacement_repairs() {
        let dup_raw = "Check OpenCode and OpenCode today.";
        let dup_reply = reply_with(
            vec![
                replacement("OpenCode", "Codex"),
                replacement("OpenCode", "Codex"),
            ],
            "Check Codex and Codex today.",
        );
        assert_eq!(
            accept_reply(dup_raw, &dup_reply, &[], &[]),
            Ok((dup_raw.to_string(), Vec::new())),
            "identical duplicate bogus records repair cleanly"
        );

        let distinct_raw = "Check Talus and OpenCode today.";
        let distinct_reply = reply_with(
            vec![
                replacement("Talus", "Talos"),
                replacement("OpenCode", "Codex"),
            ],
            "Check Talos and Codex today.",
        );
        assert_eq!(
            accept_reply(distinct_raw, &distinct_reply, &[], &[]),
            Ok(("Check Talos and OpenCode today.".to_string(), Vec::new())),
            "valid and bogus records with distinct targets repair cleanly"
        );

        let embedded_raw = "Check Codeksing and OpenCode today.";
        let embedded_reply = reply_with(
            vec![
                replacement("Codeksing", "Codexing"),
                replacement("OpenCode", "Codex"),
            ],
            "Check Codexing and Codex today.",
        );
        assert_eq!(
            accept_reply(embedded_raw, &embedded_reply, &[], &[]),
            Ok(("Check Codexing and OpenCode today.".to_string(), Vec::new())),
            "embedded alphanumeric substring in another target is not a collision"
        );

        let unreplaced_raw = "Check Jason Gaming today.";
        let unreplaced_reply = reply_with(
            vec![
                replacement("Jason Gaming", "jason-gaming"),
                replacement("Ubuntu-vesttop", "Jason-Gaming"),
            ],
            "Check jason-gaming today.",
        );
        assert_eq!(
            accept_reply(unreplaced_raw, &unreplaced_reply, &[], &[]),
            Ok(("Check jason-gaming today.".to_string(), Vec::new())),
            "colliding metadata with no exact transcript replacement is not ambiguous"
        );
    }

    #[test]
    fn accept_reply_propagates_preexisting_accept_rejections_first() {
        let glossary = terms(&["pironman01"]);
        // Triggers both Reject::CutOff in accept and ungrounded glossary introduction.
        let cut_off = Reply::new("Check pironman01");
        assert_eq!(
            accept_reply(
                "Check source pin won't and finish the release notes today.",
                &cut_off,
                &glossary,
                &[]
            ),
            Err(Reject::CutOff),
            "CutOff takes precedence over glossary grounding"
        );

        // Triggers both Reject::Fenced in accept and mixed raw-target ambiguity.
        let fenced = reply_with(
            vec![replacement("OpenCode", "Codex")],
            "```\nCodex works but Codex failed\n```",
        );
        assert_eq!(
            accept_reply("Codex works but OpenCode failed", &fenced, &[], &[]),
            Err(Reject::Fenced),
            "Fenced takes precedence over mixed-repair ambiguity"
        );

        // Triggers both Reject::Fenced in accept and shared-target ambiguity.
        let shared_fenced = reply_with(
            vec![
                replacement("Jason Gaming", "jason-gaming"),
                replacement("Ubuntu-vesttop", "jason-gaming"),
            ],
            "```\nCheck jason-gaming and jason-gaming today.\n```",
        );
        assert_eq!(
            accept_reply(
                "Check Jason Gaming and Ubuntu-vesttop today.",
                &shared_fenced,
                &[],
                &[]
            ),
            Err(Reject::Fenced),
            "Fenced takes precedence over shared-target ambiguity"
        );
    }

    #[test]
    fn accept_reply_rejects_ungrounded_glossary_introductions_including_partial_anchors() {
        for (label, raw, reply, glossary) in [
            (
                "silent replacement",
                "Check source pin won't today.",
                Reply::new("Check pironman01 today."),
                terms(&["pironman01"]),
            ),
            (
                "silent second-occurrence hijack",
                "Codex works and OpenCode failed.",
                Reply::new("Codex works and Codex failed."),
                terms(&["Codex"]),
            ),
            (
                "long >3-word source reported replacement",
                "Check the big red fluffy dog today.",
                reply_with(
                    vec![replacement("the big red fluffy dog", "pironman01")],
                    "Check pironman01 today.",
                ),
                terms(&["pironman01"]),
            ),
            (
                "pure insertion",
                "Check the board today.",
                Reply::new("Check the pironman01 board today."),
                terms(&["pironman01"]),
            ),
            (
                "partially anchored leading token with unrelated completion",
                "Ask the agent about stuff today.",
                Reply::new("Ask the Agent Platform today."),
                terms(&["Agent Platform"]),
            ),
            (
                "partially anchored leading token with inserted completion",
                "Ask the agent today.",
                Reply::new("Ask the Agent Platform today."),
                terms(&["Agent Platform"]),
            ),
            (
                "partially anchored trailing token with unrelated prefix",
                "Ask the foo agent today.",
                Reply::new("Ask the Platform Agent today."),
                terms(&["Platform Agent"]),
            ),
            (
                "partially anchored middle token in 3-token term",
                "Ask x beta y today.",
                Reply::new("Ask Alpha Beta Gamma today."),
                terms(&["Alpha Beta Gamma"]),
            ),
            (
                "ungrounded email hijack when address is in glossary",
                "Email jane dot doe at example dot com and bob.",
                Reply::new("Email jane.doe@example.com and jane.doe@example.com."),
                terms(&["jane.doe@example.com"]),
            ),
            (
                "ungrounded canonical symbol introduction",
                "Run git commit unrelated today.",
                Reply::new("Run git commit --no-verify today."),
                terms(&["--no-verify"]),
            ),
        ] {
            assert_eq!(
                accept(raw, &reply.transcript, &glossary),
                Ok(reply.transcript.clone()),
                "standalone accept allows {label}"
            );
            assert_eq!(
                accept_reply(raw, &reply, &glossary, &[]),
                Err(Reject::NewWords),
                "accept_reply rejects {label}"
            );
        }
    }

    #[test]
    fn accept_reply_accepts_grounded_glossary_conversions_across_all_channels() {
        use scriber_core::app_terms::AppTerm;

        // 1. Inline spelling
        let spelled_raw = "Ask A-I-J-U about the board.";
        let spelled_reply = Reply::new("Ask Aiju about the board.");
        assert_eq!(
            accept_reply(spelled_raw, &spelled_reply, &terms(&["Aiju"]), &[]),
            Ok(("Ask Aiju about the board.".to_string(), Vec::new())),
            "inline spelling grounds glossary term"
        );

        // 2. Grounded email source (including standalone @ preserved by raw byte span)
        let email_raw = "Email jane.doe @ example dot com today.";
        let email_reply = Reply::new("Email jane.doe@example.com today.");
        assert_eq!(
            accept_reply(
                email_raw,
                &email_reply,
                &terms(&["jane.doe@example.com"]),
                &[]
            ),
            Ok(("Email jane.doe@example.com today.".to_string(), Vec::new())),
            "grounded email source grounds glossary email"
        );

        // 3. Explicit app_terms spoken form (standalone and sharing an alignment anchor)
        let sql_app = [AppTerm {
            term: "SQL".into(),
            spoken: Some("sequel".into()),
        }];
        assert_eq!(
            accept_reply(
                "Run the sequel query.",
                &Reply::new("Run the SQL query."),
                &terms(&["SQL"]),
                &sql_app
            ),
            Ok(("Run the SQL query.".to_string(), Vec::new())),
            "explicit app spoken form grounds glossary term"
        );

        // 4. Canonical symbol spoken alias
        assert_eq!(
            accept_reply(
                "Run git commit dash dash no verify today.",
                &Reply::new("Run git commit --no-verify today."),
                &terms(&["--no-verify"]),
                &[]
            ),
            Ok(("Run git commit --no-verify today.".to_string(), Vec::new())),
            "canonical symbol spoken alias grounds glossary term"
        );

        // 5. Contiguous near sub-span of a longer raw run (plain and spoken-digit)
        assert_eq!(
            accept_reply(
                "Ask the, I mean, what I actually meant was Talus to check the board.",
                &Reply::new("Ask Talos to check the board."),
                &terms(&["Talos"]),
                &[]
            ),
            Ok(("Ask Talos to check the board.".to_string(), Vec::new())),
            "contiguous near sub-span of longer raw run grounds glossary term"
        );
        assert_eq!(
            accept_reply(
                "Check um wait pironman zero one please.",
                &Reply::new("Check pironman01 please."),
                &terms(&["pironman01"]),
                &[]
            ),
            Ok(("Check pironman01 please.".to_string(), Vec::new())),
            "spoken-digit near sub-span of longer raw run grounds glossary term"
        );
    }

    #[test]
    fn accept_reply_grounds_anchored_app_spoken_conversions_and_rejects_blank_spoken() {
        use scriber_core::app_terms::AppTerm;

        let anchor_app = [
            AppTerm {
                term: "Agent Platform".into(),
                spoken: Some("agent desk".into()),
            },
            AppTerm {
                term: "New Lead".into(),
                spoken: Some("team lead".into()),
            },
            AppTerm {
                term: "BlankSpoken".into(),
                spoken: Some(String::new()),
            },
        ];
        assert_eq!(
            accept_reply(
                "Ask the agent desk today.",
                &Reply::new("Ask the Agent Platform today."),
                &terms(&["Agent Platform"]),
                &anchor_app
            ),
            Ok(("Ask the Agent Platform today.".to_string(), Vec::new())),
            "app spoken conversion sharing leading anchor is accepted"
        );
        assert_eq!(
            accept_reply(
                "Ask the team lead today.",
                &Reply::new("Ask the New Lead today."),
                &terms(&["New Lead"]),
                &anchor_app
            ),
            Ok(("Ask the New Lead today.".to_string(), Vec::new())),
            "app spoken conversion sharing trailing anchor is accepted"
        );
        assert_eq!(
            accept_reply(
                "Ask foo today.",
                &Reply::new("Ask BlankSpoken today."),
                &terms(&["BlankSpoken"]),
                &anchor_app
            ),
            Err(Reject::NewWords),
            "blank spoken form never grounds an unrelated glossary conversion"
        );
    }

    #[test]
    fn accept_reply_applies_whole_normalized_token_matching_boundaries() {
        let codex = terms(&["", "Codex"]);
        // Wrappers and ASCII/curly possessives on ungrounded hijacks are still caught.
        for (label, raw, out) in [
            (
                "wrapped hijack",
                "Ask \"OpenCode\" today.",
                "Ask \"Codex\" today.",
            ),
            (
                "ASCII possessive hijack",
                "OpenCode's build failed.",
                "Codex's build failed.",
            ),
            (
                "curly possessive hijack",
                "OpenCode\u{2019}s build failed.",
                "Codex\u{2019}s build failed.",
            ),
        ] {
            assert_eq!(
                accept_reply(raw, &Reply::new(out), &codex, &[]),
                Err(Reject::NewWords),
                "{label}"
            );
        }
        assert_eq!(
            accept_reply(
                "Run foo today.",
                &Reply::new("Run (--no-verify), today."),
                &terms(&["--no-verify"]),
                &[]
            ),
            Err(Reject::NewWords),
            "wrapped canonical symbol hijack is rejected"
        );

        // Unchanged normalized terms (case, wrappers, ASCII/curly possessives) and embedded substrings pass.
        for (label, raw, out, glossary) in [
            (
                "unchanged case-shifted term",
                "codex works.",
                "Codex works.",
                terms(&["Codex"]),
            ),
            (
                "unchanged wrapped term",
                "Ask (Codex) — today.",
                "Ask Codex — today.",
                terms(&["Codex"]),
            ),
            (
                "unchanged wrapped symbol term",
                "Run (--no-verify), today.",
                "Run --no-verify today.",
                terms(&["--no-verify"]),
            ),
            (
                "unchanged ASCII possessive",
                "Codex's build failed.",
                "Codex's build failed.",
                terms(&["Codex"]),
            ),
            (
                "unchanged curly possessive",
                "Codex\u{2019}s build failed.",
                "Codex's build failed.",
                terms(&["Codex"]),
            ),
            (
                "embedded glossary substring Cleanrly",
                "Ask foo today.",
                "Ask Cleanrly today.",
                terms(&["Cleanr"]),
            ),
            (
                "embedded glossary substring Codexing",
                "Ask foo today.",
                "Ask Codexing today.",
                terms(&["Codex"]),
            ),
        ] {
            assert_eq!(
                accept_reply(raw, &Reply::new(out), &glossary, &[]),
                Ok((out.to_string(), Vec::new())),
                "{label}"
            );
        }
    }

    #[test]
    fn accept_reply_uses_earliest_raw_anchor_on_repeated_lcs_ties() {
        let codex = terms(&["Codex"]);
        // Repeated "the" in raw: earliest raw anchor pairs Codex with ["codeks", "and", "the"] -> accepted;
        // a later raw anchor would pair Codex with [] -> rejected.
        assert_eq!(
            accept_reply(
                "Check the codeks and the plan.",
                &Reply::new("Check the Codex plan."),
                &codex,
                &[]
            ),
            Ok(("Check the Codex plan.".to_string(), Vec::new())),
            "earliest raw anchor keeps codeks in Codex's local raw span"
        );

        // Repeated "the" in raw: earliest raw anchor pairs Codex with ["foo"] -> rejected;
        // a later raw anchor would pair Codex with ["foo", "the", "codeks"] -> accepted.
        assert_eq!(
            accept_reply(
                "Check foo the codeks the today.",
                &Reply::new("Check Codex the today."),
                &codex,
                &[]
            ),
            Err(Reject::NewWords),
            "earliest raw anchor isolates Codex to unrelated raw span"
        );
    }

    #[test]
    fn accept_reply_preserves_self_correction_and_clock_cleanup() {
        let self_corrected =
            "Tell the team the deploy moves to Wednesday and the release notes go out Thursday.";
        let self_reply = reply_with(
            vec![replacement(
                "I mean, I mean, what they really meant was, but what I actually meant was",
                "",
            )],
            self_corrected,
        );
        assert_eq!(
            accept_reply(RAW30, &self_reply, &terms(&["deploy", "pironman01"]), &[]),
            Ok((self_corrected.to_string(), Vec::new())),
            "self-correction passes through reply pipeline"
        );

        let clock_raw = "The call is at 9.43 a.m. tomorrow.";
        let clock_out = "The call is at 9:43 a.m. tomorrow.";
        let clock_reply = reply_with(vec![replacement("9.43 a.m.", "9:43 a.m.")], clock_out);
        assert_eq!(
            accept_reply(clock_raw, &clock_reply, &terms(&["pironman01"]), &[]),
            Ok((clock_out.to_string(), Vec::new())),
            "dotted-to-colon clock cleanup passes through reply pipeline"
        );
    }

    #[test]
    fn filter_reverts_a_spelled_out_capitalisation() {
        let spelled_raw = "I want CLAUDE spelled C-L-A-U-D-E.";
        let spelled_reply = reply_with(vec![replacement("Claude", "CLAUDE")], spelled_raw);
        assert_eq!(
            filter(spelled_raw, &spelled_reply, &[]).transcript,
            "I want Claude spelled C-L-A-U-D-E.",
            "spelled out"
        );

        let plain_raw = "I want Claude on the board.";
        let plain_reply = reply_with(
            vec![replacement("Claude", "CLAUDE")],
            "I want CLAUDE on the board.",
        );
        let filtered = filter(plain_raw, &plain_reply, &[]);
        assert_eq!(filtered, plain_reply, "not spelled out");
        assert_eq!(
            filtered.transcript, "I want CLAUDE on the board.",
            "unchanged"
        );

        let short_raw = "I filed it in Gtd, spelled G-T-D.";
        let short_reply = reply_with(vec![replacement("Gtd", "GTD")], short_raw);
        assert_eq!(
            filter(short_raw, &short_reply, &[]),
            short_reply,
            "three letters"
        );

        let caps_raw = "I want CLAUDE spelled C-L-A-U-D-E.";
        let caps_reply = reply_with(vec![replacement("CLAUDE", "CLAUDE")], caps_raw);
        assert_eq!(
            filter(caps_raw, &caps_reply, &[]),
            caps_reply,
            "already caps"
        );
    }

    #[test]
    fn filter_reverts_a_distant_respelling() {
        let raw = "Ask Clawed to check the board.";
        let distant = reply_with(vec![replacement("Yukara", "Chie")], raw);
        assert_eq!(
            filter(raw, &distant, &[]).replacements,
            Vec::<Replacement>::new(),
            "distant"
        );
        assert_eq!(filter(raw, &distant, &[]).transcript, raw, "reverted");

        let threshold = reply_with(vec![replacement("Yagura", "YAGNI")], raw);
        assert_eq!(
            filter(raw, &threshold, &[]).replacements,
            Vec::<Replacement>::new(),
            "threshold"
        );

        let close = reply_with(vec![replacement("Talus", "Talos")], raw);
        assert_eq!(filter(raw, &close, &[]), close, "close");

        let boundary = reply_with(vec![replacement("Talus", "Tolas")], raw);
        assert_eq!(filter(raw, &boundary, &[]), boundary, "at 40% boundary");

        let spelled_raw = "I want Yagura spelled Y-A-G-U-R-A.";
        let spelled_reply = reply_with(vec![replacement("Yagura", "Yakura")], spelled_raw);
        assert_eq!(
            filter(spelled_raw, &spelled_reply, &[]).replacements,
            Vec::<Replacement>::new(),
            "spelled word"
        );

        let grounded_raw = "Spell it A-I-J-U.";
        let grounded_reply = reply_with(vec![replacement("Clawed", "Aijulabs")], grounded_raw);
        assert_eq!(
            filter(grounded_raw, &grounded_reply, &[]),
            grounded_reply,
            "grounded"
        );
    }

    #[test]
    fn filter_reverts_by_replacing_the_reply_word() {
        let twice_raw = "Yukara met Yukara at nine.";
        let twice = Reply {
            replacements: vec![replacement("Yukara", "Chie"), replacement("Yukara", "Chie")],
            learned: vec!["Kept".to_string()],
            transcript: "Chie met Chie at nine.".to_string(),
        };
        assert_eq!(
            filter(twice_raw, &twice, &[]),
            Reply {
                replacements: vec![],
                learned: vec!["Kept".to_string()],
                transcript: "Yukara met Yukara at nine.".to_string(),
            },
            "progressive"
        );

        let mixed_raw = "Yukara says Talus is up.";
        let mixed = Reply {
            replacements: vec![replacement("Yukara", "Chie"), replacement("Talus", "Talos")],
            learned: vec!["Aiju".to_string()],
            transcript: "Chie says Talos is up.".to_string(),
        };
        assert_eq!(
            filter(mixed_raw, &mixed, &[]),
            Reply {
                replacements: vec![replacement("Talus", "Talos")],
                learned: vec!["Aiju".to_string()],
                transcript: "Yukara says Talos is up.".to_string(),
            },
            "good kept in place"
        );
    }

    #[test]
    fn learned_terms_keeps_what_the_speaker_spelled() {
        let raw = "I want A-I-J and A-I-J-U on the board.";
        let reply = Reply {
            replacements: vec![],
            learned: strings(&[
                "Aij",
                "Aiju Labs Extra Words",
                "Aiju.Core",
                "Aiju!",
                "",
                "Aiju-Core",
            ]),
            transcript:
                "I want Aij and Aiju and Aiju Labs Extra Words and Aiju.Core and Aiju-Core on the board."
                    .to_string(),
        };
        assert_eq!(
            learned_terms(raw, &reply, &[]),
            ["Aiju", "Aiju-Core"],
            "kept"
        );

        // Explicit speaker spelling bypasses the ordinary-word lexicon veto.
        let lex = FakeLexicon::new(&["lead"]);
        let spelled_ordinary_raw = "Lead is spelled L-E-A-D.";
        let spelled_ordinary = Reply {
            replacements: vec![],
            learned: strings(&["Lead"]),
            transcript: "Lead is spelled L-E-A-D.".to_string(),
        };
        assert_eq!(
            learned_terms_with_lexicon(spelled_ordinary_raw, &spelled_ordinary, &[], Some(&lex)),
            ["Lead"],
            "explicit spelling bypasses lexicon veto"
        );
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn learned_terms_titles_and_expands() {
        let caps_raw = "I want A-I-J-U on the board.";
        let caps = Reply {
            replacements: vec![],
            learned: strings(&["AIJU"]),
            transcript: "I want Aiju on the board.".to_string(),
        };
        assert_eq!(learned_terms(caps_raw, &caps, &[]), ["Aiju"], "titled");

        let labs_raw = "Use A-I-J-U Labs on the board.";
        let joined = Reply {
            replacements: vec![],
            learned: strings(&["AijuLabs"]),
            transcript: "Use Aiju Labs on the board.".to_string(),
        };
        assert_eq!(
            learned_terms(labs_raw, &joined, &[]),
            strings(&["Aiju", "Aiju Labs"]),
            "expanded"
        );

        let shouted = Reply {
            replacements: vec![],
            learned: strings(&["AIJULABS"]),
            transcript: "Use Aiju Labs on the board.".to_string(),
        };
        assert_eq!(
            learned_terms(labs_raw, &shouted, &[]),
            strings(&["Aiju", "Aiju Labs"]),
            "expanded from caps"
        );
    }

    #[test]
    fn learned_terms_applies_its_keep_rules() {
        let raw = "I want A-I-J-U on the board.";
        let transcript = "I want Aiju on the board.";
        let with = |learned: &[&str]| {
            let reply = Reply {
                replacements: vec![],
                learned: strings(learned),
                transcript: transcript.to_string(),
            };
            learned_terms(raw, &reply, &[])
        };
        assert_eq!(
            learned_terms(
                raw,
                &Reply {
                    replacements: vec![],
                    learned: strings(&["Aiju"]),
                    transcript: transcript.to_string(),
                },
                &["aiju".to_string()]
            ),
            Vec::<String>::new(),
            "already a term"
        );
        assert_eq!(with(&["Zed"]), Vec::<String>::new(), "grounded nowhere");
        assert_eq!(with(&["Aiju", "Board"]), ["Aiju"], "board not grounded");
        assert_eq!(with(&["Aiju", "aiju"]), ["Aiju"], "case-insensitive");
        assert_eq!(
            with(&["Aiju", "Zedx", "Aiju Labs"]),
            ["Aiju"],
            "ungrounded and multi-word"
        );

        let many_raw = "I want A-I-J-U on the board.";
        let five = Reply {
            replacements: vec![],
            learned: strings(&["Aiju", "Aijua", "Aijub", "Aijuc", "Aijud"]),
            transcript: "Aiju Aijua Aijub Aijuc Aijud".to_string(),
        };
        assert_eq!(
            learned_terms(many_raw, &five, &[]),
            strings(&["Aiju", "Aijua", "Aijub", "Aijuc", "Aijud"]),
            "five allowed"
        );
        let many = Reply {
            replacements: vec![],
            learned: strings(&["Aiju", "Aijua", "Aijub", "Aijuc", "Aijud", "Aijue"]),
            transcript: "Aiju Aijua Aijub Aijuc Aijud Aijue".to_string(),
        };
        assert_eq!(
            learned_terms(many_raw, &many, &[]),
            Vec::<String>::new(),
            "capped"
        );

        let yagura_raw = "The Yagura release is late.";
        let yagura = Reply {
            replacements: vec![replacement("Yakura", "Yagura")],
            learned: strings(&["Yagura"]),
            transcript: yagura_raw.to_string(),
        };
        assert_eq!(
            learned_terms(yagura_raw, &yagura, &[]),
            ["Yagura"],
            "from a replacement"
        );

        let clawed_raw = "Ask Clawed to check the board.";
        let clawed = Reply {
            replacements: vec![replacement("Clawed", "Claude")],
            learned: strings(&["Claude"]),
            transcript: "Ask Claude to check the board.".to_string(),
        };
        assert_eq!(
            learned_terms(clawed_raw, &clawed, &[]),
            Vec::<String>::new(),
            "too distant"
        );

        let lex = FakeLexicon::new(&["lead"]);
        let some: Option<&dyn Lexicon> = Some(&lex);
        let start_reply = Reply {
            replacements: vec![replacement("Leed", "Lead")],
            learned: strings(&["Lead"]),
            transcript: "Lead the team.".to_string(),
        };
        assert_eq!(learned_terms("Leed the team.", &start_reply, &[]), ["Lead"]);
        assert_eq!(
            learned_terms_with_lexicon("Leed the team.", &start_reply, &[], some),
            Vec::<String>::new(),
            "lexicon vetoes sentence-initial ordinary Lead from both sources"
        );
        let mid_reply = Reply {
            replacements: vec![replacement("Leed", "Lead")],
            learned: strings(&["Lead"]),
            transcript: "Please Lead the team.".to_string(),
        };
        assert_eq!(
            learned_terms_with_lexicon("Please Leed the team.", &mid_reply, &[], some),
            ["Lead"],
            "unambiguous mid-sentence Lead is kept"
        );
    }

    #[test]
    fn learned_terms_lexicon_bypasses_and_unpaired_rules() {
        let lex = FakeLexicon::new(&["lead", "rerun", "paypal"]);
        let some: Option<&dyn Lexicon> = Some(&lex);
        let mid_raw = "Please Leed the team.";
        let start_reply = Reply {
            replacements: vec![replacement("Leed", "Lead")],
            learned: strings(&["Lead"]),
            transcript: "Lead the team.".to_string(),
        };
        assert_eq!(
            accept_reply_with_lexicon("Leed the team.", &start_reply, &[], &[], some),
            Ok(("Lead the team.".to_string(), Vec::new())),
            "accept_reply_with_lexicon passes lexicon through"
        );

        // Unpaired unspelled Lead stays ineligible regardless of position.
        let unpaired = Reply {
            replacements: vec![],
            learned: strings(&["Lead"]),
            transcript: "Please Lead the team.".to_string(),
        };
        assert_eq!(
            learned_terms_with_lexicon(mid_raw, &unpaired, &[], some),
            Vec::<String>::new(),
            "unpaired unspelled Lead stays ineligible"
        );
        let unnominated = Reply {
            replacements: vec![replacement("Leed", "Lead")],
            learned: vec![],
            transcript: "Please Lead the team.".to_string(),
        };
        assert_eq!(
            learned_terms_with_lexicon(mid_raw, &unnominated, &[], some),
            Vec::<String>::new(),
            "replacement without nomination stays ineligible"
        );

        // Absent or mixed-position evidence does not bypass for title-case ordinary words.
        for (label, body) in [
            ("mixed start then mid", "Lead the team. Please Lead now."),
            ("mixed mid then start", "Please Lead the team. Lead now."),
            ("lowercase only in transcript", "Please lead the team."),
            ("substring not whole token", "Please Leader the team."),
        ] {
            let reply = Reply {
                replacements: vec![replacement("Leed", "Lead")],
                learned: strings(&["Lead"]),
                transcript: body.to_string(),
            };
            assert_eq!(
                learned_terms_with_lexicon("Please Lead the team.", &reply, &[], some),
                Vec::<String>::new(),
                "{label}"
            );
        }

        // Internal caps bypasses even at sentence start.
        let caps_reply = Reply {
            replacements: vec![replacement("Paypel", "PayPal")],
            learned: strings(&["PayPal"]),
            transcript: "PayPal works.".to_string(),
        };
        assert_eq!(
            learned_terms_with_lexicon("Paypel works.", &caps_reply, &[], some),
            ["PayPal"],
            "internal caps bypasses lexicon veto"
        );

        // Unknown singleton bypasses even at sentence start.
        let unknown_reply = Reply {
            replacements: vec![replacement("Yakura", "Yagura")],
            learned: strings(&["Yagura"]),
            transcript: "Yagura works.".to_string(),
        };
        assert_eq!(
            learned_terms_with_lexicon("Yakura works.", &unknown_reply, &[], some),
            ["Yagura"],
            "unknown word bypasses lexicon veto"
        );

        // Already-eligible unequal-key structural replacement bypasses even at sentence start.
        let structural_reply = Reply {
            replacements: vec![replacement("Re-run", "Rerun")],
            learned: strings(&["Rerun"]),
            transcript: "Rerun the job.".to_string(),
        };
        assert_eq!(
            learned_terms_with_lexicon("Re-run the job.", &structural_reply, &[], some),
            ["Rerun"],
            "unequal-key structural replacement bypasses lexicon veto"
        );

        // Multi-word candidate bypasses singleton veto even with an always-true lexicon.
        let multi_reply = Reply {
            replacements: vec![replacement("New Yark", "New York")],
            learned: strings(&["New York"]),
            transcript: "New York works.".to_string(),
        };
        assert_eq!(
            learned_terms_with_lexicon("New Yark works.", &multi_reply, &[], Some(&AlwaysLexicon)),
            ["New York"],
            "multi-word candidate bypasses singleton veto"
        );
    }

    #[test]
    fn learned_terms_lexicon_applies_before_cap_and_dedup() {
        let lex = FakeLexicon::new(&["lead"]);
        let some: Option<&dyn Lexicon> = Some(&lex);

        // Cap-before-dedup with six surviving duplicate proposals.
        let many_raw = "I want A-I-J-U on the board.";
        let six_dupes = Reply {
            replacements: vec![],
            learned: strings(&["Aiju", "Aiju", "Aiju", "Aiju", "Aiju", "Aiju"]),
            transcript: "I want Aiju on the board.".to_string(),
        };
        assert_eq!(
            learned_terms_with_lexicon(many_raw, &six_dupes, &[], some),
            Vec::<String>::new(),
            "six surviving duplicate proposals cap before dedup"
        );

        // Veto bringing six proposals down to five (single replacement target for lowercase nomination).
        let six_to_five_raw = "Leed the team. I want A-I-J-U on the board.";
        let six_to_five = Reply {
            replacements: vec![replacement("Leed", "Lead")],
            learned: strings(&["Aiju", "Aijua", "Aijub", "Aijuc", "Aijud", "lead"]),
            transcript: "Lead the team. Aiju Aijua Aijub Aijuc Aijud.".to_string(),
        };
        assert_eq!(
            learned_terms(six_to_five_raw, &six_to_five, &[]),
            Vec::<String>::new(),
            "without lexicon, six proposals cap to empty"
        );
        assert_eq!(
            learned_terms_with_lexicon(six_to_five_raw, &six_to_five, &[], some),
            strings(&["Aiju", "Aijua", "Aijub", "Aijuc", "Aijud"]),
            "lexicon veto reduces six proposals to five"
        );

        // Both nomination and replacement target vetoed together (7 -> 5).
        let both_sources = Reply {
            replacements: vec![replacement("Leed", "Lead")],
            learned: strings(&["Aiju", "Aijua", "Aijub", "Aijuc", "Aijud", "Lead"]),
            transcript: "Lead the team. Aiju Aijua Aijub Aijuc Aijud.".to_string(),
        };
        assert_eq!(
            learned_terms(six_to_five_raw, &both_sources, &[]),
            Vec::<String>::new(),
            "without lexicon, seven proposals cap to empty"
        );
        assert_eq!(
            learned_terms_with_lexicon(six_to_five_raw, &both_sources, &[], some),
            strings(&["Aiju", "Aijua", "Aijub", "Aijuc", "Aijud"]),
            "both Lead sources are vetoed together, leaving five"
        );
    }

    #[test]
    fn accept_reply_judges_the_filtered_transcript() {
        let raw = "Ask Clawed to check the board.";
        let reply = reply_with(
            vec![replacement("Clawed", "Chie")],
            "Ask Chie to check the board.",
        );
        assert_eq!(
            accept_reply(raw, &reply, &[], &[]),
            Ok((raw.to_string(), Vec::new())),
            "reverted"
        );
        let filtered = filter(raw, &reply, &[]);
        assert_eq!(
            accept(raw, &filtered.transcript, &[]),
            Ok(raw.to_string()),
            "judged as accept judges it"
        );
    }

    #[test]
    fn accept_reply_exempts_a_spelled_term_from_the_budget() {
        let raw = "I want A-I-J-U to check the board.";
        let transcript = "I want Aiju to check the new deployment plan board.";
        let reply = Reply {
            replacements: vec![],
            learned: strings(&["Aiju"]),
            transcript: transcript.to_string(),
        };
        assert_eq!(
            accept(raw, transcript, &[]),
            Err(Reject::NewWords),
            "over budget alone"
        );
        assert_eq!(
            accept_reply(raw, &reply, &[], &[]),
            Ok((transcript.to_string(), strings(&["Aiju"]))),
            "the spelled term is exempt"
        );
    }

    #[test]
    fn a_dotted_clock_time_fixed_to_a_colon_is_accepted() {
        assert_eq!(
            accept(
                "The call is at 9.43 a.m. tomorrow.",
                "The call is at 9:43 a.m. tomorrow.",
                &[]
            ),
            Ok("The call is at 9:43 a.m. tomorrow.".to_string()),
            "one time"
        );
    }

    #[test]
    fn four_rewritten_times_in_a_short_transcript_exceed_the_new_word_budget() {
        assert_eq!(
            accept(
                "Meet at 9.15 a.m. then 10.30 a.m. then 11.45 a.m. and 2.20 p.m. today.",
                "Meet at 9:15 a.m. then 10:30 a.m. then 11:45 a.m. and 2:20 p.m. today.",
                &[]
            ),
            Err(Reject::NewWords),
            "four times"
        );
    }

    #[test]
    fn the_request_lists_the_terms_then_the_transcript() {
        assert_eq!(
            request("a b", &terms(&["X", "Y"]), &[]),
            "Glossary:\nX\nY\n\nTranscript:\na b",
            "terms"
        );
        assert_eq!(
            request("a b", &[], &[]),
            "Glossary: none\n\nTranscript:\na b",
            "no terms"
        );
    }

    #[test]
    fn every_label_is_pinned() {
        assert_eq!(
            [
                Reject::Empty,
                Reject::Fenced,
                Reject::NoWords,
                Reject::TooShort,
                Reject::NewWords,
                Reject::CutOff,
            ]
            .map(Reject::label),
            [
                "rejected-empty",
                "rejected-fenced",
                "rejected-no-words",
                "rejected-too-short",
                "rejected-new-words",
                "rejected-cut-off",
            ],
            "labels"
        );
    }

    #[test]
    fn faithful_replies_are_kept() {
        let claude = terms(&["Claude"]);
        assert_eq!(
            accept(CLAWED, "Ask Claude to check the board.", &claude),
            Ok("Ask Claude to check the board.".to_string()),
            "a glossary fix"
        );
        assert_eq!(
            accept(
                RAW30,
                "Tell the team the deploy moves to Wednesday and the release notes go out Thursday.",
                &[]
            ),
            Ok("Tell the team the deploy moves to Wednesday and the release notes go out Thursday.".to_string()),
            "a self-correction dropped"
        );
        assert_eq!(
            accept(RAW30, RAW30, &[]),
            Ok(RAW30.to_string()),
            "unchanged"
        );
        assert_eq!(
            accept("x y", "  x y  ", &[]),
            Ok("x y".to_string()),
            "trimmed"
        );
        assert_eq!(
            accept(
                "I mean, I mean, what they really meant was, but what I actually meant was ship it.",
                "Ship it.",
                &[]
            ),
            Ok("Ship it.".to_string()),
            "the user's example, under the ratio floor"
        );
        assert_eq!(
            accept(
                "Ask the agent.",
                "Ask the Agent GTD.",
                &terms(&["Agent GTD"])
            ),
            Ok("Ask the Agent GTD.".to_string()),
            "a multi-word term"
        );
        assert_eq!(
            accept("Yes.", "Yes", &[]),
            Ok("Yes".to_string()),
            "one word"
        );
    }

    #[test]
    fn leaked_trailing_json_braces_and_quotes_are_stripped() {
        assert_eq!(
            accept(
                "Before we get started, though, what questions do you have for me?",
                "Before we get started, though, what questions do you have for me?\" }",
                &[]
            ),
            Ok("Before we get started, though, what questions do you have for me?".to_string()),
            "a leaked quote, space and brace after the transcript"
        );
        assert_eq!(
            accept("Ship it.", "Ship it.\"}", &[]),
            Ok("Ship it.".to_string()),
            "a leaked quote then brace"
        );
        assert_eq!(
            accept("Ship it.", "Ship it.}\"", &[]),
            Ok("Ship it.".to_string()),
            "a leaked brace then quote"
        );
        assert_eq!(
            accept("Ship it.", "Ship it.}\u{201d}", &[]),
            Ok("Ship it.".to_string()),
            "a leaked brace then right double quotation mark"
        );
        assert_eq!(
            accept("He said \"yes\"", "He said \"yes\"}", &[]),
            Ok("He said \"yes\"".to_string()),
            "raw keeps its own quote"
        );
        assert_eq!(
            accept(
                "He said \u{201c}yes\u{201d}",
                "He said \u{201c}yes\u{201d}}",
                &[]
            ),
            Ok("He said \u{201c}yes\u{201d}".to_string()),
            "raw keeps its own right double quotation mark"
        );
        assert_eq!(
            accept("Write {x}", "Write {x}\"", &[]),
            Ok("Write {x}".to_string()),
            "raw keeps its own brace"
        );
        assert_eq!(
            accept("He said \"yes\" ", "He said \"yes\" }", &[]),
            Ok("He said \"yes\"".to_string()),
            "raw's trailing space is not part of its ending"
        );
        assert_eq!(
            accept("Write {x} ", "Write {x}\"", &[]),
            Ok("Write {x}".to_string()),
            "raw's trailing space keeps its own brace"
        );
        assert_eq!(
            accept("He said \"yes\"", "He said \"yes\"\"}", &[]),
            Ok("He said \"yes\"\"".to_string()),
            "a leak equal to raw's last character is kept, the documented limit"
        );
        assert_eq!(
            accept("Write {x}", "Write {x}}\"", &[]),
            Ok("Write {x}}".to_string()),
            "only the run outside raw's own tail is stripped"
        );
        assert_eq!(
            accept_reply("Ship it.", &Reply::new("Ship it.\"}"), &[], &[]),
            Ok(("Ship it.".to_string(), Vec::new())),
            "the same stripping through accept_reply"
        );
        assert_eq!(
            accept("Ship it.", "\"}", &[]),
            Err(Reject::Empty),
            "a reply that is only a leak is empty"
        );
    }

    #[test]
    fn empty_fenced_and_wordless_replies_are_refused() {
        assert_eq!(accept(CLAWED, "", &[]), Err(Reject::Empty), "empty");
        assert_eq!(accept(CLAWED, "   ", &[]), Err(Reject::Empty), "blank");
        assert_eq!(
            accept(CLAWED, "```\nAsk Clawed to check the board.\n```", &[]),
            Err(Reject::Fenced),
            "fenced"
        );
        assert_eq!(
            accept("Ship it.", "\u{2014}", &[]),
            Err(Reject::NoWords),
            "no words in the reply"
        );
        assert_eq!(
            accept("...", "...", &[]),
            Err(Reject::NoWords),
            "no words in the transcript"
        );
    }

    #[test]
    fn a_long_transcript_must_keep_a_third_of_its_words() {
        assert_eq!(
            accept(
                RAW30,
                "Tell the team the deploy moves to Wednesday Thursday.",
                &[]
            ),
            Err(Reject::TooShort),
            "9 of 30"
        );
        assert_eq!(
            accept(
                RAW30,
                "Tell the team the deploy moves to Wednesday and Thursday.",
                &[]
            ),
            Ok("Tell the team the deploy moves to Wednesday and Thursday.".to_string()),
            "10 of 30"
        );
        assert_eq!(
            accept(TWENTY, "one two three four five twenty.", &[]),
            Err(Reject::TooShort),
            "6 of 20"
        );
        let nineteen = TWENTY.replace(" nineteen", "");
        assert_eq!(
            accept(&nineteen, "one two three twenty.", &[]),
            Ok("one two three twenty.".to_string()),
            "no ratio below 20 words"
        );
    }

    #[test]
    fn words_beyond_the_budget_are_refused() {
        // 11 kept tokens, a run of 6, so 5 new.
        assert_eq!(
            accept(
                CLAWED,
                "Here is the corrected transcript: Ask Clawed to check the board.",
                &terms(&["Claude"])
            ),
            Err(Reject::NewWords),
            "a preamble"
        );
        assert_eq!(
            accept(CLAWED, "a b c d Ask", &[]),
            Err(Reject::NewWords),
            "over budget before cut off"
        );
    }

    #[test]
    fn small_changes_within_budget_are_kept() {
        assert_eq!(
            accept(
                "We are gonna ship it today.",
                "We are going ship it today.",
                &[]
            ),
            Ok("We are going ship it today.".to_string()),
            "a changed word, within budget"
        );
        assert_eq!(
            accept("Ship it today.", "Ship today it.", &[]),
            Ok("Ship today it.".to_string()),
            "reordered, within budget"
        );
    }

    #[test]
    fn the_short_budget_is_three() {
        let raw = "Tomorrow I want that we should ship the build.";
        for reply in [
            "Tomorrow I want us to ship the build.",
            "Tomorrow I want us all to ship the build.",
        ] {
            assert_eq!(accept(raw, reply, &[]), Ok(reply.to_string()), "{reply}");
        }
        assert_eq!(
            accept(raw, "Tomorrow I want us all to go ship the build.", &[]),
            Err(Reject::NewWords),
            "4 new"
        );
    }

    fn raw(n: usize) -> String {
        format!(
            "{}.",
            (1..=n)
                .map(|i| format!("w{i}"))
                .collect::<Vec<_>>()
                .join(" ")
        )
    }

    fn extra(k: usize) -> String {
        (1..=k)
            .map(|i| format!("n{i}"))
            .collect::<Vec<_>>()
            .iter()
            .fold(String::new(), |acc, w| acc + w + " ")
    }

    #[test]
    fn the_budget_scales_with_length() {
        let reply = format!("{}{}", extra(12), raw(240));
        assert_eq!(accept(&raw(240), &reply, &[]), Ok(reply.clone()), "12");
        assert_eq!(
            accept(&raw(240), &format!("{}{}", extra(13), raw(240)), &[]),
            Err(Reject::NewWords),
            "13"
        );
        let even = format!(
            "{}.",
            (2..=240)
                .step_by(2)
                .map(|i| format!("w{i}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        assert_eq!(
            accept(&raw(240), &even, &[]),
            Ok(even.clone()),
            "subsequence"
        );
        assert_eq!(
            accept(&raw(79), &format!("{}{}", extra(4), raw(79)), &[]),
            Err(Reject::NewWords),
            "79 words"
        );
        let ok = format!("{}{}", extra(4), raw(80));
        assert_eq!(accept(&raw(80), &ok, &[]), Ok(ok.clone()), "80 words");
        assert_eq!(
            accept(&raw(80), &format!("{}{}", extra(5), raw(80)), &[]),
            Err(Reject::NewWords),
            "80 words, 5"
        );
    }

    #[test]
    fn glossary_words_never_count() {
        let t = terms(&["Claude", "Agent GTD"]);
        let ok = "Please now ask Claude and Agent GTD to check the board.";
        assert_eq!(accept(CLAWED, ok, &t), Ok(ok.to_string()), "3 new");
        assert_eq!(
            accept(
                CLAWED,
                "Please now ask Claude and Agent GTD to go check the board.",
                &t
            ),
            Err(Reject::NewWords),
            "4 new"
        );
    }

    #[test]
    fn the_new_word_count_is_minimal_and_ordered() {
        let ok = "Ask x Clawed y to z check the board.";
        assert_eq!(accept(CLAWED, ok, &[]), Ok(ok.to_string()), "3 new");
        assert_eq!(
            accept(CLAWED, "Ask x Clawed y to z check w the board.", &[]),
            Err(Reject::NewWords),
            "4 new"
        );
        assert_eq!(
            accept("a b c d e f x.", "x a b c d e f x.", &[]),
            Ok("x a b c d e f x.".to_string()),
            "repeat"
        );
        assert_eq!(
            accept("a b c d e f.", "e d c b a f.", &[]),
            Err(Reject::NewWords),
            "reversed"
        );
        assert_eq!(
            accept("a b c d e f.", "d c b a e f.", &[]),
            Ok("d c b a e f.".to_string()),
            "run of three"
        );
    }

    #[test]
    fn a_repair_with_unrelated_tails_is_cut_off() {
        assert_eq!(
            accept(
                "Ship it Friday, I mean, no wait, scrap that.",
                "Ship it Monday.",
                &[]
            ),
            Err(Reject::CutOff),
            "within budget but the tails share nothing"
        );
    }

    #[test]
    fn a_reply_that_stops_early_is_refused() {
        assert_eq!(
            accept(
                RAW30,
                "Tell the team I mean, I mean, what they really meant was, but what I actually meant was the deploy",
                &[]
            ),
            Err(Reject::CutOff),
            "cut off"
        );
    }

    #[test]
    fn symbol_request_renders_aliases_and_preserves_explicit_app_spoken() {
        use scriber_core::app_terms::AppTerm;

        let glossary = terms(&[
            "/56",
            "/model",
            "--no-verify",
            ".env",
            ".env.local",
            "$HOME",
            "@vortac-lead",
            "StreamRecorder",
        ]);
        assert_eq!(
            request("check it", &glossary, &[]),
            concat!(
                "Glossary:\n",
                "/56 (spoken: slash 56 or forward slash 56)\n",
                "/model (spoken: slash model or forward slash model)\n",
                "--no-verify (spoken: dash dash no verify or double dash no verify)\n",
                ".env (spoken: dot env)\n",
                ".env.local (spoken: dot env dot local)\n",
                "$HOME (spoken: dollar home or dollar sign home)\n",
                "@vortac-lead (spoken: at vortac lead)\n",
                "StreamRecorder\n\n",
                "Transcript:\ncheck it",
            ),
            "all six shapes render deterministic aliases"
        );

        let override_app = [
            AppTerm {
                term: "--RELEASE".into(),
                spoken: Some("release flag".into()),
            },
            AppTerm {
                term: ".env".into(),
                spoken: None,
            },
        ];
        assert_eq!(
            request("run", &terms(&["--release", ".env"]), &override_app),
            concat!(
                "Glossary:\n",
                "--release (spoken: release flag)\n",
                ".env (spoken: dot env)\n\n",
                "Transcript:\nrun",
            ),
            "case-insensitive explicit AppTerm::spoken keeps precedence; None falls back to symbol aliases"
        );
    }

    #[test]
    fn filter_exempts_matching_spoken_symbol_replacements_only() {
        for (from, to) in [
            ("dash dash no verify", "--no-verify"),
            ("dash dash no-verify", "--no-verify"),
            ("double dash no-verify", "--no-verify"),
            ("dot env", ".env"),
            ("slash model", "/model"),
            ("forward slash model", "/model"),
            ("dollar home", "$HOME"),
            ("dollar sign home", "$HOME"),
            ("at me", "@me"),
            ("dash dash no-verify.", "--no-verify."),
        ] {
            let raw = format!("Use {from} now.");
            let reply = reply_with(vec![replacement(from, to)], &format!("Use {to} now."));
            assert_eq!(
                filter(&raw, &reply, &[]),
                reply,
                "qualifying spoken symbol replacement {from:?} -> {to:?} survives"
            );
        }

        for (from, to) in [
            ("unrelated", "--no-verify"),
            ("foo", ".env"),
            ("dot env", "env"),
            ("slash model", "--model"),
            ("dash dash release", "--no-verify"),
        ] {
            let raw = format!("Use {from} now.");
            let reply = reply_with(vec![replacement(from, to)], &format!("Use {to} now."));
            assert_eq!(
                filter(&raw, &reply, &[]),
                Reply::new(raw),
                "non-qualifying short replacement {from:?} -> {to:?} is reverted"
            );
        }
    }

    #[test]
    fn accept_keeps_glossary_backed_terminal_symbol_conversions() {
        for (raw_text, reply_text, term) in [
            (
                "Run git commit dash dash no verify.",
                "Run git commit --no-verify.",
                "--no-verify",
            ),
            (
                "Run git commit double dash no verify.",
                "Run git commit --no-verify.",
                "--NO-VERIFY",
            ),
            (
                "Run git commit dash dash no verify .",
                "Run git commit --no-verify .",
                "--no-verify",
            ),
            (
                "Start forward slash grill me.",
                "Start /grill-me.",
                "/grill-me",
            ),
            ("Start slash grill me.", "Start /grill-me.", "/grill-me"),
            ("Ask at vortac lead.", "Ask @vortac-lead.", "@vortac-lead"),
            ("Edit dot env dot local.", "Edit .env.local.", ".env.local"),
        ] {
            assert_eq!(
                accept(raw_text, reply_text, &[term.to_string()]),
                Ok(reply_text.to_string()),
                "terminal conversion to {term} is accepted"
            );
        }
    }

    #[test]
    fn accept_still_rejects_ungrounded_or_mismatched_terminal_tails() {
        // Mismatched spoken suffix
        assert_eq!(
            accept(
                "Run git commit dash dash release.",
                "Run git commit --no-verify.",
                &terms(&["--no-verify"])
            ),
            Err(Reject::CutOff),
            "mismatched spoken suffix"
        );
        // Truncated words after the spoken form
        assert_eq!(
            accept(
                "Run git commit dash dash no verify later.",
                "Run git commit --no-verify.",
                &terms(&["--no-verify"])
            ),
            Err(Reject::CutOff),
            "trailing word dropped after spoken symbol"
        );
        // Missing glossary grounding
        assert_eq!(
            accept(
                "Run git commit dash dash no verify.",
                "Run git commit --no-verify.",
                &[]
            ),
            Err(Reject::CutOff),
            "missing glossary grounding"
        );
        // Different glossary term does not ground another symbol
        assert_eq!(
            accept(
                "Run git commit dash dash no verify.",
                "Run git commit --no-verify.",
                &terms(&["--release"])
            ),
            Err(Reject::CutOff),
            "unrelated glossary term"
        );
        // Plain terminal lookalike without symbol prefix
        assert_eq!(
            accept(
                "Run git commit dash dash no verify.",
                "Run git commit no-verify.",
                &terms(&["--no-verify"])
            ),
            Err(Reject::CutOff),
            "plain terminal lookalike with symbol glossary entry"
        );
        assert_eq!(
            accept(
                "Run git commit dash dash no verify.",
                "Run git commit no-verify.",
                &terms(&["no-verify"])
            ),
            Err(Reject::CutOff),
            "plain terminal lookalike with plain glossary entry"
        );
    }

    #[test]
    fn learned_terms_excludes_glossary_symbol_spellings_before_prefix_stripping() {
        // Without pre-normalization exclusion, stripping `@` from `@Aiju` would
        // match the inline spelling `A-I-J-U` and learn `Aiju`.
        let raw = "Ping A-I-J-U at aiju.";
        let reply = Reply {
            replacements: vec![replacement("at aiju", "@Aiju")],
            learned: strings(&["@Aiju"]),
            transcript: "Ping A-I-J-U @Aiju.".to_string(),
        };
        assert_eq!(
            learned_terms(raw, &reply, &terms(&["@aiju"])),
            Vec::<String>::new(),
            "glossary symbol spelling is excluded before prefix stripping"
        );
        assert_eq!(
            learned_terms(raw, &reply, &terms(&["--other"])),
            ["Aiju"],
            "when the symbol spelling is not in the glossary, spelling still qualifies"
        );
    }

    #[test]
    fn filter_keeps_grounded_email_replacements_across_separator_forms() {
        for (raw, from, to, transcript) in [
            (
                "Email Jane.Doe@Example.com now.",
                "Jane.Doe@Example.com",
                "jane.doe@example.com",
                "Email jane.doe@example.com now.",
            ),
            (
                "Email jane dot doe at example dot com now.",
                "jane dot doe at example dot com",
                "jane.doe@example.com",
                "Email jane.doe@example.com now.",
            ),
            (
                "Email jane period doe at example period com now.",
                "jane period doe at example period com",
                "jane.doe@example.com",
                "Email jane.doe@example.com now.",
            ),
            (
                "Email alex underscore smith at company dot org now.",
                "alex underscore smith at company dot org",
                "alex_smith@company.org",
                "Email alex_smith@company.org now.",
            ),
            (
                "Email sam plus billing at acme dot io now.",
                "sam plus billing at acme dot io",
                "sam+billing@acme.io",
                "Email sam+billing@acme.io now.",
            ),
            (
                "Email a dash b at my dash site dot com now.",
                "a dash b at my dash site dot com",
                "a-b@my-site.com",
                "Email a-b@my-site.com now.",
            ),
            (
                "Email a hyphen b at my hyphen site dot co dot uk now.",
                "a hyphen b at my hyphen site dot co dot uk",
                "a-b@my-site.co.uk",
                "Email a-b@my-site.co.uk now.",
            ),
            (
                "Email jane.doe at example.com now.",
                "jane.doe at example.com",
                "jane.doe@example.com",
                "Email jane.doe@example.com now.",
            ),
            (
                "Email jane dot doe @ example dot com now.",
                "jane dot doe @ example dot com",
                "jane.doe@example.com",
                "Email jane.doe@example.com now.",
            ),
            (
                "Email alex_smith @ company dot org now.",
                "alex_smith @ company dot org",
                "alex_smith@company.org",
                "Email alex_smith@company.org now.",
            ),
            (
                "Email sam+billing at acme.io now.",
                "sam+billing at acme.io",
                "sam+billing@acme.io",
                "Email sam+billing@acme.io now.",
            ),
            (
                "Email a-b at my-site dot com now.",
                "a-b at my-site dot com",
                "a-b@my-site.com",
                "Email a-b@my-site.com now.",
            ),
            (
                "Email dev2 period ops at team-1.example.com now.",
                "dev2 period ops at team-1.example.com",
                "dev2.ops@team-1.example.com",
                "Email dev2.ops@team-1.example.com now.",
            ),
        ] {
            let reply = reply_with(vec![replacement(from, to)], transcript);
            assert_eq!(
                filter(raw, &reply, &[]),
                reply,
                "grounded email replacement {from:?} -> {to:?} in {raw:?} survives"
            );
        }
    }

    #[test]
    fn filter_keeps_grounded_email_replacements_with_surrounding_punctuation() {
        for (raw, from, to, transcript) in [
            // Short (3 tokens -> 1 token) with >40% Levenshtein distance: survives only via email grounding.
            (
                "Email x period y@z.io now.",
                "x period y@z.io",
                "x.y@z.io",
                "Email x.y@z.io now.",
            ),
            // Surrounding sentence punctuation and wrappers preserved.
            (
                "Email jane dot doe at example dot com.",
                "jane dot doe at example dot com.",
                "jane.doe@example.com.",
                "Email jane.doe@example.com.",
            ),
            (
                "Email (jane dot doe at example dot com), please.",
                "(jane dot doe at example dot com),",
                "(jane.doe@example.com),",
                "Email (jane.doe@example.com), please.",
            ),
            (
                "Is it jane dot doe at example dot com?",
                "jane dot doe at example dot com?",
                "jane.doe@example.com?",
                "Is it jane.doe@example.com?",
            ),
            (
                "Hello. Jane dot doe at example dot com. Next.",
                "Jane dot doe at example dot com",
                "jane.doe@example.com",
                "Hello. jane.doe@example.com. Next.",
            ),
            (
                "Email jane dot doe at example dot com - thanks.",
                "jane dot doe at example dot com",
                "jane.doe@example.com",
                "Email jane.doe@example.com - thanks.",
            ),
            (
                "Email jane dot doe at example dot com...",
                "jane dot doe at example dot com",
                "jane.doe@example.com",
                "Email jane.doe@example.com...",
            ),
        ] {
            let reply = reply_with(vec![replacement(from, to)], transcript);
            assert_eq!(
                filter(raw, &reply, &[]),
                reply,
                "grounded email replacement {from:?} -> {to:?} in {raw:?} survives"
            );
        }
    }

    #[test]
    fn filter_reverts_ungrounded_email_replacements_including_long_and_numeric_sources() {
        for (label, raw, from, to, transcript, expected) in [
            (
                "source matches email but raw has another address",
                "Email bob at other.org.",
                "jane dot doe at example dot com",
                "jane.doe@example.com",
                "Email jane.doe@example.com.",
                "Email jane dot doe at example dot com.",
            ),
            (
                "raw has address elsewhere but from does not match it",
                "Email jane dot doe at example dot com and bob.",
                "bob",
                "jane.doe@example.com",
                "Email jane dot doe at example dot com and jane.doe@example.com.",
                "Email jane dot doe at example dot com and bob.",
            ),
            (
                "long source bypassing generic short-substitution check",
                "Email one two three four five today.",
                "one two three four five",
                "alice@example.com",
                "Email alice@example.com today.",
                "Email one two three four five today.",
            ),
            (
                "long source with extra leading words",
                "Send to jane dot doe at example dot com.",
                "Send to jane dot doe at example dot com",
                "jane.doe@example.com",
                "jane.doe@example.com.",
                "Send to jane dot doe at example dot com.",
            ),
            (
                "numeric source bypassing generic short-substitution check",
                "Email room 42 today.",
                "room 42",
                "room42@example.com",
                "Email room42@example.com today.",
                "Email room 42 today.",
            ),
            (
                "numeric address with wrong digit",
                "Email user 1 at example dot com.",
                "user 1 at example dot com",
                "user2@example.com",
                "Email user2@example.com.",
                "Email user 1 at example dot com.",
            ),
        ] {
            let reply = reply_with(vec![replacement(from, to)], transcript);
            assert_eq!(
                filter(raw, &reply, &[]),
                Reply::new(expected),
                "ungrounded email replacement ({label}) is reverted and dropped"
            );
        }
    }

    #[test]
    fn filter_reverts_email_replacements_with_bad_boundaries_or_separators_and_keeps_app_terms() {
        use scriber_core::app_terms::AppTerm;

        for (label, raw, from, to, transcript, expected) in [
            (
                "glued leading separator in raw",
                "Email foo.jane at example.com.",
                "jane at example.com",
                "jane@example.com",
                "Email foo.jane@example.com.",
                "Email foo.jane at example.com.",
            ),
            (
                "glued trailing domain label in raw",
                "Email jane at example.com.org.",
                "jane at example.com",
                "jane@example.com",
                "Email jane@example.com.org.",
                "Email jane at example.com.org.",
            ),
            (
                "glued trailing hyphen in raw",
                "Email jane at example.com-extra.",
                "jane at example.com",
                "jane@example.com",
                "Email jane@example.com-extra.",
                "Email jane at example.com-extra.",
            ),
            (
                "missing internal separator",
                "Email jane doe at example dot com.",
                "jane doe at example dot com",
                "jane.doe@example.com",
                "Email jane.doe@example.com.",
                "Email jane doe at example dot com.",
            ),
            (
                "different internal separator",
                "Email jane dash doe at example dot com.",
                "jane dash doe at example dot com",
                "jane.doe@example.com",
                "Email jane.doe@example.com.",
                "Email jane dash doe at example dot com.",
            ),
            (
                "non-email punctuation separator",
                "Email jane, doe at example dot com.",
                "jane, doe at example dot com",
                "jane.doe@example.com",
                "Email jane.doe@example.com.",
                "Email jane, doe at example dot com.",
            ),
        ] {
            let reply = reply_with(vec![replacement(from, to)], transcript);
            assert_eq!(
                filter(raw, &reply, &[]),
                Reply::new(expected),
                "ungrounded email replacement ({label}) is reverted and dropped"
            );
        }

        // Explicit app-term spoken form still takes precedence over email source matching.
        let app = [AppTerm {
            term: "support@example.com".into(),
            spoken: Some("support inbox".into()),
        }];
        let app_raw = "Email support inbox today.";
        let app_reply = reply_with(
            vec![replacement("support inbox", "support@example.com")],
            "Email support@example.com today.",
        );
        assert_eq!(
            filter(app_raw, &app_reply, &app),
            app_reply,
            "explicit app spoken form keeps precedence"
        );
    }

    #[test]
    fn accept_keeps_grounded_terminal_email_addresses() {
        for (raw_text, reply_text) in [
            (
                "Send the report to jane dot doe at example dot com.",
                "Send the report to jane.doe@example.com.",
            ),
            (
                "Send the report to jane period doe at example period com?",
                "Send the report to jane.doe@example.com?",
            ),
            (
                "Send the report to (jane dot doe at example dot com)!",
                "Send the report to (jane.doe@example.com)!",
            ),
            (
                "Send the report to alex underscore smith at company dot org .",
                "Send the report to alex_smith@company.org .",
            ),
            (
                "Send the report to sam plus billing at acme dot io.",
                "Send the report to sam+billing@acme.io.",
            ),
            (
                "Send the report to a dash b at my hyphen site dot co dot uk.",
                "Send the report to a-b@my-site.co.uk.",
            ),
            (
                "Send the report to jane.doe @ example dot com.",
                "Send the report to jane.doe@example.com.",
            ),
            (
                "Send the report to foo at bar.com.",
                "Send the report to foo@bar.com.",
            ),
        ] {
            assert_eq!(
                accept(raw_text, reply_text, &[]),
                Ok(reply_text.to_string()),
                "punctuated terminal email in {reply_text:?} is accepted"
            );
        }
    }

    #[test]
    fn accept_rejects_non_suffix_malformed_and_mismatched_email_tails() {
        for (label, raw_text, reply_text) in [
            (
                "address occurs only earlier in raw",
                "Send the report to jane dot doe at example dot com and check the status later.",
                "Send the report to jane.doe@example.com.",
            ),
            (
                "trailing words dropped after spoken address",
                "Send the report to jane dot doe at example dot com right now.",
                "Send the report to jane.doe@example.com.",
            ),
            (
                "raw shorter than address",
                "One two three four.",
                "One a b jane.doe@example.com.",
            ),
            (
                "malformed: no dot in domain",
                "Send the note to jane at example.",
                "Send the note to jane@example.",
            ),
            (
                "malformed: one-letter TLD",
                "Send the note to jane at example dot c.",
                "Send the note to jane@example.c.",
            ),
            (
                "malformed: numeric TLD",
                "Send the note to jane at example dot 12.",
                "Send the note to jane@example.12.",
            ),
            (
                "malformed: empty local part",
                "Send the note to at example dot com.",
                "Send the note to @example.com.",
            ),
            (
                "malformed: empty domain label",
                "Send the note to jane at dot com.",
                "Send the note to jane@.com.",
            ),
            (
                "malformed: leading dot in local part",
                "Send the note to dot jane at example dot com.",
                "Send the note to .jane@example.com.",
            ),
            (
                "malformed: trailing dot in local part",
                "Send the note to jane dot at example dot com.",
                "Send the note to jane.@example.com.",
            ),
            (
                "malformed: adjacent dots in local part",
                "Send the note to jane dot dot doe at example dot com.",
                "Send the note to jane..doe@example.com.",
            ),
            (
                "malformed: adjacent dots in domain",
                "Send the note to jane at example dot dot com.",
                "Send the note to jane@example..com.",
            ),
            (
                "malformed: leading hyphen in domain label",
                "Send the note to jane at dash example dot com.",
                "Send the note to jane@-example.com.",
            ),
            (
                "malformed: trailing hyphen in domain label",
                "Send the note to jane at example dash dot com.",
                "Send the note to jane@example-.com.",
            ),
            (
                "malformed: underscore in domain",
                "Send the note to jane at ex underscore ample dot com.",
                "Send the note to jane@ex_ample.com.",
            ),
            (
                "malformed: multiple at signs",
                "Send the note to jane at a at b dot com.",
                "Send the note to jane@a@b.com.",
            ),
            (
                "malformed: disallowed character in local part",
                "Send the note to jane!doe at example dot com.",
                "Send the note to jane!doe@example.com.",
            ),
            (
                "malformed: trailing at sign",
                "Send the note to jane at example dot com.",
                "Send the note to jane@example.com@",
            ),
        ] {
            assert_eq!(
                accept(raw_text, reply_text, &[]),
                Err(Reject::CutOff),
                "terminal check rejects {label}"
            );
        }
    }

    #[test]
    fn accept_rejects_separator_mismatched_and_glued_email_tails() {
        for (label, raw_text, reply_text) in [
            (
                "missing internal dot in local part",
                "Send the note to jane doe at example dot com.",
                "Send the note to jane.doe@example.com.",
            ),
            (
                "missing at separator",
                "Send the note to jane dot doe example dot com.",
                "Send the note to jane.doe@example.com.",
            ),
            (
                "missing internal dot in domain",
                "Send the note to jane dot doe at example com.",
                "Send the note to jane.doe@example.com.",
            ),
            (
                "different internal separator: dash for dot",
                "Send the note to jane dash doe at example dot com.",
                "Send the note to jane.doe@example.com.",
            ),
            (
                "different internal separator: hyphen for underscore",
                "Send the note to alex hyphen smith at company dot org.",
                "Send the note to alex_smith@company.org.",
            ),
            (
                "different internal separator: dot for plus",
                "Send the note to sam dot billing at acme dot io.",
                "Send the note to sam+billing@acme.io.",
            ),
            (
                "different literal internal separator: underscore for hyphen",
                "Send the note to a_b at example.com.",
                "Send the note to a-b@example.com.",
            ),
            (
                "glued leading separator before terminal address",
                "Send the note to foo.jane at example dot com.",
                "Send the note to jane@example.com.",
            ),
        ] {
            assert_eq!(
                accept(raw_text, reply_text, &[]),
                Err(Reject::CutOff),
                "terminal check rejects {label}"
            );
        }
    }

    #[test]
    fn accept_exempts_grounded_emails_from_new_word_budget_and_rejects_ungrounded_ones() {
        // Four grounded email conversions in a short reply (budget is 3).
        let short_raw = "Email a at x.com, b at y.org, c at z.net, and d at w.io today.";
        let short_reply = "Email a@x.com, b@y.org, c@z.net, and d@w.io today.";
        assert_eq!(
            accept(short_raw, short_reply, &[]),
            Ok(short_reply.to_string()),
            "four grounded emails in a short reply are exempt from the new-word budget"
        );

        let mixed_raw = "Please email a at x.com, b dot c at y dot org, d_e at z.net, and f plus g at w dot io today.";
        let mixed_reply = "Please email a@x.com, b.c@y.org, d_e@z.net, and f+g@w.io today.";
        assert_eq!(
            accept(mixed_raw, mixed_reply, &[]),
            Ok(mixed_reply.to_string()),
            "four grounded emails with mixed separators are exempt from the new-word budget"
        );

        // Four invented addresses in a short reply with a matching ordinary tail.
        let invented_raw = "Email one, two, three, and four today.";
        let invented_reply = "Email a@x.com, b@y.org, c@z.net, and d@w.io today.";
        assert_eq!(
            accept(invented_raw, invented_reply, &[]),
            Err(Reject::NewWords),
            "four invented addresses exceed the new-word budget"
        );

        // Four malformed addresses receive no grounding exception.
        let malformed_raw = "Email a at x, b at y.c, c at z.12, and d..e at w.io today.";
        let malformed_reply = "Email a@x, b@y.c, c@z.12, and d..e@w.io today.";
        assert_eq!(
            accept(malformed_raw, malformed_reply, &[]),
            Err(Reject::NewWords),
            "four malformed addresses exceed the new-word budget"
        );

        // Four addresses with missing or different internal separators receive no grounding exception.
        let bad_sep_raw = "Email jane doe at x.com, alex dash smith at y.org, sam dot tag at z.net, and bob at w com today.";
        let bad_sep_reply =
            "Email jane.doe@x.com, alex_smith@y.org, sam+tag@z.net, and bob@w.com today.";
        assert_eq!(
            accept(bad_sep_raw, bad_sep_reply, &[]),
            Err(Reject::NewWords),
            "four addresses with missing or wrong separators exceed the new-word budget"
        );

        // Boundary violations receive no grounding exception.
        let boundary_raw =
            "Email foo.a at x.com, b at y.org.net, c at z.io-extra, and d at w.dev@bad today.";
        let boundary_reply = "Email a@x.com, b@y.org, c@z.io, and d@w.dev today.";
        assert_eq!(
            accept(boundary_raw, boundary_reply, &[]),
            Err(Reject::NewWords),
            "four boundary-violating email matches exceed the new-word budget"
        );
    }

    #[test]
    fn learned_terms_excludes_formatted_email_addresses() {
        let lex = FakeLexicon::new(&["email", "send"]);
        let some: Option<&dyn Lexicon> = Some(&lex);

        // Address offered via Reply.learned only (even with inline spelling and title case).
        let raw_spelled = "Email J-A-N-E jane dot doe at example dot com.";
        let from_learned = Reply {
            replacements: vec![],
            learned: strings(&["Jane.Doe@Example.com", "jane.doe@example.com"]),
            transcript: "Email J-A-N-E jane.doe@example.com.".to_string(),
        };
        assert_eq!(
            learned_terms(raw_spelled, &from_learned, &[]),
            Vec::<String>::new(),
            "learned_terms excludes addresses from Reply.learned"
        );
        assert_eq!(
            learned_terms_with_lexicon(raw_spelled, &from_learned, &[], some),
            Vec::<String>::new(),
            "learned_terms_with_lexicon excludes addresses from Reply.learned"
        );

        // Address offered via a replacement target only.
        let from_replacement = Reply {
            replacements: vec![replacement(
                "jane dot doe at example dot com",
                "Jane.Doe@Example.com",
            )],
            learned: vec![],
            transcript: "Email J-A-N-E Jane.Doe@Example.com.".to_string(),
        };
        assert_eq!(
            learned_terms(raw_spelled, &from_replacement, &[]),
            Vec::<String>::new(),
            "learned_terms excludes addresses from replacement targets"
        );
        assert_eq!(
            learned_terms_with_lexicon(raw_spelled, &from_replacement, &[], some),
            Vec::<String>::new(),
            "learned_terms_with_lexicon excludes addresses from replacement targets"
        );

        // Address offered via both alongside a genuine spelled name: only the name is kept.
        let mixed_raw = "Email A-I-J-U at aiju dot dev.";
        let mixed = Reply {
            replacements: vec![replacement("A-I-J-U at aiju dot dev", "aiju@aiju.dev")],
            learned: strings(&["aiju@aiju.dev", "Aiju"]),
            transcript: "Email Aiju at aiju@aiju.dev.".to_string(),
        };
        assert_eq!(
            learned_terms(mixed_raw, &mixed, &[]),
            ["Aiju"],
            "non-address spelled term is still learned while address is excluded"
        );
        assert_eq!(
            learned_terms_with_lexicon(mixed_raw, &mixed, &[], some),
            ["Aiju"],
            "with lexicon, non-address spelled term is still learned while address is excluded"
        );
    }
}

#[cfg(test)]
mod app_tests {
    #[test]
    fn spoken_app_forms_render_and_authorize_only_the_named_replacement() {
        use scriber_core::app_terms::AppTerm;
        use scriber_core::cleanup::{Replacement, Reply, filter, request};
        let app = AppTerm {
            term: "SQL".into(),
            spoken: Some("sequel".into()),
        };
        let raw = "Run the sequel query.";
        let reply = Reply {
            transcript: "Run the SQL query.".into(),
            replacements: vec![Replacement {
                from: "sequel".into(),
                to: "SQL".into(),
            }],
            learned: vec![],
        };
        assert_eq!(filter(raw, &reply, &[]), Reply::new(raw));
        assert_eq!(filter(raw, &reply, std::slice::from_ref(&app)), reply);
        assert_eq!(
            filter(
                raw,
                &reply,
                &[AppTerm {
                    spoken: None,
                    ..app.clone()
                }]
            ),
            Reply::new(raw)
        );
        assert_eq!(
            request(
                raw,
                &["sql".into(), "Other".into()],
                std::slice::from_ref(&app)
            ),
            "Glossary:\nsql (spoken: sequel)\nOther\n\nTranscript:\nRun the sequel query."
        );
        assert_eq!(
            request(
                raw,
                &["SQL".into()],
                &[AppTerm {
                    spoken: None,
                    ..app
                }]
            ),
            "Glossary:\nSQL\n\nTranscript:\nRun the sequel query."
        );
    }

    #[test]
    fn spoken_exemption_requires_both_source_and_target_to_match() {
        use scriber_core::app_terms::AppTerm;
        use scriber_core::cleanup::{Replacement, Reply, filter};
        let app = AppTerm {
            term: "SQL".into(),
            spoken: Some("sequel".into()),
        };
        for (from, to) in [("sequel", "Java"), ("unrelated", "SQL")] {
            let raw = format!("Run the {from} query.");
            let reply = Reply {
                transcript: format!("Run the {to} query."),
                replacements: vec![Replacement {
                    from: from.into(),
                    to: to.into(),
                }],
                learned: vec![],
            };
            assert_eq!(
                filter(&raw, &reply, std::slice::from_ref(&app)),
                Reply::new(raw)
            );
        }
        let raw = "Run the SeQuEl query.";
        let reply = Reply {
            transcript: "Run the sql query.".into(),
            replacements: vec![Replacement {
                from: "SeQuEl".into(),
                to: "sql".into(),
            }],
            learned: vec![],
        };
        assert_eq!(filter(raw, &reply, &[app]), reply);
    }

    #[test]
    fn app_terms_exclude_learning_but_only_written_terms_exempt_new_words() {
        use scriber_core::app_terms::AppTerm;
        use scriber_core::cleanup::{Reject, Reply, accept_reply};
        let spelled_raw = "Zedd is spelled Z-E-D-D";
        let spelled_reply = Reply {
            learned: vec!["Zedd".into()],
            ..Reply::new(spelled_raw)
        };
        assert_eq!(
            accept_reply(spelled_raw, &spelled_reply, &[], &[])
                .unwrap()
                .1,
            ["Zedd"]
        );
        assert_eq!(
            accept_reply(spelled_raw, &spelled_reply, &["Zedd".into()], &[])
                .unwrap()
                .1,
            Vec::<String>::new()
        );
        assert_eq!(
            accept_reply(
                spelled_raw,
                &spelled_reply,
                &[],
                &[AppTerm {
                    term: "ZedName".into(),
                    spoken: Some("Zedd".into())
                }]
            )
            .unwrap()
            .1,
            Vec::<String>::new()
        );
        let budget_raw = "ask the tightbeam lead about the deploy today";
        let budget_reply = Reply::new("ask the alpha beta gamma delta about the deploy today");
        let ungrounded_app = AppTerm {
            term: "alpha beta gamma delta".into(),
            spoken: None,
        };
        assert_eq!(
            accept_reply(
                budget_raw,
                &budget_reply,
                &[],
                std::slice::from_ref(&ungrounded_app)
            ),
            Err(Reject::NewWords),
            "app term without written glossary entry does not exempt new-word budget"
        );
        assert_eq!(
            accept_reply(
                budget_raw,
                &budget_reply,
                std::slice::from_ref(&ungrounded_app.term),
                std::slice::from_ref(&ungrounded_app)
            ),
            Err(Reject::NewWords),
            "ungrounded written glossary introduction is rejected without a spoken match"
        );
        let grounded_app = AppTerm {
            term: "alpha beta gamma delta".into(),
            spoken: Some("tightbeam lead".into()),
        };
        assert_eq!(
            accept_reply(
                budget_raw,
                &budget_reply,
                &[],
                std::slice::from_ref(&grounded_app)
            ),
            Err(Reject::NewWords),
            "spoken app term alone still does not exempt the new-word budget without the written term"
        );
        assert_eq!(
            accept_reply(
                budget_raw,
                &budget_reply,
                std::slice::from_ref(&grounded_app.term),
                std::slice::from_ref(&grounded_app)
            ),
            Ok((
                "ask the alpha beta gamma delta about the deploy today".to_string(),
                Vec::new()
            )),
            "grounded written glossary term with matching app spoken form is accepted"
        );
    }
}
