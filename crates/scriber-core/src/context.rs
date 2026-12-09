//! What the embedder's conversation contributes to the cleanup glossary: the
//! jargon in the turns it supplies, extracted without a model and without
//! I/O. This module is pure: it sees only strings and an optional word list.
//!
//! Every turn is split on whitespace and again on backticks. Leading prose
//! wrappers (`(`, `[`, `{`, `<`, quotes) and trailing wrappers or sentence
//! punctuation (`.`, `,`, `;`, `:`, `!`, `?`, closing brackets and quotes) are
//! trimmed first; a piece that still starts with `~` is dropped (a home path).
//! Before generic edge trimming strips symbol prefixes, six standalone
//! symbol-prefixed developer token shapes are recognized verbatim regardless
//! of whether a word list is attached or knows their body:
//!
//! - CIDR prefix lengths `/0`..=`/128` (no leading zero past one digit, e.g. `/56`),
//! - single-segment slash commands or routes (`/model`, `/grill-me`),
//! - long CLI flags (`--release`, `--no-verify`),
//! - dotfiles and extensions (`.env`, `.toml`, `.env.local`),
//! - shell/environment variables (`$HOME`, `$XDG_CONFIG_HOME`), and
//! - leading `@mentions` (`@vortac-lead`, `@tightbeam`).
//!
//! Every other piece is trimmed of anything that is not alphanumeric at its
//! edges and dropped when it holds a `/`, starts with `www.`, holds a
//! backslash, or is nothing but digits and `.` `,` `:` `-`. Both symbol and
//! ordinary tokens share the size and hash limits: dropped when shorter than
//! 40 characters with a run of eight or more hex-looking characters, or longer
//! than 40 characters (so a token of exactly 40 is kept).
//!
//! A surviving ordinary token is kept when a lowercase letter is followed by
//! an uppercase one (camel-case names like `StreamRecorder`), when it mixes an
//! ASCII digit with a letter (`qwen3.8`), when an inner `-`, `_` or `.` has an
//! alphanumeric on each side (`scriber-core`), when it is a two to six letter
//! ASCII acronym (`GTD`), or when a word list is attached, it is at least
//! three letters, and the list does not know it as an ordinary word
//! (`yukara`). The last rule is off when no word list is attached, because
//! nothing can then tell jargon from an ordinary word.
//!
//! Kept ordinary and symbol tokens share one table: deduped by their lowercase
//! spelling (the first spelling is kept and every occurrence counts), ordered
//! by count, then by the last turn that held them, then by where they first
//! appeared, and cut to `max`. [`spoken_forms`] yields the deterministic
//! spoken aliases of any canonical symbol token for cleanup hinting and
//! safeguards.

use std::collections::HashMap;

/// The most context terms appended to one cleanup request's glossary.
pub const MAX_TERMS: usize = 30;

/// The longest token kept at all: a longer one is an id, a hash or a path.
const MAX_TOKEN_CHARS: usize = 40;

/// The shortest run of hex-looking characters that marks a token as an id or
/// a hash rather than a term.
const HEX_RUN_CHARS: usize = 8;

