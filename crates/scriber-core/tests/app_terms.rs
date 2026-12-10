//! Embedder term normalization and wire forms.
#[cfg(test)]
mod app_tests {
    use scriber_core::app_terms::{
        AppTerm, MAX_CHARS, MAX_TERMS, RankedTerm, normalize, normalize_ranked,
    };

    fn app(term: &str, spoken: Option<&str>) -> AppTerm {
        AppTerm {
            term: term.into(),
            spoken: spoken.map(str::to_string),
        }
    }

    #[test]
    fn limits_and_json_are_pinned() {
        assert_eq!((MAX_TERMS, MAX_CHARS), (200, 64));
        for text in [
            r#"{"term":"Zed"}"#,
            r#"{"term":"tightbeam-lead","spoken":"tightbeam lead"}"#,
        ] {
            let term: AppTerm = serde_json::from_str(text).unwrap();
            assert_eq!(serde_json::to_string(&term).unwrap(), text);
        }
        assert_eq!(
            serde_json::from_str::<AppTerm>(r#"{"term":"Zed"}"#)
                .unwrap()
                .spoken,
            None
        );
    }

    #[test]
    fn ranked_term_variants_round_trip_through_serde() {
        let cases = [
            (
                RankedTerm::Term(app("Zed", None)),
                r#"{"Term":{"term":"Zed"}}"#,
            ),
            (
                RankedTerm::Term(app("tightbeam-lead", Some("tightbeam lead"))),
                r#"{"Term":{"term":"tightbeam-lead","spoken":"tightbeam lead"}}"#,
            ),
            (RankedTerm::UserVocabulary, r#""UserVocabulary""#),
        ];
        for (value, json) in cases {
            assert_eq!(serde_json::to_string(&value).unwrap(), json);
            assert_eq!(serde_json::from_str::<RankedTerm>(json).unwrap(), value);
        }
        let list = vec![
            RankedTerm::Term(app("Vortac", Some("vortak"))),
            RankedTerm::UserVocabulary,
            RankedTerm::Term(app("Scriber", None)),
        ];
        let encoded = serde_json::to_string(&list).unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<RankedTerm>>(&encoded).unwrap(),
            list
        );
    }

    #[test]
    fn normalization_cleans_drops_and_preserves_priority() {
        assert_eq!(normalize(vec![]), []);
        let long = "é".repeat(64);
        let over = "é".repeat(65);
        assert_eq!(
            normalize(vec![
                app("", None),
                app(" \t ", None),
                app(" a\nb ", Some(" a\rb c ")),
                app(&long, None),
                app(&over, None),
                app("Zed", Some("zed aloud")),
                app("zed", Some("other")),
                app("term (x)", Some("say x"))
            ]),
            vec![
                app("ab", Some("ab c")),
                app(&long, None),
                app("Zed", Some("zed aloud")),
                app("term (x)", Some("say x"))
            ]
        );
        assert_eq!(
            normalize(vec![app("Zed", None), app("zed", Some("other"))]),
            vec![app("Zed", None)]
        );
        let mut with_noise = vec![
            app("", None),
            app(&"é".repeat(65), None),
            app("term0", Some("first")),
            app("TERM0", Some("duplicate")),
        ];
        for i in 1..205 {
            with_noise.push(app(&format!("term{i}"), None));
        }
        let expected: Vec<_> = (0..200)
            .map(|i| {
                if i == 0 {
                    app("term0", Some("first"))
                } else {
                    app(&format!("term{i}"), None)
                }
            })
            .collect();
        assert_eq!(normalize(with_noise), expected);
    }

    #[test]
    fn ranked_normalization_counts_only_valid_unique_explicit_entries_and_preserves_markers() {
        assert_eq!(normalize_ranked(vec![]), []);

        let mut input = vec![
            RankedTerm::UserVocabulary,
            RankedTerm::Term(app("", None)),
            RankedTerm::Term(app(" \t\n ", None)),
            RankedTerm::Term(app(&"é".repeat(65), Some("too long"))),
            RankedTerm::Term(app("  term0\n", Some(" say zero "))),
            RankedTerm::Term(app("TERM0", Some("duplicate ignored"))),
        ];
        for i in 1..100 {
            input.push(RankedTerm::Term(app(&format!("term{i}"), None)));
        }
        // Invalid and duplicate entries around the middle plus a second marker.
        input.push(RankedTerm::UserVocabulary);
        input.push(RankedTerm::Term(app("term50", Some("dup mid"))));
        input.push(RankedTerm::Term(app(&"x".repeat(65), None)));
        for i in 100..200 {
            input.push(RankedTerm::Term(app(&format!("term{i}"), None)));
        }
        // Overflow explicit terms before and after a marker beyond the 200-explicit cap.
        input.push(RankedTerm::Term(app("term200", Some("overflow before"))));
        input.push(RankedTerm::Term(app("term201", None)));
        input.push(RankedTerm::UserVocabulary);
        input.push(RankedTerm::Term(app("term202", Some("overflow after"))));

        let normalized = normalize_ranked(input);

        let mut expected = vec![
            RankedTerm::UserVocabulary,
            RankedTerm::Term(app("term0", Some("say zero"))),
        ];
        for i in 1..100 {
            expected.push(RankedTerm::Term(app(&format!("term{i}"), None)));
        }
        expected.push(RankedTerm::UserVocabulary);
        for i in 100..200 {
            expected.push(RankedTerm::Term(app(&format!("term{i}"), None)));
        }
        expected.push(RankedTerm::UserVocabulary);

        assert_eq!(normalized, expected);
        assert_eq!(
            normalized
                .iter()
                .filter(|entry| matches!(entry, RankedTerm::Term(_)))
                .count(),
            200,
            "exactly 200 unique valid explicit terms retained"
        );
        assert_eq!(
            normalized
                .iter()
                .filter(|entry| matches!(entry, RankedTerm::UserVocabulary))
                .count(),
            3,
            "all three marker positions preserved including beyond the 200-explicit cap"
        );
    }

    #[test]
    fn spoken_forms_have_independent_limits_and_no_parentheses() {
        for spoken in ["", "  ", "ZED", "tight (beam)", "tight)beam", "(beam"] {
            assert_eq!(
                normalize(vec![app("Zed", Some(spoken))]),
                vec![app("Zed", None)],
                "{spoken}"
            );
        }
        assert_eq!(
            normalize(vec![app("Zed", Some(&"é".repeat(65)))]),
            vec![app("Zed", None)]
        );
        assert_eq!(
            normalize(vec![app("Zed", Some(&"é".repeat(64)))]),
            vec![app("Zed", Some(&"é".repeat(64)))]
        );
    }
}
