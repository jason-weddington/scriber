//! The silence filter, the hallucination filter and the joining rule.

#[cfg(test)]
mod tests {
    use scriber_core::ports::Phrase;
    use scriber_core::transcript::{
        HALLUCINATIONS, PHANTOM_BLEED, SAMPLES_PER_CENTISECOND, SEGMENT_SEPARATOR, SHORT_SEGMENT,
        SILENCE_RMS, SILENCE_WINDOW, TRAILING_PADDING, TRAILING_SILENCE_RMS, is_silent, join, keep,
        kept_text, phantom, phrase_audio, samples_at, trim_trailing_silence,
    };

    #[test]
    fn the_constants_are_pinned() {
        assert_eq!(SILENCE_WINDOW, 1_600, "100 ms at 16 kHz");
        assert!((SILENCE_RMS - 0.01).abs() < f32::EPSILON, "-40 dBFS");
        assert_eq!(PHANTOM_BLEED, 1_600, "100 ms at 16 kHz");
        assert_eq!(TRAILING_PADDING, 8_000, "500 ms at 16 kHz");
        assert!(
            (TRAILING_SILENCE_RMS - 0.002).abs() < f32::EPSILON,
            "-54 dBFS"
        );
        assert_eq!(SHORT_SEGMENT, 160_000, "10 s at 16 kHz");
        assert_eq!(SEGMENT_SEPARATOR, "\n\n", "a blank line between segments");
    }

    #[test]
    fn nothing_and_digital_silence_are_silent() {
        assert!(is_silent(&[]), "no samples");
        assert!(is_silent(&vec![0.0; 16_000]), "zeros");
    }

    #[test]
    fn a_quiet_room_is_silent() {
        let hiss: Vec<f32> = (0..16_000)
            .map(|i| if i % 2 == 0 { 0.005 } else { -0.005 })
            .collect();
        assert!(is_silent(&hiss), "-46 dBFS of noise");
    }

    #[test]
    fn speech_is_not_silent() {
        let speech: Vec<f32> = (0..16_000)
            .map(|i| if i % 2 == 0 { 0.5 } else { -0.5 })
            .collect();
        assert!(!is_silent(&speech), "a loud signal of both signs");
    }

    #[test]
    fn one_loud_window_is_enough_however_long_the_quiet() {
        // Ten seconds of zeros with one loud sample: the whole segment's RMS
        // is far below the threshold, but its window's is above it.
        let mut samples = vec![0.0; 160_000];
        samples[80_000] = 0.5;
        assert!(!is_silent(&samples), "the loud window counts");
    }

    #[test]
    fn the_threshold_itself_is_not_silent() {
        assert!(!is_silent(&[SILENCE_RMS]), "exactly at the level");
        assert!(is_silent(&[SILENCE_RMS * 0.99]), "just below it");
    }

    #[test]
    fn text_is_trimmed_and_empty_text_is_dropped() {
        assert_eq!(
            keep(16_000, "  Hello there.\n"),
            Some("Hello there.".to_string()),
            "trimmed"
        );
        assert_eq!(keep(16_000, ""), None, "empty");
        assert_eq!(keep(16_000, " \n "), None, "blank");
    }

    #[test]
    fn a_short_segment_that_is_only_a_hallucination_is_dropped() {
        for h in HALLUCINATIONS {
            assert_eq!(keep(SHORT_SEGMENT - 1, &format!(" {h} ")), None, "{h}");
        }
        assert_eq!(keep(16_000, "THANK YOU."), None, "case is ignored");
        assert_eq!(keep(16_000, "[blank_audio]"), None, "case is ignored");
    }

    #[test]
    fn the_hallucination_list_is_pinned() {
        assert_eq!(
            HALLUCINATIONS,
            [
                "Thank you.",
                "Thank you",
                "Thank you very much.",
                "Thanks for watching!",
                "Thanks for watching.",
                "Thank you for watching.",
                "Thank you for watching!",
                "Bye.",
                "you",
                "[BLANK_AUDIO]",
                "(silence)",
                "Subtitles by the Amara.org community",
            ],
            "the list"
        );
    }

    #[test]
    fn a_long_segment_keeps_the_same_words() {
        assert_eq!(
            keep(SHORT_SEGMENT, "Thank you."),
            Some("Thank you.".to_string()),
            "at the limit"
        );
    }