/// One of the six recognized symbol-prefixed developer token shapes, paired
/// with the body after its prefix.
enum Symbol<'a> {
    /// IPv4/IPv6 CIDR prefix length (`/0`..=`/128`), e.g. `/56`.
    Cidr(&'a str),
    /// Single-segment slash command or route, e.g. `/model`, `/grill-me`.
    Slash(&'a str),
    /// Long CLI flag, e.g. `--release`, `--no-verify`.
    Flag(&'a str),
    /// Dotfile or extension, e.g. `.env`, `.toml`, `.env.local`.
    Dot(&'a str),
    /// Shell or environment variable, e.g. `$HOME`, `$XDG_CONFIG_HOME`.
    Var(&'a str),
    /// Leading handle mention, e.g. `@vortac-lead`, `@tightbeam`.
    Mention(&'a str),
}

/// One kept token as it is accumulated: its first spelling, how often it was
/// seen, and where it was first and last seen.
struct Seen {
    /// The spelling of the first occurrence.
    spelling: String,
    /// Every occurrence, in any turn.
    count: usize,
    /// The index of the last turn holding it.
    last_turn: usize,
    /// The index of the turn of the first occurrence.
    first_turn: usize,
    /// The position in that turn of the first occurrence.
    first_at: usize,
}

/// Trims leading prose wrappers and trailing wrappers or sentence punctuation
/// without stripping symbol prefixes (`/`, `--`, `.`, `$`, `@`) or `~`.
pub(crate) fn trim_symbol_wrappers(piece: &str) -> &str {
    piece
        .trim_start_matches(|c: char| {
            matches!(
                c,
                '(' | '[' | '{' | '<' | '"' | '\'' | '\u{201c}' | '\u{2018}'
            )
        })
        .trim_end_matches(|c: char| {
            matches!(
                c,
                ')' | ']'
                    | '}'
                    | '>'
                    | '"'
                    | '\''
                    | '\u{201d}'
                    | '\u{2019}'
                    | '.'
                    | ','
                    | ';'
                    | ':'
                    | '!'
                    | '?'
            )
        })
}

/// Whether `body` is a valid CIDR prefix length: ASCII digits representing
/// `0..=128` with no leading zero when longer than one digit.
fn valid_cidr(body: &str) -> bool {
    body.bytes().all(|b| b.is_ascii_digit())
        && (body.len() == 1 || !body.starts_with('0'))
        && body.parse::<u8>().is_ok_and(|n| n <= 128)
}

/// Whether `body` is a valid ASCII symbol body: at least two characters,
/// starting with an ASCII letter, ending with an ASCII alphanumeric, using
/// only ASCII alphanumerics and `separators` with no adjacent separators.
fn valid_symbol_body(body: &str, separators: &[u8]) -> bool {
    let bytes = body.as_bytes();
    if bytes.len() < 2 || !bytes.first().is_some_and(u8::is_ascii_alphabetic) {
        return false;
    }
    let mut prev_sep = false;
    for &b in bytes {
        if b.is_ascii_alphanumeric() {
            prev_sep = false;
        } else if separators.contains(&b) && !prev_sep {
            prev_sep = true;
        } else {
            return false;
        }
    }
    !prev_sep
}

/// Parses `term` into one of the six canonical symbol-prefixed shapes.
fn parse_symbol(term: &str) -> Option<Symbol<'_>> {
    if let Some(body) = term.strip_prefix('/') {
        if valid_cidr(body) {
            return Some(Symbol::Cidr(body));
        }
        if valid_symbol_body(body, b"-_") {
            return Some(Symbol::Slash(body));
        }
    } else if let Some(body) = term.strip_prefix("--") {
        if valid_symbol_body(body, b"-_") {
            return Some(Symbol::Flag(body));
        }
    } else if let Some(body) = term.strip_prefix('.') {
        if valid_symbol_body(body, b".-_") {
            return Some(Symbol::Dot(body));
        }
    } else if let Some(body) = term.strip_prefix('$') {
        if valid_symbol_body(body, b"_") {
            return Some(Symbol::Var(body));
        }
    } else if let Some(body) = term.strip_prefix('@')
        && valid_symbol_body(body, b"-_")
    {
        return Some(Symbol::Mention(body));
    }
    None
}

/// Whether `term` is one of the six canonical symbol-prefixed token shapes.
pub(crate) fn is_symbol_term(term: &str) -> bool {
    parse_symbol(term).is_some()
}

/// Lowercases `body` and splits `-` and `_` into single spaces.
fn spoken_body(body: &str) -> String {
    body.split(['-', '_'])
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Lowercases dotfile `body`, speaking inner `.` as `" dot "` and `-`/`_` as
/// spaces.
fn spoken_dot_body(body: &str) -> String {
    body.split('.')
        .map(spoken_body)
        .collect::<Vec<_>>()
        .join(" dot ")
}

/// The deterministic spoken aliases for a canonical symbol-prefixed developer
/// token in display order:
///
/// - CIDR (`/56`) and single-segment slash commands/routes (`/model`):
///   `"slash ..."` then `"forward slash ..."`,
/// - long CLI flags (`--release`): `"dash dash ..."` then `"double dash ..."`,
/// - dotfiles and extensions (`.env`, `.env.local`): `"dot ..."` (with inner
///   `.` spoken as `" dot "`),
/// - shell/environment variables (`$HOME`): `"dollar ..."` then
///   `"dollar sign ..."`,
/// - leading `@mentions` (`@vortac-lead`): `"at ..."`.
///
/// Returns an empty vector for any unrecognized spelling.
#[must_use]
pub fn spoken_forms(term: &str) -> Vec<String> {
    let Some(symbol) = parse_symbol(term) else {
        return Vec::new();
    };
    match symbol {
        Symbol::Cidr(body) | Symbol::Slash(body) => {
            let spoken = spoken_body(body);
            vec![format!("slash {spoken}"), format!("forward slash {spoken}")]
        }
        Symbol::Flag(body) => {
            let spoken = spoken_body(body);
            vec![
                format!("dash dash {spoken}"),
                format!("double dash {spoken}"),
            ]
        }
        Symbol::Dot(body) => vec![format!("dot {}", spoken_dot_body(body))],
        Symbol::Var(body) => {
            let spoken = spoken_body(body);
            vec![format!("dollar {spoken}"), format!("dollar sign {spoken}")]
        }
        Symbol::Mention(body) => vec![format!("at {}", spoken_body(body))],
    }
}

/// The terms the turns contribute to the cleanup glossary, at most `max` of
/// them: the jargon of an embedder's conversation, in the order worth
/// glossing. `is_word` is the attached word list, or `None` when there is
/// none, which disables the rule that keeps an ordinary word the list does not
/// know.
#[must_use]
pub fn terms(turns: &[String], is_word: Option<&dyn Fn(&str) -> bool>, max: usize) -> Vec<String> {
    let mut seen: Vec<Seen> = Vec::new();
    let mut known: HashMap<String, usize> = HashMap::new();
    for (turn, text) in turns.iter().enumerate() {
        let mut at: usize = 0;
        for word in text.split(char::is_whitespace) {
            for piece in word.split('`') {
                let wrapped = trim_symbol_wrappers(piece);
                if wrapped.starts_with('~') {
                    continue;
                }
                let token = if is_symbol_term(wrapped) {
                    if exceeds_size_or_hex(wrapped) {
                        continue;
                    }
                    wrapped
                } else {
                    let token = piece.trim_matches(|c: char| !c.is_alphanumeric());
                    if token.is_empty() || discarded(token) || !kept(token, is_word) {
                        continue;
                    }
                    token
                };
                let key = token.to_lowercase();
                if let Some(&index) = known.get(&key) {
                    if let Some(entry) = seen.get_mut(index) {
                        entry.count = entry.count.saturating_add(1);
                        entry.last_turn = turn;
                    }
                } else {
                    let _known = known.insert(key, seen.len());
                    seen.push(Seen {
                        spelling: token.to_string(),
                        count: 1,
                        last_turn: turn,
                        first_turn: turn,
                        first_at: at,
                    });
                }
                at = at.saturating_add(1);
            }
        }
    }
    seen.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| b.last_turn.cmp(&a.last_turn))
            .then_with(|| a.first_turn.cmp(&b.first_turn))
            .then_with(|| a.first_at.cmp(&b.first_at))
    });
    let mut terms: Vec<String> = seen.into_iter().map(|s| s.spelling).collect();
    terms.truncate(max);
    terms
}

/// Bounded excerpt of recent conversation turns for typed speech hints: trims
/// and skips blank turns, joins them with `\n` in chronological order, takes
/// the newest suffix of at most `max_chars` Unicode scalar values, trims the
/// resulting outer whitespace, and returns `None` if empty.
#[must_use]
pub fn excerpt(turns: &[String], max_chars: usize) -> Option<String> {
    let joined = turns
        .iter()
        .map(|turn| turn.trim())
        .filter(|turn| !turn.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let skip = joined.chars().count().saturating_sub(max_chars);
    let tail: String = joined.chars().skip(skip).collect();
    let trimmed = tail.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Whether `token` is dropped whatever its shape: a path, a host, a Windows
/// path, a number, an id or hash, or something too long to be a term.
fn discarded(token: &str) -> bool {
    if token.contains('/') || token.starts_with("www.") || token.contains('\\') {
        return true;
    }
    if token
        .chars()
        .all(|c: char| c.is_ascii_digit() || matches!(c, '.' | ',' | ':' | '-'))
    {
        return true;
    }
    exceeds_size_or_hex(token)
}

/// Whether `token` exceeds the maximum length or holds an id/hash-like hex run.
fn exceeds_size_or_hex(token: &str) -> bool {
    let chars: Vec<char> = token.chars().collect();
    (chars.len() < MAX_TOKEN_CHARS && longest_hex_run(&chars) >= HEX_RUN_CHARS)
        || chars.len() > MAX_TOKEN_CHARS
}

/// The length of the longest maximal run of `[0-9a-fA-F]` characters.
fn longest_hex_run(chars: &[char]) -> usize {
    let mut longest: usize = 0;
    let mut run: usize = 0;
    for c in chars {
        if c.is_ascii_hexdigit() {
            run = run.saturating_add(1);
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    longest
}

/// Whether `token`, which survived every discard rule, has the shape of a
/// term: an inner camel case, a digit with a letter, an inner separator
/// between alphanumerics, a short acronym, or a word the attached list does
/// not know.
fn kept(token: &str, is_word: Option<&dyn Fn(&str) -> bool>) -> bool {
    let chars: Vec<char> = token.chars().collect();
    let camel = chars
        .iter()
        .zip(chars.iter().skip(1))
        .any(|(lower, upper)| lower.is_lowercase() && upper.is_uppercase());
    if camel {
        return true;
    }
    if token.chars().any(|c: char| c.is_ascii_digit())
        && token.chars().any(|c: char| c.is_alphabetic())
    {
        return true;
    }
    let separated = chars.windows(3).any(|window| {
        window
            .get(1)
            .is_some_and(|c: &char| matches!(c, '-' | '_' | '.'))
            && window.first().is_some_and(|c: &char| c.is_alphanumeric())
            && window.get(2).is_some_and(|c: &char| c.is_alphanumeric())
    });
    if separated {
        return true;
    }
    if (2..=6).contains(&chars.len()) && chars.iter().all(|c: &char| c.is_ascii_uppercase()) {
        return true;
    }
    let alphabetic = chars.len() >= 3 && chars.iter().all(|c: &char| c.is_alphabetic());
    if alphabetic
        && let Some(is_word) = is_word
        && !is_word(&token.to_lowercase())
    {
        return true;
    }
    false
}
