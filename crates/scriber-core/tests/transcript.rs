//! The silence filter, the hallucination filter and the joining rule.

#[cfg(test)]
mod tests {
    use scriber_core::ports::{Phrase, Transcription};
    use scriber_core::transcript::{
        HALLUCINATIONS, PHANTOM_BLEED, SAMPLES_PER_CENTISECOND, SEGMENT_SEPARATOR, SHORT_SEGMENT,
        SILENCE_RMS, SILENCE_WINDOW, TRAILING_PADDING, TRAILING_SILENCE_RMS, is_silent, join, keep,
        kept_text, kept_transcription, phantom, phrase_audio, samples_at, trim_trailing_silence,
    };

    #[test]
    fn the_constants_are_pinned() {
        assert_eq!(SILENCE_WINDOW, 1_600, "100 ms at 16 kHz");
        assert!((SILENCE_RMS - 0.01).abs() < f32::EPSILON, "-40 dBFS");
        assert_eq!(PHANTOM_BLEED, 3_200, "200 ms at 16 kHz");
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
        let hum = [loud(320_000), vec![SILENCE_RMS * 0.99; 32_000]].concat();
        let spoken = [loud(320_000), loud(32_000)].concat();
        for tail_text in [
            " Yeah.",
            " Thank you.",
            "  thank YOU.  ",
            " Okay.",
            "  oKaY.  ",
            " Hello.",
            " Arbitrary trailing words.",
            " Thank you. Okay.",
            " Okay. Got it.",
        ] {
            let tail = p(tail_text, 320_000, 352_000);
            assert_eq!(
                kept_text(&a, &[hello(), tail.clone()]),
                Some("Hello there.".to_string()),
                "{tail_text:?} over digital silence"
            );
            assert_eq!(
                kept_text(&hum, &[hello(), tail.clone()]),
                Some("Hello there.".to_string()),
                "{tail_text:?} over room tone"
            );
            assert_eq!(
                kept_text(&spoken, &[hello(), tail]),
                Some(format!("Hello there.{tail_text}").trim().to_string()),
                "{tail_text:?} over speech"
            );
        }
    }

    #[test]
    fn a_window_at_the_silence_level_is_evidence_of_speech() {
        for text in [" Thank you.", " Okay.", " Yeah.", " Hello."] {
            let short = p(text, 320_000, 350_401);
            let mut at = audio_a();
            if let Some(s) = at.get_mut(350_400) {
                *s = SILENCE_RMS;
            }
            assert_eq!(
                kept_text(&at, &[hello(), short.clone()]),
                Some(format!("Hello there.{text}")),
                "{text:?} at the level"
            );
            let mut below = audio_a();
            if let Some(s) = below.get_mut(350_400) {
                *s = SILENCE_RMS * 0.99;
            }
            assert_eq!(
                kept_text(&below, &[hello(), short]),
                Some("Hello there.".to_string()),
                "{text:?} below the level"
            );
        }
    }

    #[test]
    fn earlier_phrases_satisfying_phantom_are_retained() {
        let a = audio_a();
        let first_silent = [vec![0.0; 32_000], loud(320_000)].concat();
        for text in [" Thank you.", " Okay.", " Yeah.", " Arbitrary."] {
            let early = p(text, 0, 32_000);
            assert!(
                phantom(&first_silent, &early),
                "{text:?}: non-final phrase independently satisfies phantom"
            );
            assert_eq!(
                kept_text(&first_silent, &[early, p(" Hello there.", 32_000, 352_000)]),
                Some(format!("{text} Hello there.").trim().to_string()),
                "{text:?}: non-final silent phrase is retained"
            );

            let mid = p(text, 320_000, 336_000);
            let last = p(" Yeah.", 336_000, 352_000);
            assert!(
                phantom(&a, &mid) && phantom(&a, &last),
                "{text:?}: both mid and final independently satisfy phantom"
            );
            assert_eq!(
                kept_text(&a, &[hello(), mid, last]),
                Some(format!("Hello there.{text}")),
                "{text:?}: only the final silent phrase is dropped"
            );
        }
    }