    #[test]
    fn a_hallucination_inside_real_text_is_kept() {
        assert_eq!(
            keep(16_000, "Thank you. Now the next item."),
            Some("Thank you. Now the next item.".to_string()),
            "only a whole-text match is dropped"
        );
    }

    #[test]
    fn text_without_a_letter_or_digit_is_dropped_at_any_length() {
        for n in [16_000, SHORT_SEGMENT] {
            for t in [".", "...", " . ", "?!", "-", "\u{2014}"] {
                assert_eq!(keep(n, t), None, "{t:?} at {n} samples");
            }
        }
    }

    #[test]
    fn text_with_a_letter_or_digit_is_kept_trimmed() {
        for n in [16_000, SHORT_SEGMENT] {
            for (heard, kept) in [
                ("1.", "1."),
                ("\u{e9}.", "\u{e9}."),
                ("OK.", "OK."),
                (" OK. ", "OK."),
            ] {
                assert_eq!(
                    keep(n, heard),
                    Some(kept.to_string()),
                    "{heard:?} at {n} samples"
                );
            }
        }
    }

    #[test]
    fn segments_join_as_paragraphs_in_order() {
        assert_eq!(
            join(["one", "two", "three"]),
            "one\n\ntwo\n\nthree",
            "three"
        );
        assert_eq!(join(["only"]), "only", "one");
        assert_eq!(join([]), "", "none");
    }

