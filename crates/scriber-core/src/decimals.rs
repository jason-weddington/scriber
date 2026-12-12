//! Deterministic normalization of spoken decimals and dotted versions.
//!
//! A pure, dependency-free scanner over Unicode scalar values that converts
//! spoken decimal phrases (such as `"two point one one terabytes"` →
//! `"2.11 terabytes"`) and dotted version chains (such as
//! `"zero point twenty point zero"` → `"0.20.0"`) while preserving
//! surrounding prose, whitespace and punctuation verbatim.

/// English unit words `one` through `nine`.
const UNITS: [(&str, u16); 9] = [
    ("one", 1),
    ("two", 2),
    ("three", 3),
    ("four", 4),
    ("five", 5),
    ("six", 6),
    ("seven", 7),
    ("eight", 8),
    ("nine", 9),
];

/// English teen words `ten` through `nineteen`.
const TEENS: [(&str, u16); 10] = [
    ("ten", 10),
    ("eleven", 11),
    ("twelve", 12),
    ("thirteen", 13),
    ("fourteen", 14),
    ("fifteen", 15),
    ("sixteen", 16),
    ("seventeen", 17),
    ("eighteen", 18),
    ("nineteen", 19),
];

/// English tens words `twenty` through `ninety`.
const TENS: [(&str, u16); 8] = [
    ("twenty", 20),
    ("thirty", 30),
    ("forty", 40),
    ("fifty", 50),
    ("sixty", 60),
    ("seventy", 70),
    ("eighty", 80),
    ("ninety", 90),
];

/// Normalizes spoken decimals and dotted version numbers in `text`.
///
/// Matches a whole part (an ASCII digit run or English `zero` through
/// `nine hundred [and] ninety-nine`, excluding whole `oh`) followed by one or
/// more horizontal-space-separated `point <fractional>` segments. Each
/// fractional segment accepts either a horizontal-space-separated sequence of
/// single digits (`0`–`9`, `zero`, `oh`, `one`–`nine`) or a single
/// multi-digit ASCII run, teen (`ten`–`nineteen`) or tens expression
/// (`twenty`–`ninety` with an optional space- or hyphen-separated unit
/// `one`–`nine`).
///
/// Whole candidate spans are parsed before rewriting, case-insensitively, and
/// must not attach to a Unicode alphanumeric, `_`, `-` or leading `.` on the
/// left, nor to a Unicode alphanumeric, `_`, `-` or `.` followed by one on
/// the right. Candidates followed by a horizontal-space-separated,
/// word-bounded `hundred` or `hundreds` are left unchanged. All other text is
/// preserved verbatim.
#[must_use]
pub fn normalize(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut skip_to = 0;
    for (i, &c) in chars.iter().enumerate() {
        if i < skip_to {
            continue;
        }
        if let Some((end, replacement)) = parse_at(&chars, i) {
            out.push_str(&replacement);
            skip_to = end;
        } else {
            out.push(c);
        }
    }
    out
}

fn is_hsep(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn is_join_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
}

fn boundary_before(chars: &[char], pos: usize) -> bool {
    pos.checked_sub(1)
        .and_then(|p| chars.get(p))
        .is_none_or(|&c| !is_join_char(c) && c != '.')
}

fn boundary_after(chars: &[char], pos: usize) -> bool {
    match chars.get(pos) {
        None => true,
        Some(&'.') => chars
            .get(pos.saturating_add(1))
            .is_none_or(|&next| !is_join_char(next)),
        Some(&c) => !is_join_char(c),
    }
}

fn skip_hsep(chars: &[char], pos: usize) -> usize {
    let count = chars
        .get(pos..)
        .map_or(0, |rest| rest.iter().take_while(|&&c| is_hsep(c)).count());
    pos.saturating_add(count)
}

fn scan_token(chars: &[char], pos: usize) -> Option<(usize, String)> {
    let rest = chars.get(pos..)?;
    let count = rest.iter().take_while(|c| c.is_alphanumeric()).count();
    if count == 0 {
        return None;
    }
    let token: String = rest
        .iter()
        .take(count)
        .map(char::to_ascii_lowercase)
        .collect();
    Some((pos.saturating_add(count), token))
}

fn lookup(table: &[(&str, u16)], word: &str) -> Option<u16> {
    table
        .iter()
        .find_map(|&(name, value)| (name == word).then_some(value))
}

fn frac_single_digit(token: &str) -> Option<char> {
    match token {
        "zero" | "oh" | "0" => Some('0'),
        "one" | "1" => Some('1'),
        "two" | "2" => Some('2'),
        "three" | "3" => Some('3'),
        "four" | "4" => Some('4'),
        "five" | "5" => Some('5'),
        "six" | "6" => Some('6'),
        "seven" | "7" => Some('7'),
        "eight" | "8" => Some('8'),
        "nine" | "9" => Some('9'),
        _ => None,
    }
}

