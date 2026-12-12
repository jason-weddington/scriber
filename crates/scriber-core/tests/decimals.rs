//! Deterministic normalization of spoken decimals and dotted versions.

#[cfg(test)]
mod tests {
    use scriber_core::decimals::normalize;

    const WHOLE_FORMS: &[(&str, &str)] = &[
        ("ZERO point five", "0.5"),
        ("zero point one", "0.1"),
        ("one point two", "1.2"),
        ("two point three", "2.3"),
        ("three point four", "3.4"),
        ("four point five", "4.5"),
        ("five point six", "5.6"),
        ("six point seven", "6.7"),
        ("seven point eight", "7.8"),
        ("eight point nine", "8.9"),
        ("nine point zero", "9.0"),
        ("ten point one", "10.1"),
        ("eleven point two", "11.2"),
        ("twelve point three", "12.3"),
        ("thirteen point four", "13.4"),
        ("fourteen point five", "14.5"),
        ("fifteen point six", "15.6"),
        ("sixteen point seven", "16.7"),
        ("seventeen point eight", "17.8"),
        ("eighteen point nine", "18.9"),
        ("nineteen point zero", "19.0"),
        ("twenty point five", "20.5"),
        ("twenty one point two", "21.2"),
        ("twenty-five point one", "25.1"),
        ("thirty point four", "30.4"),
        ("forty-two point zero", "42.0"),
        ("fifty three point eight", "53.8"),
        ("sixty-four point five", "64.5"),
        ("seventy point one", "70.1"),
        ("eighty-nine point two", "89.2"),
        ("ninety-nine point nine", "99.9"),
        ("one hundred point five", "100.5"),
        ("one hundred five point two", "105.2"),
        ("one hundred and five point two", "105.2"),
        ("two hundred fifteen point one", "215.1"),
        ("two hundred and fifteen point one", "215.1"),
        ("three hundred twenty point four", "320.4"),
        ("four hundred and fifty-six point seven", "456.7"),
        ("nine hundred ninety nine point one", "999.1"),
        ("nine hundred and ninety-nine point one", "999.1"),
        ("002 point 05", "002.05"),
        ("0 point 5", "0.5"),
        ("1000 point 5", "1000.5"),
    ];

    const FRAC_SINGLE_DIGITS: &[(&str, &str)] = &[
        ("two point oh 5 zero", "2.050"),
        ("three point one four one five nine", "3.14159"),
        ("one point oh", "1.0"),
        ("one point 0 1 2 3 4 5 6 7 8 9", "1.0123456789"),
        (
            "one point zero oh one two three four five six seven eight nine",
            "1.00123456789",
        ),
        ("two point 1 2 3", "2.123"),
        ("two point 5 0", "2.50"),
        ("two point  one\ttwo", "2.12"),
    ];

    const FRAC_MULTI_DIGIT: &[(&str, &str)] = &[
        ("two point 05", "2.05"),
        ("two point 12345", "2.12345"),
        ("two point ten", "2.10"),
        ("two point eleven", "2.11"),
        ("two point twelve", "2.12"),
        ("two point thirteen", "2.13"),
        ("two point fourteen", "2.14"),
        ("two point fifteen", "2.15"),
        ("two point sixteen", "2.16"),
        ("two point seventeen", "2.17"),
        ("two point eighteen", "2.18"),
        ("two point nineteen", "2.19"),
        ("zero point twenty", "0.20"),
        ("two point twenty five", "2.25"),
        ("zero point seventy-five", "0.75"),
        ("one point thirty-two", "1.32"),
        ("one point forty three", "1.43"),
        ("one point fifty-four", "1.54"),
        ("one point sixty five", "1.65"),
        ("one point eighty-six", "1.86"),
        ("one point ninety-nine", "1.99"),
    ];

    const FRAC_STOPPING: &[(&str, &str)] = &[
        ("two point five twenty", "2.5 twenty"),
        ("zero point five 2026", "0.5 2026"),
        ("two point five eleven", "2.5 eleven"),
        ("two point five 05", "2.5 05"),
        ("two point 05 five", "2.05 five"),
        ("two point eleven five", "2.11 five"),
        ("two point twenty five three", "2.25 three"),
        ("two point twenty zero", "2.20 zero"),
        ("two point twenty 5", "2.20 5"),
        ("two point five ", "2.5 "),
    ];

    const POINT_CHAINS: &[(&str, &str)] = &[
        ("zero point twenty point zero", "0.20.0"),
        ("three POINT twelve point one", "3.12.1"),
        ("one point two point", "1.2 point"),
        ("one point two point ", "1.2 point "),
        ("one point two point bar", "1.2 point bar"),
        ("one point two point three point four", "1.2.3.4"),
        ("two point oh five point one", "2.05.1"),
        ("two point twenty five point one", "2.25.1"),
    ];