    fn loud(n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| if i % 2 == 0 { 0.5 } else { -0.5 })
            .collect()
    }

    fn trimmed(parts: &[Vec<f32>]) -> usize {
        trim_trailing_silence(&parts.concat()).len()
    }

    #[test]
    fn trimming_keeps_padding_after_the_last_loud_window() {
        assert_eq!(trimmed(&[loud(32_000)]), 32_000, "a");
        assert_eq!(trimmed(&[loud(16_000), vec![0.0; 48_000]]), 24_000, "b");
        assert_eq!(trimmed(&[loud(16_000), vec![0.0; 8_000]]), 24_000, "c1");
        assert_eq!(trimmed(&[loud(16_000), vec![0.0; 7_999]]), 23_999, "c2");
    }

    #[test]
    fn a_window_exactly_at_the_level_is_loud() {
        assert_eq!(
            trim_trailing_silence(&[TRAILING_SILENCE_RMS]).len(),
            1,
            "d1"
        );
        assert_eq!(
            trim_trailing_silence(&[TRAILING_SILENCE_RMS * 0.99]).len(),
            0,
            "d2"
        );
        assert_eq!(
            trimmed(&[vec![0.0; 1_600], vec![TRAILING_SILENCE_RMS]]),
            1_601,
            "d3"
        );
        assert_eq!(
            trimmed(&[
                loud(1_600),
                vec![0.0; 16_000],
                vec![TRAILING_SILENCE_RMS * 0.99]
            ]),
            9_600,
            "d4"
        );
    }

    #[test]
    fn faint_clicks_and_leading_silence_are_handled() {
        let click = vec![0.005; 1_600];
        assert_eq!(
            trimmed(&[loud(16_000), vec![0.0; 16_000], click, vec![0.0; 16_000]]),
            41_600,
            "e: the click reaches the trim level, so it is kept"
        );
        assert_eq!(trimmed(&[vec![0.0; 16_000], loud(100)]), 16_100, "f");
        assert_eq!(
            trimmed(&[vec![0.0; 16_000], loud(1_600), vec![0.0; 32_000]]),
            25_600,
            "g"
        );
    }

    #[test]
    fn quiet_speech_between_the_levels_is_kept() {
        assert_eq!(
            trimmed(&[loud(16_000), vec![0.005; 16_000], vec![0.0; 48_000]]),
            40_000,
            "speech at 0.005 is under the silence level but over the trim level"
        );
    }

    #[test]
    fn quiet_audio_trims_to_nothing() {
        assert_eq!(trimmed(&[]), 0, "h1");
        assert_eq!(trimmed(&[vec![0.0; 16_000]]), 0, "h2");
    }

    #[test]
    fn the_trimmed_audio_is_a_prefix_of_the_input() {
        let s = [loud(16_000), vec![0.0; 48_000]].concat();
        let r = trim_trailing_silence(&s);
        assert_eq!(r, &s[..24_000], "prefix");
        assert!(std::ptr::eq(r.as_ptr(), s.as_ptr()), "same start");
    }

    #[test]
    fn centiseconds_convert_to_samples() {
        assert_eq!(SAMPLES_PER_CENTISECOND, 160, "16 kHz");
        assert_eq!(samples_at(0), 0, "zero");
        assert_eq!(samples_at(1), 160, "one");
        assert_eq!(samples_at(2_980), 476_800, "29.8 s");
        assert_eq!(samples_at(-1), 0, "negative");
        assert_eq!(samples_at(i64::MIN), 0, "most negative");
        assert_eq!(samples_at(i64::MAX), usize::MAX, "saturates");
    }

    fn p(text: &str, start: usize, end: usize) -> Phrase {
        Phrase {
            text: text.into(),
            start,
            end,
        }
    }

    /// Ten seconds of speech, then two of digital silence.
    fn audio_a() -> Vec<f32> {
        [loud(320_000), vec![0.0; 32_000]].concat()
    }

    fn hello() -> Phrase {
        p(" Hello there.", 0, 320_000)
    }

    #[test]
    fn a_phantom_last_phrase_over_silence_is_dropped() {
        let a = audio_a();
        let thanks = p(" Thank you.", 320_000, 352_000);
        assert_eq!(
            kept_text(&a, &[hello(), thanks.clone()]),
            Some("Hello there.".to_string()),
            "a"
        );
        let hum = [loud(320_000), vec![SILENCE_RMS * 0.99; 32_000]].concat();
        assert_eq!(
            kept_text(&hum, &[hello(), thanks.clone()]),
            Some("Hello there.".to_string()),
            "a2"
        );
        let spoken = [loud(320_000), loud(32_000)].concat();
        assert_eq!(
            kept_text(&spoken, &[hello(), thanks]),
            Some("Hello there. Thank you.".to_string()),
            "b"
        );
    }

    #[test]
    fn a_window_at_the_silence_level_is_evidence_of_speech() {
        let short = p(" Thank you.", 320_000, 350_401);
        let mut at = audio_a();
        if let Some(s) = at.get_mut(350_400) {
            *s = SILENCE_RMS;
        }
        assert_eq!(
            kept_text(&at, &[hello(), short.clone()]),
            Some("Hello there. Thank you.".to_string()),
            "b2 at the level"
        );
        let mut below = audio_a();
        if let Some(s) = below.get_mut(350_400) {
            *s = SILENCE_RMS * 0.99;
        }
        assert_eq!(
            kept_text(&below, &[hello(), short]),
            Some("Hello there.".to_string()),
            "b2 below the level"
        );
    }

    #[test]
    fn only_a_whole_text_match_of_the_last_phrase_is_dropped() {
        let a = audio_a();
        assert_eq!(
            kept_text(&a, &[hello(), p(" Thank you. Okay.", 320_000, 352_000)]),
            Some("Hello there. Thank you. Okay.".to_string()),
            "c"
        );
        assert_eq!(
            kept_text(&a, &[hello(), p("  thank YOU.  ", 320_000, 352_000)]),
            Some("Hello there.".to_string()),
            "d"
        );
        let first = [vec![0.0; 32_000], loud(320_000)].concat();
        assert_eq!(
            kept_text(
                &first,
                &[
                    p(" Thank you.", 0, 32_000),
                    p(" Hello there.", 32_000, 352_000)
                ]
            ),
            Some("Thank you. Hello there.".to_string()),
            "e"
        );
        assert_eq!(
            kept_text(
                &a,
                &[
                    hello(),
                    p(" Thank you.", 320_000, 336_000),
                    p(" Thank you.", 336_000, 352_000)
                ]
            ),
            Some("Hello there. Thank you.".to_string()),
            "f"
        );
    }

    #[test]
    fn the_last_phrase_is_judged_on_its_own_span() {
        let a = audio_a();
        assert_eq!(
            kept_text(&a, &[hello(), p(" Thank you.", 318_399, 352_000)]),
            Some("Hello there. Thank you.".to_string()),
            "g: voice past one bleed window is kept"
        );
        for (start, end) in [
            (318_400, 352_000),
            (320_000, 352_000),
            (320_000, 400_000),
            (400_000, 410_000),
            (345_000, 330_000),
        ] {
            assert_eq!(
                kept_text(&a, &[hello(), p(" Thank you.", start, end)]),
                Some("Hello there.".to_string()),
                "g: {start}..{end}"
            );
        }
    }

    #[test]
    fn a_single_phrase_follows_the_same_rules() {
        assert_eq!(
            kept_text(&vec![0.0; 16_000], &[p(" Thank you.", 0, 16_000)]),
            None,
            "h silent"
        );
        assert_eq!(
            kept_text(&loud(176_000), &[p(" Thank you.", 0, 176_000)]),
            Some("Thank you.".to_string()),
            "h spoken, long"
        );
        assert_eq!(
            kept_text(&loud(16_000), &[p(" Thank you.", 0, 16_000)]),
            None,
            "h spoken, short"
        );
        assert_eq!(kept_text(&loud(16_000), &[]), None, "i");
        assert_eq!(kept_text(&loud(16_000), &[p(" .", 0, 16_000)]), None, "j");
    }

    #[test]
    fn a_phrase_audio_is_its_span_clamped_to_the_audio() {
        let a = audio_a();
        assert_eq!(phrase_audio(&a, &p("x", 400_000, 410_000)).len(), 0, "past");
        assert_eq!(
            phrase_audio(&a, &p("x", 345_000, 330_000)).len(),
            0,
            "inverted"
        );
        assert_eq!(
            phrase_audio(&a, &p("x", 320_000, 400_000)).len(),
            32_000,
            "clamped"
        );
        let inside = phrase_audio(&a, &p("x", 10, 20));
        assert_eq!(inside.len(), 10, "inside");
        assert!(
            std::ptr::eq(inside.as_ptr(), a[10..].as_ptr()),
            "same start"
        );
    }

    #[test]
    fn a_phantom_is_an_invention_over_silence() {
        let a = audio_a();
        assert!(phantom(&a, &p(" Thank you.", 320_000, 352_000)), "invented");
        assert!(!phantom(&a, &p(" Hello.", 320_000, 352_000)), "real words");
    }

    const TRAILING_ACKS: [&str; 4] = ["Okay.", "Okay", "OK.", "OK"];

    #[test]
    fn a_trailing_acknowledgement_over_silence_is_dropped() {
        let a = audio_a();
        let hum = [loud(320_000), vec![SILENCE_RMS * 0.99; 32_000]].concat();
        let spoken = [loud(320_000), loud(32_000)].concat();
        for ack in TRAILING_ACKS {
            let tail = p(&format!(" {ack}"), 320_000, 352_000);
            assert_eq!(
                kept_text(&a, &[hello(), tail.clone()]),
                Some("Hello there.".to_string()),
                "{ack} over digital silence"
            );
            assert_eq!(
                kept_text(&hum, &[hello(), tail.clone()]),
                Some("Hello there.".to_string()),
                "{ack} over room hum"
            );
            assert_eq!(
                kept_text(&spoken, &[hello(), tail]),
                Some(format!("Hello there. {ack}")),
                "{ack} over speech"
            );
        }
        for variant in ["  oKaY.  ", "\tOKAY\n", "  oK. ", "  ok  "] {
            assert_eq!(
                kept_text(&a, &[hello(), p(variant, 320_000, 352_000)]),
                Some("Hello there.".to_string()),
                "{variant:?} case and whitespace"
            );
        }
    }

    #[test]
    fn a_voiced_final_acknowledgement_at_the_silence_level_is_kept() {
        for ack in TRAILING_ACKS {
            let short = p(&format!(" {ack}"), 320_000, 350_401);
            let mut at = audio_a();
            if let Some(s) = at.get_mut(350_400) {
                *s = SILENCE_RMS;
            }
            assert_eq!(
                kept_text(&at, &[hello(), short.clone()]),
                Some(format!("Hello there. {ack}")),
                "{ack} at SILENCE_RMS"
            );
            let mut below = audio_a();
            if let Some(s) = below.get_mut(350_400) {
                *s = SILENCE_RMS * 0.99;
            }
            assert_eq!(
                kept_text(&below, &[hello(), short]),
                Some("Hello there.".to_string()),
                "{ack} below SILENCE_RMS"
            );
        }
    }

    #[test]
    fn a_non_final_or_compound_silent_acknowledgement_is_kept() {
        let a = audio_a();
        let first = [vec![0.0; 32_000], loud(320_000)].concat();
        assert_eq!(
            kept_text(
                &first,
                &[p(" Okay.", 0, 32_000), p(" Hello there.", 32_000, 352_000)]
            ),
            Some("Okay. Hello there.".to_string()),
            "non-final silent Okay."
        );
        assert_eq!(
            kept_text(
                &a,
                &[
                    hello(),
                    p(" Okay.", 320_000, 336_000),
                    p(" Okay.", 336_000, 352_000)
                ]
            ),
            Some("Hello there. Okay.".to_string()),
            "only the final silent Okay. is dropped"
        );
        assert_eq!(
            kept_text(&a, &[hello(), p(" Thank you. Okay.", 320_000, 352_000)]),
            Some("Hello there. Thank you. Okay.".to_string()),
            "compound phrase with Thank you. Okay."
        );
        assert_eq!(
            kept_text(&a, &[hello(), p(" Okay. Got it.", 320_000, 352_000)]),
            Some("Hello there. Okay. Got it.".to_string()),
            "compound phrase starting with Okay."
        );
    }

    #[test]
    fn short_spoken_acknowledgements_are_kept() {
        for ack in TRAILING_ACKS {
            assert_eq!(
                keep(SHORT_SEGMENT - 1, &format!(" {ack} ")),
                Some(ack.to_string()),
                "keep below SHORT_SEGMENT: {ack}"
            );
            assert_eq!(
                keep(16_000, ack),
                Some(ack.to_string()),
                "keep short: {ack}"
            );
            assert_eq!(
                kept_text(&loud(16_000), &[p(&format!(" {ack}"), 0, 16_000)]),
                Some(ack.to_string()),
                "kept_text short voiced: {ack}"
            );
        }
    }

    #[test]
    fn a_sole_silent_acknowledgement_with_speech_elsewhere_is_dropped() {
        let a = audio_a();
        assert!(!is_silent(&a), "audio has audible samples elsewhere");
        for ack in TRAILING_ACKS {
            let phrase = p(&format!(" {ack}"), 320_000, 352_000);
            assert_eq!(
                phrase_audio(&a, &phrase).len(),
                32_000,
                "nonempty silent phrase span"
            );
            assert_eq!(kept_text(&a, &[phrase]), None, "{ack}");
        }
    }

    #[test]
    fn a_trailing_acknowledgement_over_silence_is_a_phantom() {
        let a = audio_a();
        for ack in TRAILING_ACKS {
            assert!(
                phantom(&a, &p(&format!(" {ack}"), 320_000, 352_000)),
                "{ack} over silence"
            );
            assert!(
                !phantom(&a, &p(&format!(" {ack}"), 0, 320_000)),
                "{ack} over speech"
            );
        }
        assert!(
            phantom(&a, &p("  oKaY.  ", 320_000, 352_000)),
            "mixed case and whitespace"
        );
        assert!(
            !phantom(&a, &p(" Hello.", 320_000, 352_000)),
            "real words over silence"
        );
    }

    #[test]
    fn an_acknowledgement_with_an_empty_clamped_span_is_a_phantom() {
        let a = audio_a();
        for (label, phrase) in [
            ("past end", p(" Okay.", 400_000, 410_000)),
            ("inverted in silence", p(" OK.", 345_000, 330_000)),
            ("inverted in speech", p(" Okay", 20_000, 10_000)),
            ("zero width in speech", p(" OK", 16_000, 16_000)),
        ] {
            assert!(
                phrase_audio(&a, &phrase).is_empty(),
                "{label}: clamped span is empty"
            );
            assert!(
                phantom(&a, &phrase),
                "{label}: empty clamped span counts as silent"
            );
        }
    }

    fn tone(n: usize, amplitude: f32) -> Vec<f32> {
        (0..n)
            .map(|i| if i % 2 == 0 { amplitude } else { -amplitude })
            .collect()
    }

    /// Synthetic 485,376-sample (30.336 s) recording modelling active speech
    /// (~0.06 RMS in `[478_400, 480_000)`) bleeding across the 30 s boundary
    /// for exactly 1,600 samples (~0.026 RMS in `[480_000, 481_600)`) into room
    /// tone (~0.003 RMS in `[481_600, 485_376)`).
    fn boundary_bleed_recording() -> Vec<f32> {
        let samples = [
            tone(478_400, 0.06),
            tone(1_600, 0.06),
            tone(1_600, 0.026),
            tone(3_776, 0.003),
        ]
        .concat();
        assert_eq!(samples.len(), 485_376, "30.336 s at 16 kHz");
        samples
    }

    #[test]
    fn a_trailing_phantom_with_one_window_of_boundary_bleed_is_dropped() {
        let samples = boundary_bleed_recording();
        let lead = p(" What is the REST SDK for?", 0, 479_680);
        let thanks = p(" Thank you.", 480_000, 484_480);
        assert!(
            !is_silent(phrase_audio(&samples, &thanks)),
            "the full phrase span is not silent because of leading bleed"
        );
        assert_eq!(
            kept_text(&samples, &[lead, thanks]),
            Some("What is the REST SDK for?".to_string()),
            "trailing Thank you. with 100 ms boundary bleed is dropped"
        );
    }

    #[test]
    fn a_short_voiced_candidate_after_loud_partial_preceding_window_is_a_phantom() {
        let at_level = [vec![SILENCE_RMS], loud(800)].concat();
        let phrase = p(" Thank you.", 1, 801);
        assert!(
            phrase_audio(&at_level, &phrase).len() < PHANTOM_BLEED,
            "candidate span is shorter than PHANTOM_BLEED"
        );
        assert!(
            !is_silent(phrase_audio(&at_level, &phrase)),
            "candidate span is voiced"
        );
        assert!(
            phantom(&at_level, &phrase),
            "1-sample partial preceding window at SILENCE_RMS triggers bleed allowance"
        );

        let below_level = [vec![SILENCE_RMS * 0.99], loud(800)].concat();
        assert!(
            !phantom(&below_level, &phrase),
            "1-sample partial preceding window below SILENCE_RMS does not trigger allowance"
        );

        // 400 samples at 0.015 have RMS 0.015 (>= 0.01) on their own length,
        // whereas dividing by SILENCE_WINDOW would give 0.0075 (< 0.01).
        let multi_partial = [tone(400, 0.015), loud(800)].concat();
        assert!(
            phantom(&multi_partial, &p(" Thank you.", 400, 1_200)),
            "multi-sample partial preceding window uses its actual sample count"
        );
    }

    #[test]
    fn a_voiced_candidate_preceded_by_quiet_audio_is_retained() {
        // Earlier audio outside the immediately preceding SILENCE_WINDOW is loud,
        // but the immediately preceding window itself is below SILENCE_RMS.
        let samples = [
            loud(SILENCE_WINDOW),
            vec![SILENCE_RMS * 0.99; SILENCE_WINDOW],
            loud(PHANTOM_BLEED),
            vec![0.0; 3_200],
        ]
        .concat();
        let start = SILENCE_WINDOW * 2;
        let end = samples.len();
        assert!(
            !phantom(&samples, &p(" Thank you.", start, end)),
            "loud audio earlier than the immediately preceding window does not qualify"
        );
        assert!(
            !phantom(&samples, &p(" Okay.", start, end)),
            "acknowledgement preceded by quiet window is also retained"
        );

        let all_quiet_before = [
            vec![0.0; SILENCE_WINDOW],
            loud(PHANTOM_BLEED),
            vec![0.0; 3_200],
        ]
        .concat();
        assert!(
            !phantom(
                &all_quiet_before,
                &p(" Thank you.", SILENCE_WINDOW, all_quiet_before.len())
            ),
            "digital silence immediately before phrase does not trigger allowance"
        );
    }

    #[test]
    fn a_voiced_candidate_starting_at_sample_zero_is_retained() {
        let with_tail = [loud(PHANTOM_BLEED), vec![0.0; 3_200]].concat();
        assert!(
            !phantom(&with_tail, &p(" Thank you.", 0, with_tail.len())),
            "empty preceding window at sample zero never triggers bleed allowance"
        );
        assert!(
            !phantom(&with_tail, &p(" Okay.", 0, with_tail.len())),
            "acknowledgement starting at sample zero is retained"
        );
        let shorter = loud(800);
        assert!(
            !phantom(&shorter, &p(" Thank you.", 0, shorter.len())),
            "candidate shorter than PHANTOM_BLEED starting at sample zero is retained"
        );
    }

    #[test]
    fn a_candidate_with_voice_at_silence_rms_in_the_remainder_is_retained() {
        // Preceding loud window + PHANTOM_BLEED loud + 1 silent full window + 1-sample partial window.
        let base = [
            loud(SILENCE_WINDOW),
            loud(PHANTOM_BLEED),
            vec![0.0; SILENCE_WINDOW],
            vec![0.0],
        ]
        .concat();
        let start = SILENCE_WINDOW;
        let end = base.len();
        let phrase = p(" Thank you.", start, end);

        let mut at = base.clone();
        if let Some(last) = at.last_mut() {
            *last = SILENCE_RMS;
        }
        assert!(
            !phantom(&at, &phrase),
            "remainder partial window at SILENCE_RMS retains the candidate"
        );

        let mut below = base;
        if let Some(last) = below.last_mut() {
            *last = SILENCE_RMS * 0.99;
        }
        assert!(
            phantom(&below, &phrase),
            "remainder partial window below SILENCE_RMS drops the candidate"
        );

        // Boundary right after PHANTOM_BLEED: 1 sample at SILENCE_RMS is retained.
        let at_edge = [loud(SILENCE_WINDOW), loud(PHANTOM_BLEED), vec![SILENCE_RMS]].concat();
        assert!(
            !phantom(&at_edge, &p(" Thank you.", SILENCE_WINDOW, at_edge.len())),
            "single sample at SILENCE_RMS immediately after PHANTOM_BLEED is retained"
        );
    }

    #[test]
    fn trailing_acknowledgements_with_boundary_bleed_are_dropped() {
        let samples = boundary_bleed_recording();
        let lead = p(" What is the REST SDK for?", 0, 479_680);
        for ack in TRAILING_ACKS {
            let tail = p(&format!(" {ack}"), 480_000, 484_480);
            assert_eq!(
                kept_text(&samples, &[lead.clone(), tail]),
                Some("What is the REST SDK for?".to_string()),
                "{ack} with boundary bleed is dropped"
            );
        }
        for variant in ["  oKaY.  ", "  ok. "] {
            let tail = p(variant, 480_000, 484_480);
            assert_eq!(
                kept_text(&samples, &[lead.clone(), tail]),
                Some("What is the REST SDK for?".to_string()),
                "{variant:?} with boundary bleed is dropped"
            );
        }
    }

    #[test]
    fn a_non_final_phrase_meeting_the_bleed_condition_is_retained() {
        let samples = [
            tone(318_400, 0.06),
            tone(1_600, 0.06),
            tone(1_600, 0.026),
            tone(2_880, 0.003),
            loud(16_000),
        ]
        .concat();
        let first = p(" Hello there.", 0, 319_680);
        let mid = p(" Thank you.", 320_000, 324_480);
        let last = p(" Next item.", 324_480, samples.len());
        assert!(
            phantom(&samples, &mid),
            "earlier phrase itself meets the bleed condition"
        );
        assert_eq!(
            kept_text(&samples, &[first, mid, last]),
            Some("Hello there. Thank you. Next item.".to_string()),
            "only the final phrase may be dropped"
        );
    }

    #[test]
    fn a_compound_final_phrase_meeting_the_bleed_condition_is_retained() {
        let samples = boundary_bleed_recording();
        let lead = p(" What is the REST SDK for?", 0, 479_680);
        let compound = p(" Thank you. Okay.", 480_000, 484_480);
        assert!(
            !phantom(&samples, &compound),
            "compound text does not match a single phantom candidate"
        );
        assert_eq!(
            kept_text(&samples, &[lead, compound]),
            Some("What is the REST SDK for? Thank you. Okay.".to_string()),
            "compound final phrase is retained despite boundary bleed"
        );
    }
}