fn parse_tens_tail(chars: &[char], pos: usize, tens: u16) -> (usize, u16) {
    let after_sep = if chars.get(pos) == Some(&'-') {
        pos.saturating_add(1)
    } else {
        skip_hsep(chars, pos)
    };
    if let Some((unit_end, unit_tok)) = scan_token(chars, after_sep)
        && let Some(unit) = lookup(&UNITS, &unit_tok)
    {
        return (unit_end, tens.saturating_add(unit));
    }
    (pos, tens)
}

fn parse_teens_or_tens(chars: &[char], end: usize, tok: &str) -> Option<(usize, u16)> {
    if let Some(teen) = lookup(&TEENS, tok) {
        return Some((end, teen));
    }
    let tens = lookup(&TENS, tok)?;
    Some(parse_tens_tail(chars, end, tens))
}

fn parse_1_to_99(chars: &[char], pos: usize) -> Option<(usize, u16)> {
    let (end, tok) = scan_token(chars, pos)?;
    if let Some(unit) = lookup(&UNITS, &tok) {
        return Some((end, unit));
    }
    parse_teens_or_tens(chars, end, &tok)
}

fn parse_whole(chars: &[char], pos: usize) -> Option<(usize, String)> {
    let (end, tok) = scan_token(chars, pos)?;
    if tok.chars().all(|c| c.is_ascii_digit()) {
        return Some((end, tok));
    }
    if tok == "zero" {
        return Some((end, "0".to_string()));
    }
    if let Some(unit) = lookup(&UNITS, &tok) {
        if let Some((hundred_end, word)) = scan_token(chars, skip_hsep(chars, end))
            && word == "hundred"
        {
            let base = unit.saturating_mul(100);
            let after_hundred = skip_hsep(chars, hundred_end);
            let rem_start = match scan_token(chars, after_hundred) {
                Some((and_end, ref w)) if w == "and" => skip_hsep(chars, and_end),
                _ => after_hundred,
            };
            if let Some((rem_end, rem)) = parse_1_to_99(chars, rem_start) {
                return Some((rem_end, base.saturating_add(rem).to_string()));
            }
            return Some((hundred_end, base.to_string()));
        }
        return Some((end, unit.to_string()));
    }
    let (val_end, value) = parse_teens_or_tens(chars, end, &tok)?;
    Some((val_end, value.to_string()))
}

fn parse_frac(chars: &[char], pos: usize) -> Option<(usize, String)> {
    let (end, tok) = scan_token(chars, pos)?;
    if let Some(first) = frac_single_digit(&tok) {
        let mut out = String::new();
        out.push(first);
        let mut cur = end;
        for _ in end..chars.len() {
            let Some((next_end, next_tok)) = scan_token(chars, skip_hsep(chars, cur)) else {
                break;
            };
            let Some(digit) = frac_single_digit(&next_tok) else {
                break;
            };
            out.push(digit);
            cur = next_end;
        }
        return Some((cur, out));
    }
    if tok.chars().all(|c| c.is_ascii_digit()) {
        return Some((end, tok));
    }
    let (val_end, value) = parse_teens_or_tens(chars, end, &tok)?;
    Some((val_end, value.to_string()))
}

fn parse_point_frac(chars: &[char], pos: usize) -> Option<(usize, String)> {
    let (point_end, word) = scan_token(chars, skip_hsep(chars, pos))?;
    if word != "point" {
        return None;
    }
    parse_frac(chars, skip_hsep(chars, point_end))
}

fn followed_by_hundred(chars: &[char], pos: usize) -> bool {
    let Some((word_end, word)) = scan_token(chars, skip_hsep(chars, pos)) else {
        return false;
    };
    matches!(word.as_str(), "hundred" | "hundreds") && boundary_after(chars, word_end)
}

fn parse_at(chars: &[char], start: usize) -> Option<(usize, String)> {
    if !boundary_before(chars, start) {
        return None;
    }
    let (whole_end, mut out) = parse_whole(chars, start)?;
    let (first_end, first_frac) = parse_point_frac(chars, whole_end)?;
    out.push('.');
    out.push_str(&first_frac);
    let mut end = first_end;
    for _ in first_end..chars.len() {
        let Some((next_end, next_frac)) = parse_point_frac(chars, end) else {
            break;
        };
        out.push('.');
        out.push_str(&next_frac);
        end = next_end;
    }
    if !boundary_after(chars, end) || followed_by_hundred(chars, end) {
        return None;
    }
    Some((end, out))
}