    const SEPARATORS_AND_PROSE: &[(&str, &str)] = &[
        ("one\tpoint  two", "1.2"),
        (
            "Use (two point five), $2 point 5 or two point five% on two point one one terabytes.",
            "Use (2.5), $2.5 or 2.5% on 2.11 terabytes.",
        ),
        ("two point five.", "2.5."),
        ("two point five. Next", "2.5. Next"),
        ("two point five. Two point six.", "2.5. 2.6."),
        ("at one point, two point five", "at one point, 2.5"),
        ("café two point five café", "café 2.5 café"),
        ("“two point five”", "“2.5”"),
        ("one point one hundredth", "1.1 hundredth"),
        ("one point one hundred-dollar", "1.1 hundred-dollar"),
        ("one point one hundred_x", "1.1 hundred_x"),
        ("one point one hundred.5", "1.1 hundred.5"),
        ("one point one\nhundred", "1.1\nhundred"),
        ("one point one, hundred", "1.1, hundred"),
        ("one point one   ", "1.1   "),
        (
            "one hundred and two hundred point five",
            "one hundred and 200.5",
        ),
        ("one hundred and zero point five", "one hundred and 0.5"),
        ("one hundred zero point five", "one hundred 0.5"),
        ("one two point three", "one 2.3"),
        ("minus two point five", "minus 2.5"),
        ("negative two point five", "negative 2.5"),
        ("two point five\npoint six", "2.5\npoint six"),
        ("two point twenty\nfive", "2.20\nfive"),
    ];

    const UNCHANGED: &[&str] = &[
        "",
        "oh point one",
        "point one",
        "two points five",
        "at one point, two people",
        "one\npoint two",
        "one point\ntwo",
        "one\r\npoint two",
        "v2 point 5",
        "foo_2 point 5",
        "-2 point 5",
        "1.2 point 5",
        ".2 point 5",
        "two point 5.1",
        "two point 5._a",
        "two point 5.-a",
        "two point twenty five-inch",
        "two point twenty-five-inch",
        "two point twenty-inch",
        "two point twenty-",
        "two point five-inch",
        "two point five_x",
        "two point fiver",
        "étwo point five",
        "two point fiveé",
        "two point 5a",
        "one point two point five-inch",
        "one point one hundred",
        "at one point one hundreds",
        "one point one HUNDRED",
        "one point one hundred.",
        "one point two point three hundred",
        "twenty five",
        "one hundred",
        "one hundred and",
        "one hundred and ",
        "one hundred and point five",
        "two hundred-five point one",
        "zero hundred point five",
        "2 hundred point 5",
        "two point",
        "two point ",
        "two point -5",
        "two point hundred",
        "two-point five",
        "two point-five",
        "two_point five",
        "two point_five",
    ];

    #[test]
    fn whole_word_and_ascii_forms() {
        for &(input, want) in WHOLE_FORMS {
            assert_eq!(normalize(input), want, "{input:?}");
        }
    }

    #[test]
    fn fractional_single_digits_and_oh() {
        for &(input, want) in FRAC_SINGLE_DIGITS {
            assert_eq!(normalize(input), want, "{input:?}");
        }
    }

    #[test]
    fn fractional_multi_digit_branch() {
        for &(input, want) in FRAC_MULTI_DIGIT {
            assert_eq!(normalize(input), want, "{input:?}");
        }
    }

    #[test]
    fn fractional_stopping_rule() {
        for &(input, want) in FRAC_STOPPING {
            assert_eq!(normalize(input), want, "{input:?}");
        }
    }

    #[test]
    fn point_chain_scanning() {
        for &(input, want) in POINT_CHAINS {
            assert_eq!(normalize(input), want, "{input:?}");
        }
    }

    #[test]
    fn separators_prose_and_hundred_boundary() {
        for &(input, want) in SEPARATORS_AND_PROSE {
            assert_eq!(normalize(input), want, "{input:?}");
        }
    }

    #[test]
    fn guards_attachments_and_non_matches_stay_unchanged() {
        for &input in UNCHANGED {
            assert_eq!(normalize(input), input, "{input:?}");
        }
    }

    #[test]
    fn normalizing_twice_changes_nothing() {
        let all = WHOLE_FORMS
            .iter()
            .chain(FRAC_SINGLE_DIGITS)
            .chain(FRAC_MULTI_DIGIT)
            .chain(FRAC_STOPPING)
            .chain(POINT_CHAINS)
            .chain(SEPARATORS_AND_PROSE)
            .map(|&(input, _)| input)
            .chain(UNCHANGED.iter().copied());
        for input in all {
            let once = normalize(input);
            assert_eq!(normalize(&once), once, "{input:?}");
        }
    }
}