    #[test]
    fn the_last_phrase_is_judged_on_its_own_span() {
        let a = audio_a();
        for text in [" Thank you.", " Yeah.", " Hello."] {
            // 315_200..320_000 has 4_800 loud samples: 3_200 of bleed plus a
            // full 1_600-sample audible remainder window.
            assert_eq!(
                kept_text(&a, &[hello(), p(text, 315_200, 352_000)]),
                Some(format!("Hello there.{text}")),
                "{text:?}: clearly audible remainder window past PHANTOM_BLEED is kept"
            );
            for (start, end) in [
                (316_800, 352_000),
                (318_400, 352_000),
                (320_000, 352_000),
                (320_000, 400_000),
                (400_000, 410_000),
                (345_000, 330_000),
            ] {
                assert_eq!(
                    kept_text(&a, &[hello(), p(text, start, end)]),
                    Some("Hello there.".to_string()),
                    "{text:?}: {start}..{end}"
                );
            }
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
    fn a_phantom_is_judged_by_audio_alone() {
        let a = audio_a();
        for text in [
            " Thank you.",
            " Okay.",
            " Yeah.",
            " Hello.",
            " Arbitrary compound. Phrase.",
        ] {
            assert!(
                phantom(&a, &p(text, 320_000, 352_000)),
                "{text:?} over silence"
            );
            assert!(!phantom(&a, &p(text, 0, 320_000)), "{text:?} over speech");
        }
    }

    #[test]
    fn short_spoken_standalone_phrases_starting_at_sample_zero_are_kept() {
        for word in ["Okay.", "Okay", "OK.", "OK", "Yeah.", "Yeah"] {
            assert_eq!(
                keep(SHORT_SEGMENT - 1, &format!(" {word} ")),
                Some(word.to_string()),
                "keep below SHORT_SEGMENT: {word}"
            );
            assert_eq!(
                keep(16_000, word),
                Some(word.to_string()),
                "keep short: {word}"
            );
            assert_eq!(
                kept_text(&loud(16_000), &[p(&format!(" {word}"), 0, 16_000)]),
                Some(word.to_string()),
                "kept_text short voiced at sample zero: {word}"
            );
            let with_tail = [loud(PHANTOM_BLEED), vec![0.0; 3_200]].concat();
            assert_eq!(
                kept_text(&with_tail, &[p(&format!(" {word}"), 0, with_tail.len())]),
                Some(word.to_string()),
                "kept_text voiced at sample zero with quiet tail: {word}"
            );
        }
    }

    #[test]
    fn a_sole_silent_phrase_with_speech_elsewhere_is_dropped() {
        let a = audio_a();
        assert!(!is_silent(&a), "audio has audible samples elsewhere");
        for text in [" Okay.", " OK.", " Yeah.", " Hello.", " Thank you."] {
            let phrase = p(text, 320_000, 352_000);
            assert_eq!(
                phrase_audio(&a, &phrase).len(),
                32_000,
                "nonempty silent phrase span"
            );
            assert_eq!(kept_text(&a, &[phrase]), None, "{text:?}");
        }
    }

    #[test]
    fn a_phrase_with_an_empty_clamped_span_is_a_phantom() {
        let a = audio_a();
        for text in [
            " Yeah.",
            " Hello.",
            " Arbitrary words.",
            " Okay.",
            " Thank you.",
        ] {
            for (label, start, end) in [
                ("past end", 400_000, 410_000),
                ("inverted in silence", 345_000, 330_000),
                ("inverted in speech", 20_000, 10_000),
                ("zero width in speech", 16_000, 16_000),
                ("zero width in silence", 336_000, 336_000),
            ] {
                let phrase = p(text, start, end);
                assert!(
                    phrase_audio(&a, &phrase).is_empty(),
                    "{text:?} {label}: clamped span is empty"
                );
                assert!(
                    phantom(&a, &phrase),
                    "{text:?} {label}: empty clamped span counts as silent"
                );
            }
        }
    }

    fn tone(n: usize, amplitude: f32) -> Vec<f32> {
        (0..n)
            .map(|i| if i % 2 == 0 { amplitude } else { -amplitude })
            .collect()
    }

    /// Synthetic 485,376-sample (30.336 s) recording modelling active speech
    /// (~0.06 RMS in `[478_400, 480_000)`) bleeding across the 30 s boundary
    /// for 1,600 samples (~0.026 RMS in `[480_000, 481_600)`) into room tone
    /// (~0.003 RMS in `[481_600, 485_376)`).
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

    /// Synthetic recording modelling active speech followed by a decaying
    /// syllable tail whose first 100 ms (~0.026 RMS) and second 100 ms
    /// (~0.0111 RMS, reaching `SILENCE_RMS`) are both active, followed by
    /// quiet room tone (~0.004 RMS) after sample 3,200 of the phrase.
    fn two_window_bleed_recording() -> Vec<f32> {
        [
            tone(318_400, 0.06),
            tone(1_600, 0.06),
            tone(1_600, 0.026),
            tone(720, 0.016),
            tone(880, 0.004),
            tone(15_600, 0.004),
        ]
        .concat()
    }

    #[test]
    fn a_trailing_phrase_with_two_windows_of_boundary_bleed_is_dropped() {
        let samples = two_window_bleed_recording();
        let lead = p(" That is what I was thinking.", 0, 319_680);
        let start = 320_000;
        let end = samples.len();
        let prev = samples
            .get(start - SILENCE_WINDOW..start)
            .unwrap_or_default();
        assert!(
            !is_silent(prev),
            "immediately preceding 100 ms window is active"
        );
        let span = phrase_audio(&samples, &p(" Yeah.", start, end));
        assert!(
            !is_silent(span.get(..SILENCE_WINDOW).unwrap_or_default()),
            "first 100 ms window of the phrase reaches SILENCE_RMS"
        );
        assert!(
            !is_silent(span.get(SILENCE_WINDOW..PHANTOM_BLEED).unwrap_or_default()),
            "second 100 ms window of the phrase reaches SILENCE_RMS"
        );
        assert!(
            is_silent(span.get(PHANTOM_BLEED..).unwrap_or_default()),
            "every window after sample 3,200 is below SILENCE_RMS"
        );
        for tail_text in [
            " Yeah.",
            " Thank you.",
            " Okay.",
            " Arbitrary final words.",
            " Thank you. Okay.",
        ] {
            let tail = p(tail_text, start, end);
            assert_eq!(
                kept_text(&samples, &[lead.clone(), tail]),
                Some("That is what I was thinking.".to_string()),
                "{tail_text:?} with two windows of boundary bleed is dropped"
            );
        }
    }

    #[test]
    fn a_trailing_phantom_with_one_window_of_boundary_bleed_is_dropped() {
        let samples = boundary_bleed_recording();
        let lead = p(" What is the REST SDK for?", 0, 479_680);
        for tail_text in [
            " Thank you.",
            " Okay.",
            " OK.",
            " Yeah.",
            " Arbitrary words.",
            " Thank you. Okay.",
        ] {
            let tail = p(tail_text, 480_000, 484_480);
            assert!(
                !is_silent(phrase_audio(&samples, &tail)),
                "{tail_text:?}: full phrase span is not silent because of leading bleed"
            );
            assert_eq!(
                kept_text(&samples, &[lead.clone(), tail]),
                Some("What is the REST SDK for?".to_string()),
                "{tail_text:?} with boundary bleed is dropped"
            );
        }
    }

    #[test]
    fn boundary_bleed_requires_a_nonempty_silent_remainder() {
        // Active preceding window + voiced span shorter than PHANTOM_BLEED: retained.
        let shorter = [loud(SILENCE_WINDOW), loud(800)].concat();
        assert!(
            !phantom(&shorter, &p(" Yeah.", SILENCE_WINDOW, shorter.len())),
            "voiced span shorter than PHANTOM_BLEED has an empty remainder and is retained"
        );

        // Active preceding window + voiced span of exactly 3,200 samples: retained.
        let exact = [loud(SILENCE_WINDOW), loud(PHANTOM_BLEED)].concat();
        let exact_phrase = p(" Yeah.", SILENCE_WINDOW, exact.len());
        assert_eq!(
            phrase_audio(&exact, &exact_phrase).len(),
            3_200,
            "exact 3,200-sample span"
        );
        assert!(
            !phantom(&exact, &exact_phrase),
            "voiced span of 3,200 samples has an empty remainder and is retained"
        );

        // Same 3,200-sample audio, but phrase.end extends past samples.len():
        // clamping still yields a 3,200-sample span with an empty remainder.
        let past_end = p(" Yeah.", SILENCE_WINDOW, exact.len() + 3_200);
        assert_eq!(
            phrase_audio(&exact, &past_end).len(),
            3_200,
            "clamped span is 3,200 samples"
        );
        assert!(
            !phantom(&exact, &past_end),
            "clamped 3,200-sample voiced span has an empty remainder and is retained"
        );

        // Appending one quiet sample (3,201 samples) creates a nonempty silent remainder.
        let plus_one_zero = [loud(SILENCE_WINDOW), loud(PHANTOM_BLEED), vec![0.0]].concat();
        let plus_one_phrase = p(" Yeah.", SILENCE_WINDOW, plus_one_zero.len());
        assert_eq!(
            phrase_audio(&plus_one_zero, &plus_one_phrase).len(),
            3_201,
            "3,201-sample span"
        );
        assert!(
            phantom(&plus_one_zero, &plus_one_phrase),
            "appending one quiet sample makes the 3,200-sample voiced span a phantom"
        );

        let plus_one_hum = [
            loud(SILENCE_WINDOW),
            loud(PHANTOM_BLEED),
            vec![SILENCE_RMS * 0.99],
        ]
        .concat();
        assert!(
            phantom(
                &plus_one_hum,
                &p(" Hello.", SILENCE_WINDOW, plus_one_hum.len())
            ),
            "one below-threshold sample after 3,200 samples makes any text a phantom"
        );
    }

    #[test]
    fn partial_preceding_window_threshold_with_nonempty_remainder() {
        let at_level = [vec![SILENCE_RMS], loud(PHANTOM_BLEED), vec![0.0]].concat();
        let phrase = p(" Yeah.", 1, at_level.len());
        assert!(
            !is_silent(phrase_audio(&at_level, &phrase)),
            "phrase span is voiced"
        );
        assert!(
            phantom(&at_level, &phrase),
            "1-sample partial preceding window at SILENCE_RMS triggers bleed allowance"
        );

        let below_level = [vec![SILENCE_RMS * 0.99], loud(PHANTOM_BLEED), vec![0.0]].concat();
        assert!(
            !phantom(&below_level, &phrase),
            "1-sample partial preceding window below SILENCE_RMS does not trigger allowance"
        );

        // 400 samples at 0.015 have RMS 0.015 (>= 0.01) on their own length,
        // whereas dividing by SILENCE_WINDOW would give 0.0075 (< 0.01).
        let multi_partial = [tone(400, 0.015), loud(PHANTOM_BLEED), vec![0.0]].concat();
        assert!(
            phantom(&multi_partial, &p(" Hello.", 400, multi_partial.len())),
            "multi-sample partial preceding window uses its actual sample count"
        );

        let multi_below = [
            tone(400, SILENCE_RMS * 0.99),
            loud(PHANTOM_BLEED),
            vec![0.0],
        ]
        .concat();
        assert!(
            !phantom(&multi_below, &p(" Hello.", 400, multi_below.len())),
            "multi-sample partial preceding window below SILENCE_RMS does not trigger allowance"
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
        for text in [" Thank you.", " Okay.", " Yeah.", " Hello."] {
            assert!(
                !phantom(&samples, &p(text, start, end)),
                "{text:?}: loud audio earlier than the immediately preceding window does not qualify"
            );
        }

        // Exact threshold on the full immediately preceding window triggers bleed.
        let at_full = [
            vec![0.0; SILENCE_WINDOW],
            vec![SILENCE_RMS; SILENCE_WINDOW],
            loud(PHANTOM_BLEED),
            vec![0.0; 3_200],
        ]
        .concat();
        assert!(
            phantom(&at_full, &p(" Yeah.", start, at_full.len())),
            "full immediately preceding window at SILENCE_RMS triggers bleed allowance"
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
                &p(" Yeah.", SILENCE_WINDOW, all_quiet_before.len())
            ),
            "digital silence immediately before phrase does not trigger allowance"
        );
    }

    #[test]
    fn a_voiced_candidate_starting_at_sample_zero_is_retained() {
        let with_tail = [loud(PHANTOM_BLEED), vec![0.0; 3_200]].concat();
        for text in [" Thank you.", " Okay.", " Yeah.", " Hello."] {
            assert!(
                !phantom(&with_tail, &p(text, 0, with_tail.len())),
                "{text:?}: empty preceding window at sample zero never triggers bleed allowance"
            );
        }
        let shorter = loud(800);
        assert!(
            !phantom(&shorter, &p(" Yeah.", 0, shorter.len())),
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

        for text in [" Thank you.", " Yeah.", " Hello."] {
            let phrase = p(text, start, end);

            let mut at = base.clone();
            if let Some(last) = at.last_mut() {
                *last = SILENCE_RMS;
            }
            assert!(
                !phantom(&at, &phrase),
                "{text:?}: remainder partial window at SILENCE_RMS retains the candidate"
            );

            let mut below = base.clone();
            if let Some(last) = below.last_mut() {
                *last = SILENCE_RMS * 0.99;
            }
            assert!(
                phantom(&below, &phrase),
                "{text:?}: remainder partial window below SILENCE_RMS drops the candidate"
            );

            // Boundary right after PHANTOM_BLEED: 1 sample at SILENCE_RMS is retained.
            let at_edge = [loud(SILENCE_WINDOW), loud(PHANTOM_BLEED), vec![SILENCE_RMS]].concat();
            assert!(
                !phantom(&at_edge, &p(text, SILENCE_WINDOW, at_edge.len())),
                "{text:?}: single sample at SILENCE_RMS immediately after 3,200 samples is retained"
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
            vec![0.0; 16_000],
        ]
        .concat();
        let first = p(" Hello there.", 0, 319_680);
        let mid = p(" Yeah.", 320_000, 324_480);
        let voiced_last = p(" Next item.", 324_480, 340_480);
        assert!(
            phantom(&samples, &mid),
            "earlier phrase itself meets the bleed condition"
        );
        assert_eq!(
            kept_text(&samples, &[first.clone(), mid.clone(), voiced_last]),
            Some("Hello there. Yeah. Next item.".to_string()),
            "only the final phrase may be dropped"
        );

        let silent_last = p(" Right.", 340_480, samples.len());
        assert!(
            phantom(&samples, &silent_last),
            "final phrase also meets phantom"
        );
        assert_eq!(
            kept_text(&samples, &[first, mid, silent_last]),
            Some("Hello there. Yeah.".to_string()),
            "when both earlier bleed phrase and final phrase satisfy phantom, only the final phrase is dropped"
        );
    }

    #[test]
    fn kept_transcription_handles_untimed_directly_without_synthetic_spans() {
        let short = loud(16_000);
        let long = loud(SHORT_SEGMENT);
        assert_eq!(
            kept_transcription(&short, &Transcription::Untimed(String::new())),
            None,
            "empty untimed output is dropped"
        );
        assert_eq!(
            kept_transcription(&short, &Transcription::Untimed("   \t\n ".to_string())),
            None,
            "whitespace-only untimed output is dropped"
        );
        assert_eq!(
            kept_transcription(&short, &Transcription::Untimed("...".to_string())),
            None,
            "punctuation-only untimed output is dropped"
        );
        assert_eq!(
            kept_transcription(&short, &Transcription::Untimed(" Thank you. ".to_string())),
            None,
            "short untimed hallucination is dropped by keep"
        );
        assert_eq!(
            kept_transcription(&long, &Transcription::Untimed(" Thank you. ".to_string())),
            Some("Thank you.".to_string()),
            "long untimed text matching hallucination phrase is kept"
        );
        assert_eq!(
            kept_transcription(
                &short,
                &Transcription::Untimed("  Hello world.  ".to_string())
            ),
            Some("Hello world.".to_string()),
            "nonempty untimed text is trimmed and kept"
        );

        // Even over audio whose trailing region is silent, untimed output is
        // passed directly to keep without fabricating phrase spans.
        let silent_tail = audio_a();
        assert_eq!(
            kept_transcription(
                &silent_tail,
                &Transcription::Untimed("  Hello there. Okay. ".to_string()),
            ),
            Some("Hello there. Okay.".to_string()),
            "untimed output is never passed through phrase-local phantom gates"
        );
        // Even on completely silent samples, kept_transcription delegates
        // Untimed to keep(samples.len(), text) without fabricating a silent span.
        assert_eq!(
            kept_transcription(
                &vec![0.0; 16_000],
                &Transcription::Untimed("Hello.".to_string()),
            ),
            Some("Hello.".to_string()),
            "untimed does not fabricate a silent phrase span"
        );
    }

    #[test]
    fn kept_transcription_applies_phrase_local_gates_to_timed() {
        let silent_tail = audio_a();
        assert_eq!(
            kept_transcription(&silent_tail, &Transcription::Timed(Vec::new())),
            None,
            "empty timed phrases return None"
        );
        assert_eq!(
            kept_transcription(
                &silent_tail,
                &Transcription::Timed(vec![hello(), p(" Thank you.", 320_000, 352_000)]),
            ),
            Some("Hello there.".to_string()),
            "timed output drops a trailing phrase over silence"
        );

        let bleed = [
            tone(318_400, 0.06),
            tone(1_600, 0.06),
            tone(1_600, 0.026),
            tone(2_880, 0.003),
        ]
        .concat();
        assert_eq!(
            kept_transcription(
                &bleed,
                &Transcription::Timed(vec![
                    p(" Hello there.", 0, 319_680),
                    p(" Yeah.", 320_000, bleed.len()),
                ]),
            ),
            Some("Hello there.".to_string()),
            "timed output drops a trailing phrase matching boundary bleed"
        );
        assert_eq!(
            kept_transcription(
                &loud(16_000),
                &Transcription::Timed(vec![p(" Hello there.", 0, 16_000)]),
            ),
            Some("Hello there.".to_string()),
            "timed output keeps voiced phrases"
        );
    }
}
