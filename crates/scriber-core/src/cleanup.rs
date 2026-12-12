//! The optional cleanup pass over a finished transcript: a local language
//! model fixes words Whisper misheard that should be glossary terms,
//! repairs the speaker's spoken self-corrections into what they meant,
//! writes a.m./p.m. clock times with a colon (9:43 a.m.), and formats
//! dictated email addresses (`jane.doe@example.com`), and nothing else.
//!
//! [`PROMPT`] is the system prompt and [`request`] the user message; the
//! model's answer is a [`Reply`] with a corrected transcript, the changes it
//! made and the words the speaker spelled out. [`filter`] reverts bogus
//! replacements, [`accept_reply`] keeps the reply only when [`accept`] finds
//! its transcript close enough, and [`learned_terms`] picks the new words
//! worth learning; otherwise the raw transcript is used. This module is pure:
//! the call itself goes through [`crate::ports::Cleaner`].

use std::collections::BTreeSet;

use crate::app_terms::AppTerm;
use crate::ports::Lexicon;

use serde::{Deserialize, Serialize};

/// The most glossary terms sent with a request.
pub const MAX_TERMS: usize = 200;

/// The shortest transcript, in tokens, whose reply must keep at least a
/// third of its tokens.
pub const MIN_WORDS_FOR_RATIO: usize = 20;

/// The most new words any reply may add, however short the transcript.
pub const NEW_WORDS_MIN: usize = 3;

/// One more new word is allowed for every this many transcript words.
pub const NEW_WORDS_PER: usize = 20;

/// The outcome label when no cleanup ran.
pub const OFF: &str = "off";

/// The outcome label when an accepted reply changed the transcript.
pub const CLEANED: &str = "cleaned";

/// The outcome label when an accepted reply was the transcript unchanged.
pub const UNCHANGED: &str = "unchanged";

/// The outcome label when the model could not be asked or failed.
pub const FAILED: &str = "failed";

/// One change the cleanup model made: `from` as the transcript had it,
/// `to` as it should read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replacement {
    /// The word or phrase as the transcript has it.
    pub from: String,
    /// The word or phrase to use instead.
    pub to: String,
}

/// The cleanup model's structured answer: the changes it made, the words the
/// speaker spelled out, and the corrected transcript.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Reply {
    /// Every change the model made.
    #[serde(default)]
    pub replacements: Vec<Replacement>,
    /// Every new word or proper name the speaker spelled out.
    #[serde(default)]
    pub learned: Vec<String>,
    /// The corrected transcript.
    pub transcript: String,
}

impl Reply {
    /// A reply carrying `transcript` with no replacements and nothing
    /// learned.
    #[must_use]
    pub fn new(transcript: impl Into<String>) -> Self {
        Self {
            replacements: Vec::new(),
            learned: Vec::new(),
            transcript: transcript.into(),
        }
    }
}

/// The cleanup model's system prompt.
pub const PROMPT: &str = concat!(
    "You correct a dictated transcript. Make only five kinds of change.",
    " ",
    "First, where a word or phrase was misheard and sounds closely like one of the glossary terms (and fits the sentence), replace it with that term spelled exactly as in the glossary; never replace an unrelated name or foreign word just because it starts with a similar sound.",
    " ",
    "A glossary line of the form \"TERM (spoken: WORDS)\" means the speaker says WORDS aloud for TERM (multiple alternatives are separated by \" or \"), so where the transcript has any of those spoken forms, or something that sounds closely like them, write TERM spelled exactly as it appears before the parenthesis; never write \"(spoken:\" or the parenthesis in the transcript.",
    " ",
    "Second, where the speaker explicitly spells out a word or name inside the transcript (for example, \"X is spelled A-B-C\"), use that spelling in normal title case (not all-caps unless it is an acronym) everywhere that word or name appears in the transcript (fixing any phonetic mishearing, including when joined to another word), while keeping the speaker's spelling sentence intact unless they were correcting a false start.",
    " ",
    "Third, where the speaker corrected themselves while speaking (a false start, a repeated phrase, or words such as \"I mean\" or \"what I actually meant was\"), work out what they were trying to say. If their final restatement says it cleanly, keep that restatement exactly as spoken. If it does not, write what they were trying to say in words that match the rest of the transcript, its vocabulary and its tone, adding as few words they did not say as you can. Either way, delete the abandoned words.",
    " ",
    "Fourth, where a clock time followed by a.m. or p.m. has a dot between the hour and the minutes, change the dot to a colon: 9.43 a.m. becomes 9:43 a.m. Leave every other number unchanged, including version numbers and decimals.",
    " ",
    "Fifth, where the speaker dictates an email address, write it in standard lowercase local@domain form with no spaces: \"jane.doe at example.com\" becomes \"jane.doe@example.com\", \"jane dot doe at example dot com\" becomes \"jane.doe@example.com\", \"alex underscore smith at company dot org\" becomes \"alex_smith@company.org\", and \"sam plus billing at acme dot io\" becomes \"sam+billing@acme.io\". Keep surrounding sentence punctuation, and leave non-email phrases like \"look at example.com\" or \"hosted at github.com\" unchanged.",
    " ",
    "Change nothing else: keep every other word, the word order, the spelling, the punctuation and the paragraph breaks exactly as they are. Do not rephrase, summarize, add, explain or answer anything else in the transcript.",
    " ",
    "Record every change you make (or any spelled-out word, with `from` and `to` equal when already spelled right) in `replacements`, every new word or proper name the speaker spelled out in `learned` in normal title case (never email addresses), and the corrected transcript in `transcript` (unchanged when nothing needs changing).",
);

/// The user message for transcript `text` with glossary `terms`: the terms
/// one per line (or `none`), then the transcript. Standalone sessions pass at
/// most [`MAX_TERMS`] user terms plus at most [`crate::context::MAX_TERMS`]
/// unseen context terms; ranked sessions pass at most [`MAX_TERMS`] merged
/// entries. A case-insensitively matched app term with an explicit spoken form
/// renders as `TERM (spoken: WORDS)`; otherwise any canonical symbol-prefixed
/// term renders with its ordered [`crate::context::spoken_forms`] joined by
/// ` or `; written terms are otherwise used as given.
#[must_use]
pub fn request(text: &str, terms: &[String], app_terms: &[AppTerm]) -> String {
    if terms.is_empty() {
        format!("Glossary: none\n\nTranscript:\n{text}")
    } else {
        format!(
            "Glossary:\n{}\n\nTranscript:\n{text}",
            terms
                .iter()
                .map(|term| {
                    if let Some(spoken) = app_terms
                        .iter()
                        .find(|a| a.term.to_lowercase() == term.to_lowercase())
                        .and_then(|a| a.spoken.as_ref())
                    {
                        format!("{term} (spoken: {spoken})")
                    } else {
                        let aliases = crate::context::spoken_forms(term);
                        if aliases.is_empty() {
                            term.clone()
                        } else {
                            format!("{term} (spoken: {})", aliases.join(" or "))
                        }
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        )
    }
}

/// Why a reply was not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    /// The reply is empty or blank, or nothing but the wrapper characters [`accept`] strips.
    Empty,
    /// The reply contains a code fence.
    Fenced,
    /// The transcript or the reply has no word.
    NoWords,
    /// The reply kept less than a third of a long transcript's words.
    TooShort,
    /// The reply adds more new words than the budget allows: words that are not glossary terms and are outside the longest run of the transcript's words it keeps in order. The budget is [`NEW_WORDS_MIN`], or one per [`NEW_WORDS_PER`] transcript words when that is more.
    NewWords,
    /// The reply's last words are none of the transcript's last words.
    CutOff,
}

impl Reject {
    /// The outcome label kept in the library entry.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Empty => "rejected-empty",
            Self::Fenced => "rejected-fenced",
            Self::NoWords => "rejected-no-words",
            Self::TooShort => "rejected-too-short",
            Self::NewWords => "rejected-new-words",
            Self::CutOff => "rejected-cut-off",
        }
    }
}

/// The words of `s`: its whitespace-separated pieces without leading and
/// trailing characters that are not alphanumeric, lowercased, empty ones
/// dropped.
fn tokens(s: &str) -> Vec<String> {
    s.split_whitespace()
        .map(|piece| {
            piece
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|token| !token.is_empty())
        .collect()
}

/// How many of `kept` are new: its length less the length of the longest common subsequence of `kept` and `r`, so the fewest words a reply could have added.
fn new_words(kept: &[&String], r: &[String]) -> usize {
    let mut prev = vec![0_usize; r.len().saturating_add(1)];
    for t in kept {
        let mut cur = vec![0_usize];
        for ((h, diag), up) in r.iter().zip(prev.iter()).zip(prev.iter().skip(1)) {
            let left = cur.last().copied().unwrap_or(0);
            cur.push(if h == *t {
                diag.saturating_add(1)
            } else {
                (*up).max(left)
            });
        }
        prev = cur;
    }
    kept.len().saturating_sub(prev.last().copied().unwrap_or(0))
}

/// The alphanumeric words of `s` for spoken-form comparison, splitting on
/// whitespace and punctuation (including `-` and `_`) and lowercasing.
fn spoken_tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|piece| !piece.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether `from` matches one of `to`'s deterministic spoken aliases after
/// spoken-token normalization (requiring `to` to carry a canonical symbol
/// spelling).
fn symbol_spoken_match(from: &str, to: &str) -> bool {
    let from_words = spoken_tokens(from);
    crate::context::spoken_forms(crate::context::trim_symbol_wrappers(to))
        .iter()
        .any(|alias| spoken_tokens(alias) == from_words)
}

/// Whether `text` ends with a glossary-backed canonical symbol term whose
/// spoken alias matches the end of `raw`.
fn terminal_symbol_tail_matches(raw: &str, text: &str, terms: &[String]) -> bool {
    let last = text
        .split_whitespace()
        .rev()
        .map(crate::context::trim_symbol_wrappers)
        .find(|piece| !piece.is_empty())
        .unwrap_or_default();
    let lowered = last.to_lowercase();
    let raw_words = spoken_tokens(raw);
    terms.iter().any(|t| t.to_lowercase() == lowered)
        && crate::context::spoken_forms(last)
            .iter()
            .any(|alias| raw_words.ends_with(&spoken_tokens(alias)))
}

/// A separator allowed inside a formatted email address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmailSep {
    /// `@` (`at`).
    At,
    /// `.` (`dot`, `period`).
    Dot,
    /// `_` (`underscore`).
    Underscore,
    /// `+` (`plus`).
    Plus,
    /// `-` (`dash`, `hyphen`).
    Hyphen,
}

impl EmailSep {
    /// Maps a literal email separator character to its typed variant.
    fn from_char(c: char) -> Option<Self> {
        match c {
            '@' => Some(Self::At),
            '.' => Some(Self::Dot),
            '_' => Some(Self::Underscore),
            '+' => Some(Self::Plus),
            '-' => Some(Self::Hyphen),
            _ => None,
        }
    }

    /// Whether a lowercased spoken word names this separator.
    fn matches_word(self, word: &str) -> bool {
        match self {
            Self::At => word == "at",
            Self::Dot => matches!(word, "dot" | "period"),
            Self::Underscore => word == "underscore",
            Self::Plus => word == "plus",
            Self::Hyphen => matches!(word, "dash" | "hyphen"),
        }
    }
}

/// One expected piece of a parsed email address: an alphanumeric run or a
/// typed separator.
#[derive(Debug, Clone, PartialEq, Eq)]
enum EmailToken {
    /// A lowercased ASCII alphanumeric segment.
    Word(String),
    /// A required internal separator.
    Sep(EmailSep),
}

/// One piece of a raw or source string tokenized for email matching.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SourceKind {
    /// A lowercased alphanumeric run.
    Word(String),
    /// A literal email separator character.
    Sep(EmailSep),
    /// Any other non-whitespace character.
    Other,
}

/// A source atom paired with whether whitespace (or start-of-string) preceded
/// it.
struct SourceAtom {
    /// The kind of atom.
    kind: SourceKind,
    /// True when preceded by start-of-string or whitespace.
    spaced_before: bool,
}

/// Pushes alternating lowercased ASCII alphanumeric runs and `allowed`
/// separators from `part` into `out`. Returns `false` when `part` is empty,
/// starts or ends with a separator, contains adjacent separators, or contains
/// any disallowed character.
fn push_email_part(part: &str, allowed: &[EmailSep], out: &mut Vec<EmailToken>) -> bool {
    let mut word = String::new();
    for c in part.chars() {
        if c.is_ascii_alphanumeric() {
            word.push(c.to_ascii_lowercase());
        } else if let Some(sep) = EmailSep::from_char(c)
            && allowed.contains(&sep)
            && !word.is_empty()
        {
            out.push(EmailToken::Word(std::mem::take(&mut word)));
            out.push(EmailToken::Sep(sep));
        } else {
            return false;
        }
    }
    if word.is_empty() {
        return false;
    }
    out.push(EmailToken::Word(word));
    true
}

/// Parses a single wrapper-trimmed token as a standard ASCII email address
/// (`local@domain`) into its alternating alphanumeric segments and required
/// internal separators.
fn parse_email(piece: &str) -> Option<Vec<EmailToken>> {
    let (local, domain) = piece.split_once('@')?;
    let mut out = Vec::new();
    if !push_email_part(
        local,
        &[
            EmailSep::Dot,
            EmailSep::Underscore,
            EmailSep::Plus,
            EmailSep::Hyphen,
        ],
        &mut out,
    ) {
        return None;
    }
    out.push(EmailToken::Sep(EmailSep::At));
    let (host, tld) = domain.rsplit_once('.')?;
    if tld.len() < 2 || !tld.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    for label in host.split('.') {
        if !push_email_part(label, &[EmailSep::Hyphen], &mut out) {
            return None;
        }
        out.push(EmailToken::Sep(EmailSep::Dot));
    }
    out.push(EmailToken::Word(tld.to_ascii_lowercase()));
    Some(out)
}

/// Tokenizes `s` into alphanumeric words, literal email separators and other
/// punctuation atoms, preserving whether whitespace preceded each atom.
fn source_atoms(s: &str) -> Vec<SourceAtom> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut spaced = true;
    for c in s.chars() {
        if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        } else {
            if !word.is_empty() {
                out.push(SourceAtom {
                    kind: SourceKind::Word(std::mem::take(&mut word)),
                    spaced_before: spaced,
                });
                spaced = false;
            }
            if c.is_whitespace() {
                spaced = true;
            } else {
                let kind = EmailSep::from_char(c).map_or(SourceKind::Other, SourceKind::Sep);
                out.push(SourceAtom {
                    kind,
                    spaced_before: spaced,
                });
                spaced = false;
            }
        }
    }
    if !word.is_empty() {
        out.push(SourceAtom {
            kind: SourceKind::Word(word),
            spaced_before: spaced,
        });
    }
    out
}

/// Whether `atom` matches the expected `email` token.
fn atom_matches(atom: &SourceAtom, expected: &EmailToken) -> bool {
    match (&atom.kind, expected) {
        (SourceKind::Word(actual), EmailToken::Word(want)) => actual == want,
        (SourceKind::Sep(actual), EmailToken::Sep(want)) => actual == want,
        (SourceKind::Word(actual), EmailToken::Sep(want)) => want.matches_word(actual),
        (SourceKind::Sep(_) | SourceKind::Other, EmailToken::Word(_))
        | (SourceKind::Other, EmailToken::Sep(_)) => false,
    }
}

/// Whether `atoms[start..start + email.len()]` matches `email` at valid email
/// boundaries (not glued to a preceding email separator or a following email
/// continuation).
fn atoms_match_at(atoms: &[SourceAtom], start: usize, email: &[EmailToken]) -> bool {
    let end = start.saturating_add(email.len());
    let Some(window) = atoms.get(start..end) else {
        return false;
    };
    if !window
        .iter()
        .zip(email)
        .all(|(atom, want)| atom_matches(atom, want))
    {
        return false;
    }
    let start_ok = window.first().is_some_and(|first| first.spaced_before)
        || !matches!(
            start
                .checked_sub(1)
                .and_then(|i| atoms.get(i))
                .map(|a| &a.kind),
            Some(SourceKind::Sep(_))
        );
    let end_ok = !atoms
        .get(end)
        .filter(|next| !next.spaced_before)
        .is_some_and(|next| match next.kind {
            SourceKind::Sep(sep) => {
                sep != EmailSep::Dot
                    || atoms.get(end.saturating_add(1)).is_some_and(|after| {
                        !after.spaced_before && matches!(after.kind, SourceKind::Word(_))
                    })
            }
            SourceKind::Word(_) | SourceKind::Other => false,
        });
    start_ok && end_ok
}

/// Whether `atoms` contains any boundary-safe contiguous source matching
/// `email`.
fn raw_contains_email(atoms: &[SourceAtom], email: &[EmailToken]) -> bool {
    (0..=atoms.len().saturating_sub(email.len())).any(|start| atoms_match_at(atoms, start, email))
}

/// Whether an email replacement (`from` -> parsed `email`) matches `email` in
/// full and has a matching boundary-safe contiguous source in `raw`.
fn email_replacement_grounded(raw: &str, from: &str, email: &[EmailToken]) -> bool {
    let from_atoms = source_atoms(crate::context::trim_symbol_wrappers(from.trim()));
    from_atoms.len() == email.len()
        && atoms_match_at(&from_atoms, 0, email)
        && raw_contains_email(&source_atoms(raw), email)
}

/// Trims trailing whitespace, closing wrappers and sentence punctuation from
/// `s` so suffix email matching ignores trailing punctuation.
fn trim_trailing_email_punct(s: &str) -> &str {
    s.trim_end_matches(|c: char| {
        c.is_whitespace()
            || matches!(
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

/// Whether `text` ends with a valid email address whose literal, spoken or
/// mixed form matches the suffix of `raw` (ignoring trailing whitespace,
/// wrappers and sentence punctuation).
fn terminal_email_tail_matches(raw: &str, text: &str) -> bool {
    let last = text
        .split_whitespace()
        .rev()
        .map(crate::context::trim_symbol_wrappers)
        .find(|piece| !piece.is_empty())
        .unwrap_or_default();
    let Some(email) = parse_email(last) else {
        return false;
    };
    let raw_atoms = source_atoms(trim_trailing_email_punct(raw));
    raw_atoms
        .len()
        .checked_sub(email.len())
        .is_some_and(|start| atoms_match_at(&raw_atoms, start, &email))
}

/// The last (up to) three of `words`.
fn tail(words: &[String]) -> &[String] {
    words
        .get(words.len().saturating_sub(3)..)
        .unwrap_or_default()
}

/// The model's `reply` for transcript `raw` with glossary `terms`, trimmed of
/// leading and trailing whitespace and of any trailing `"`, `\u{201d}` or `}`
/// that `raw` does not end with, when it is a faithful cleanup; otherwise the
/// first rule it breaks, in
/// this order: empty; contains three backticks; the transcript or the reply
/// has no word; the transcript has at least [`MIN_WORDS_FOR_RATIO`] words
/// and the reply fewer than a third as many; the reply's words, less any
/// glossary term's words and any formatted email address grounded by a
/// contiguous source in `raw`, include more new words (see [`Reject::NewWords`]) than the larger of [`NEW_WORDS_MIN`] and the transcript's word count divided by [`NEW_WORDS_PER`]; the
/// last three words of each share none and `text` neither ends with a
/// glossary-backed canonical symbol term matching `raw`'s spoken suffix nor
/// ends with a valid email address whose literal, spoken or mixed form matches
/// `raw`'s suffix.
///
/// # Errors
///
/// The [`Reject`] for the first rule the reply breaks.
pub fn accept(raw: &str, reply: &str, terms: &[String]) -> Result<String, Reject> {
    let raw_end = raw.trim_end();
    let text = reply.trim_start().trim_end_matches(|c: char| {
        c.is_whitespace() || (matches!(c, '"' | '\u{201d}' | '}') && !raw_end.ends_with(c))
    });
    if text.is_empty() {
        return Err(Reject::Empty);
    }
    if text.contains("```") {
        return Err(Reject::Fenced);
    }
    let r = tokens(raw);
    let raw_atoms = source_atoms(raw);
    let (mut y, mut y_grounded) = (Vec::new(), Vec::new());
    for piece in text.split_whitespace() {
        let token = piece
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        if !token.is_empty() {
            let grounded = parse_email(crate::context::trim_symbol_wrappers(piece))
                .is_some_and(|email| raw_contains_email(&raw_atoms, &email));
            y.push(token);
            y_grounded.push(grounded);
        }
    }
    if r.is_empty() || y.is_empty() {
        return Err(Reject::NoWords);
    }
    if r.len() >= MIN_WORDS_FOR_RATIO && y.len().saturating_mul(3) < r.len() {
        return Err(Reject::TooShort);
    }
    let glossary: BTreeSet<String> = terms.iter().flat_map(|t| tokens(t)).collect();
    let kept: Vec<&String> = y
        .iter()
        .zip(&y_grounded)
        .filter(|(t, grounded)| !glossary.contains(*t) && !**grounded)
        .map(|(t, _)| t)
        .collect();
    let budget = NEW_WORDS_MIN.max(r.len().checked_div(NEW_WORDS_PER).unwrap_or(0));
    if new_words(&kept, &r) > budget {
        return Err(Reject::NewWords);
    }
    if !tail(&r).iter().any(|t| tail(&y).contains(t))
        && !terminal_symbol_tail_matches(raw, text, terms)
        && !terminal_email_tail_matches(raw, text)
    {
        return Err(Reject::CutOff);
    }
    Ok(text.to_string())
}

/// Inline-spelled words in `raw`: each whitespace-separated token trimmed of
/// leading and trailing non-alphanumerics and split on `-`, kept when it has
/// at least three parts that are each one ASCII letter, as the lowercase
/// concatenation of those letters, de-duplicated in first-found order.
#[must_use]
pub fn spelled(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for piece in raw.split_whitespace() {
        let trimmed = piece.trim_matches(|c: char| !c.is_alphanumeric());
        let parts: Vec<&str> = trimmed.split('-').collect();
        if parts.len() >= 3
            && parts
                .iter()
                .all(|part| part.len() == 1 && part.chars().all(|c: char| c.is_ascii_alphabetic()))
        {
            let word: String = parts.iter().map(|p| p.to_ascii_lowercase()).collect();
            if !out.contains(&word) {
                out.push(word);
            }
        }
    }
    out
}

/// `word` with its first char uppercased and every other char lowercased.
fn titled(word: &str) -> String {
    let mut out = String::new();
    for (i, c) in word.chars().enumerate() {
        if i == 0 {
            out.push(c.to_ascii_uppercase());
        } else {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

/// Maps a lowercased single-digit spoken word (`zero`/`oh` through `nine`) to
/// its ASCII digit; every other token is returned unchanged.
fn spoken_digit(token: &str) -> &str {
    match token {
        "zero" | "oh" => "0",
        "one" => "1",
        "two" => "2",
        "three" => "3",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "seven" => "7",
        "eight" => "8",
        "nine" => "9",
        other => other,
    }
}

/// Compact alphanumeric key for normalized distance comparisons: splits on
/// non-alphanumerics via [`spoken_tokens`], maps single-digit spoken words
/// (`zero`/`oh` through `nine`) to `0`–`9`, and concatenates the pieces.
fn normalized_key(s: &str) -> String {
    spoken_tokens(s).iter().map(|t| spoken_digit(t)).collect()
}

/// Whether two already-normalized keys are within the inclusive 40%
/// Levenshtein threshold (`distance * 5 <= max_len * 2`).
fn keys_within_distance(from_key: &str, to_key: &str) -> bool {
    let from_chars: Vec<char> = from_key.chars().collect();
    let to_chars: Vec<char> = to_key.chars().collect();
    let longest = from_chars.len().max(to_chars.len());
    crate::learn::levenshtein(&from_chars, &to_chars).saturating_mul(5) <= longest.saturating_mul(2)
}

/// Whether the byte span `start..end` inside `text` touches an alphanumeric
/// character on neither side.
fn has_alnum_boundaries(text: &str, start: usize, end: usize) -> bool {
    let left_ok = text
        .get(..start)
        .and_then(|before| before.chars().next_back())
        .is_none_or(|c| !c.is_alphanumeric());
    let right_ok = text
        .get(end..)
        .and_then(|after| after.chars().next())
        .is_none_or(|c| !c.is_alphanumeric());
    left_ok && right_ok
}

/// Replaces every non-overlapping, alphanumeric-boundary-safe exact occurrence
/// of `target` in `text` with `replacement`, returning the repaired text and
/// whether any occurrence was replaced.
fn replace_all_boundary_safe(text: &str, target: &str, replacement: &str) -> (String, bool) {
    let mut out = String::with_capacity(text.len());
    let mut skip_to: usize = 0;
    let mut replaced = false;
    for (i, c) in text.char_indices() {
        if i < skip_to {
            continue;
        }
        let end = i.saturating_add(target.len());
        if text.get(i..end) == Some(target) && has_alnum_boundaries(text, i, end) {
            out.push_str(replacement);
            skip_to = end;
            replaced = true;
        } else {
            out.push(c);
        }
    }
    (out, replaced)
}

/// Whether `text` contains at least one alphanumeric-boundary-safe occurrence
/// of `target`, ignoring case.
fn contains_whole_target_ignore_case(text: &str, target: &str) -> bool {
    let text_lower = text.to_lowercase();
    let target_lower = target.to_lowercase();
    text_lower.char_indices().any(|(i, _)| {
        let end = i.saturating_add(target_lower.len());
        text_lower.get(i..end) == Some(target_lower.as_str())
            && has_alnum_boundaries(&text_lower, i, end)
    })
}

/// One normalized alignment token paired with its spoken-digit-normalized key
/// and original byte span in its source text.
struct AlignToken {
    /// Lowercased wrapper-trimmed token (canonical symbol prefixes preserved,
    /// trailing `'s`/`’s` stripped).
    text: String,
    /// Spoken-digit-normalized alphanumeric key for distance comparisons.
    norm_key: String,
    /// Byte start of the original whitespace-separated piece.
    start: usize,
    /// Byte end of the original whitespace-separated piece.
    end: usize,
}

/// Normalizes one whitespace-separated piece for alignment and whole-token
/// glossary matching: trims prose wrappers (preserving canonical symbol
/// prefixes), lowercases, strips a trailing ASCII or curly possessive
/// (`'s`/`’s`), trims remaining non-alphanumeric edges for non-symbol tokens,
/// and drops empty results.
fn normalize_align_token(piece: &str) -> Option<String> {
    let lowered = crate::context::trim_symbol_wrappers(piece).to_lowercase();
    let base = lowered
        .strip_suffix("'s")
        .or_else(|| lowered.strip_suffix("\u{2019}s"))
        .unwrap_or(&lowered);
    let token = if crate::context::is_symbol_term(base) {
        base
    } else {
        base.trim_matches(|c: char| !c.is_alphanumeric())
    };
    (!token.is_empty()).then(|| token.to_string())
}

/// Tokenizes `s` into normalized alignment tokens with original byte spans.
fn align_tokens(s: &str) -> Vec<AlignToken> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (i, c) in s.char_indices() {
        if c.is_whitespace() {
            if let Some(piece_start) = start.take()
                && let Some(piece) = s.get(piece_start..i)
                && let Some(text) = normalize_align_token(piece)
            {
                let norm_key = normalized_key(&text);
                out.push(AlignToken {
                    text,
                    norm_key,
                    start: piece_start,
                    end: i,
                });
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(piece_start) = start
        && let Some(piece) = s.get(piece_start..)
        && let Some(text) = normalize_align_token(piece)
    {
        let norm_key = normalized_key(&text);
        out.push(AlignToken {
            text,
            norm_key,
            start: piece_start,
            end: s.len(),
        });
    }
    out
}

/// Final row of the LCS length DP table between `raw` and `out` in `O(|raw|)`
/// space. When `reverse` is `false`, `row[i]` is the LCS length of `raw[..i]`
/// and `out`; when `reverse` is `true`, `row[i]` is the LCS length of the
/// suffix `raw[raw.len() - i..]` and `out`.
fn lcs_lengths(raw: &[&str], out: &[&str], reverse: bool) -> Vec<usize> {
    let mut prev = vec![0_usize; raw.len().saturating_add(1)];
    let mut cur = vec![0_usize; raw.len().saturating_add(1)];
    let mut step = |out_tok: &str| {
        if let Some(first) = cur.first_mut() {
            *first = 0;
        }
        for i in 0..raw.len() {
            let raw_idx = if reverse {
                raw.len().saturating_sub(1).saturating_sub(i)
            } else {
                i
            };
            let diag = prev.get(i).copied().unwrap_or(0);
            let up = prev.get(i.saturating_add(1)).copied().unwrap_or(0);
            let left = cur.get(i).copied().unwrap_or(0);
            let val = if raw.get(raw_idx).copied() == Some(out_tok) {
                diag.saturating_add(1)
            } else {
                up.max(left)
            };
            if let Some(slot) = cur.get_mut(i.saturating_add(1)) {
                *slot = val;
            }
        }
        std::mem::swap(&mut prev, &mut cur);
    };
    if reverse {
        for &tok in out.iter().rev() {
            step(tok);
        }
    } else {
        for &tok in out {
            step(tok);
        }
    }
    prev
}

/// Computes a longest common subsequence alignment between `raw` and `out` in
/// `O(|raw| + |out|)` space via Hirschberg's divide-and-conquer algorithm,
/// appending matched `(raw_index, out_index)` anchor pairs offset by
/// `(raw_offset, out_offset)`.
///
/// Deterministic tie rule: on equal LCS length, prefers the earliest `raw`
/// anchor index (choosing the smallest `raw` split index `r` maximizing
/// `fwd[r] + bwd[raw.len() - r]`, and the earliest matching `raw` index in the
/// single-token `out` base case).
fn hirschberg_anchors(
    raw: &[&str],
    out: &[&str],
    raw_offset: usize,
    out_offset: usize,
    anchors: &mut Vec<(usize, usize)>,
) {
    let mid = out.len().checked_div(2).unwrap_or(0);
    if mid == 0 {
        if let Some(out_tok) = out.first()
            && let Some(pos) = raw.iter().position(|r| r == out_tok)
        {
            anchors.push((raw_offset.saturating_add(pos), out_offset));
        }
        return;
    }
    let out_left = out.get(..mid).unwrap_or_default();
    let out_right = out.get(mid..).unwrap_or_default();
    let fwd = lcs_lengths(raw, out_left, false);
    let bwd = lcs_lengths(raw, out_right, true);
    let mut best_r = 0;
    let mut best_sum = fwd
        .first()
        .copied()
        .unwrap_or(0)
        .saturating_add(bwd.get(raw.len()).copied().unwrap_or(0));
    for r in 1..=raw.len() {
        let sum = fwd
            .get(r)
            .copied()
            .unwrap_or(0)
            .saturating_add(bwd.get(raw.len().saturating_sub(r)).copied().unwrap_or(0));
        if sum > best_sum {
            best_sum = sum;
            best_r = r;
        }
    }
    let raw_left = raw.get(..best_r).unwrap_or_default();
    let raw_right = raw.get(best_r..).unwrap_or_default();
    hirschberg_anchors(raw_left, out_left, raw_offset, out_offset, anchors);
    hirschberg_anchors(
        raw_right,
        out_right,
        raw_offset.saturating_add(best_r),
        out_offset.saturating_add(mid),
        anchors,
    );
}

/// The `[r_start, r_end)` index range in `raw` corresponding to the output
/// span `o_start..o_end` under sorted `anchors`.
///
/// If `o_start` itself is anchored at `(r, o_start)`, `r_start = r`;
/// otherwise `r_start` is one past the last anchor with `o < o_start` (or
/// `0`). Symmetrically, if `o_end - 1` is anchored at `(r, o_end - 1)`,
/// `r_end = r + 1`; otherwise `r_end` is the first anchor with `o >= o_end`
/// (or `raw_len`).
fn corresponding_raw_span(
    anchors: &[(usize, usize)],
    raw_len: usize,
    o_start: usize,
    o_end: usize,
) -> (usize, usize) {
    let r_start = anchors
        .iter()
        .rfind(|&&(_, o)| o <= o_start)
        .map_or(
            0,
            |&(r, o)| {
                if o == o_start { r } else { r.saturating_add(1) }
            },
        );
    let last_o = o_end.saturating_sub(1);
    let r_end = anchors
        .iter()
        .find(|&&(_, o)| o >= last_o)
        .map_or(
            raw_len,
            |&(r, o)| {
                if o == last_o { r.saturating_add(1) } else { r }
            },
        );
    (r_start, r_end)
}

/// Whether `haystack` contains `needle` as a non-empty contiguous sub-slice.
fn contains_contiguous_tokens(haystack: &[String], needle: &[String]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// Whether a newly introduced occurrence of glossary `term` aligned to
/// `raw_span` (slicing `raw`) is grounded by inline spelling, a contiguous
/// email source, an explicit `app_terms` spoken form, a canonical symbol
/// spoken alias, or a contiguous sub-span of `raw_span` within the inclusive
/// 40% digit-word-normalized Levenshtein threshold.
fn occurrence_grounded(
    raw: &str,
    raw_span: &[AlignToken],
    term: &str,
    term_norm_key: &str,
    spelled: &[String],
    app_terms: &[AppTerm],
) -> bool {
    let term_learn_key = crate::learn::key(term);
    if spelled.iter().any(|s| term_learn_key.contains(s)) {
        return true;
    }
    let raw_slice = raw_span
        .first()
        .zip(raw_span.last())
        .and_then(|(first, last)| raw.get(first.start..last.end))
        .unwrap_or("");
    if let Some(email) = parse_email(crate::context::trim_symbol_wrappers(term.trim()))
        && raw_contains_email(&source_atoms(raw_slice), &email)
    {
        return true;
    }
    let raw_spoken = spoken_tokens(raw_slice);
    let term_lower = term.to_lowercase();
    if app_terms.iter().any(|a| {
        a.term.to_lowercase() == term_lower
            && a.spoken
                .as_deref()
                .is_some_and(|s| contains_contiguous_tokens(&raw_spoken, &spoken_tokens(s)))
    }) {
        return true;
    }
    if crate::context::spoken_forms(crate::context::trim_symbol_wrappers(term.trim()))
        .iter()
        .any(|alias| contains_contiguous_tokens(&raw_spoken, &spoken_tokens(alias)))
    {
        return true;
    }
    for start in 0..raw_span.len() {
        let mut candidate = String::new();
        for token in raw_span.get(start..).unwrap_or_default() {
            candidate.push_str(&token.norm_key);
            if keys_within_distance(&candidate, term_norm_key) {
                return true;
            }
        }
    }
    false
}

/// Whether every newly introduced whole glossary term in `clean` (touching at
/// least one unanchored output token under linear-space earliest-`raw` LCS
/// alignment) is locally grounded in `raw`, `spelled`, or `app_terms`.
fn glossary_introductions_grounded(
    raw: &str,
    clean: &str,
    terms: &[String],
    app_terms: &[AppTerm],
    spelled: &[String],
) -> bool {
    let raw_tokens = align_tokens(raw);
    let out_tokens = align_tokens(clean);
    let raw_refs: Vec<&str> = raw_tokens.iter().map(|t| t.text.as_str()).collect();
    let out_refs: Vec<&str> = out_tokens.iter().map(|t| t.text.as_str()).collect();
    let mut anchors = Vec::new();
    hirschberg_anchors(&raw_refs, &out_refs, 0, 0, &mut anchors);
    let mut anchored_out = vec![false; out_tokens.len()];
    for &(_, o) in &anchors {
        if let Some(slot) = anchored_out.get_mut(o) {
            *slot = true;
        }
    }
    for term in terms {
        let term_tokens = align_tokens(term);
        if term_tokens.is_empty() {
            continue;
        }
        let term_refs: Vec<&str> = term_tokens.iter().map(|t| t.text.as_str()).collect();
        let term_norm_key: String = term_tokens.iter().map(|t| t.norm_key.as_str()).collect();
        for (o_start, window) in out_refs.windows(term_refs.len()).enumerate() {
            if window != term_refs.as_slice() {
                continue;
            }
            let o_end = o_start.saturating_add(term_refs.len());
            let all_anchored = anchored_out
                .get(o_start..o_end)
                .is_some_and(|flags| flags.iter().all(|&flag| flag));
            if all_anchored {
                continue;
            }
            let (r_start, r_end) =
                corresponding_raw_span(&anchors, raw_tokens.len(), o_start, o_end);
            let raw_span = raw_tokens.get(r_start..r_end).unwrap_or_default();
            if !occurrence_grounded(raw, raw_span, term, &term_norm_key, spelled, app_terms) {
                return false;
            }
        }
    }
    true
}

/// Filters `reply` like [`filter`] and also reports whether reverting a bogus
/// replacement whose target differs from its source collided with a whole
/// alphanumeric-boundary-safe, case-insensitive occurrence of `r.to` in `raw`
/// or in another non-identical replacement's target (`other != r`) in
/// `reply.replacements`.
fn filter_with_ambiguity(raw: &str, reply: &Reply, app_terms: &[AppTerm]) -> (Reply, bool) {
    let spelled = spelled(raw);
    let mut transcript = reply.transcript.clone();
    let mut kept: Vec<Replacement> = Vec::new();
    let mut ambiguous = false;
    for r in &reply.replacements {
        let fw = tokens(&r.from);
        let tw = tokens(&r.to);
        let fk = fw.join("");
        let tk = tw.join("");
        let short = (1..=3).contains(&fw.len()) && (1..=3).contains(&tw.len());
        let app_spoken = app_terms.iter().any(|a| {
            a.spoken
                .as_ref()
                .is_some_and(|s| fw == tokens(s) && tw == tokens(&a.term))
        });
        let bogus = if app_spoken {
            false
        } else if let Some(email) = parse_email(crate::context::trim_symbol_wrappers(r.to.trim())) {
            !email_replacement_grounded(raw, &r.from, &email)
        } else {
            !symbol_spoken_match(&r.from, &r.to) && short && {
                if fk == tk {
                    spelled.contains(&fk)
                        && r.to
                            .chars()
                            .filter(|c: &char| c.is_ascii_alphabetic())
                            .count()
                            >= 4
                        && r.to.chars().all(|c: char| c.is_ascii_uppercase())
                        && r.from.chars().any(|c: char| c.is_ascii_lowercase())
                } else {
                    let grounded = spelled.iter().any(|s| tk.contains(s));
                    spelled.contains(&fk)
                        || (!grounded
                            && !keys_within_distance(
                                &normalized_key(&r.from),
                                &normalized_key(&r.to),
                            ))
                }
            }
        };
        if bogus && !r.from.is_empty() {
            let (repaired, replaced) = replace_all_boundary_safe(&transcript, &r.to, &r.from);
            transcript = repaired;
            if replaced
                && fk != tk
                && (contains_whole_target_ignore_case(raw, &r.to)
                    || reply.replacements.iter().any(|other| {
                        other != r && contains_whole_target_ignore_case(&other.to, &r.to)
                    }))
            {
                ambiguous = true;
            }
        } else {
            kept.push(r.clone());
        }
    }
    (
        Reply {
            replacements: kept,
            learned: reply.learned.clone(),
            transcript,
        },
        ambiguous,
    )
}

/// The reply with every bogus replacement reverted across all
/// alphanumeric-boundary-safe exact occurrences in its transcript and left
/// out, and its learned words passed through. Exact token matches from an
/// app term's spoken form to its written form and normalized spoken-alias
/// matches to canonical symbol-prefixed terms are exempt. Any replacement
/// whose wrapper-trimmed target parses as an email address is kept only when
/// `from` matches the full address and `raw` contains a matching boundary-safe
/// contiguous source, and is otherwise reverted and dropped regardless of
/// length or digits. Otherwise only a short substitution (1 to 3 tokens a
/// side, including digit-bearing forms) is judged: a replacement whose keys
/// match is bogus when it capitalises a word the speaker spelled out, and one
/// whose keys differ is bogus when its source is a spelled word or its target
/// is neither grounded in a spelled word nor within the inclusive 40%
/// Levenshtein threshold over spoken-digit-normalized keys (mapping `zero`/`oh`
/// through `nine` to `0`–`9`).
#[must_use]
pub fn filter(raw: &str, reply: &Reply, app_terms: &[AppTerm]) -> Reply {
    filter_with_ambiguity(raw, reply, app_terms).0
}

/// Whether `term` occurs case-sensitively as a whole token in `transcript_words`
/// and every such occurrence is mid-sentence (neither absent nor at sentence start).
fn has_unambiguous_mid_sentence(term: &str, transcript_words: &[crate::learn::Word]) -> bool {
    let mut saw_match = false;
    for word in transcript_words {
        if word.text == term {
            if word.start {
                return false;
            }
            saw_match = true;
        }
    }
    saw_match
}

/// Whether `candidate` is a new term worth learning from `reply` under
/// `lexicon` (if attached): not already in `terms`, grounded in the transcript
/// or `raw`, and either grounded in a word the speaker spelled out or a
/// learned word backed by a qualifying replacement that survives the
/// ordinary-singleton lexicon veto.
fn keeps(
    candidate: &str,
    raw: &str,
    reply: &Reply,
    terms: &[String],
    spelled: &[String],
    transcript_words: &[crate::learn::Word],
    lexicon: Option<&dyn Lexicon>,
) -> bool {
    let lowered = candidate.to_lowercase();
    if terms.iter().any(|t| t.to_lowercase() == lowered) {
        return false;
    }
    let key = crate::learn::key(candidate);
    if !crate::learn::key(&reply.transcript).contains(&key)
        && !crate::learn::key(raw).contains(&key)
    {
        return false;
    }
    if spelled.iter().any(|s| key.contains(s)) {
        return true;
    }
    if !reply.learned.iter().any(|l| l.to_lowercase() == lowered)
        || !candidate
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
    {
        return false;
    }
    let matched: Vec<&Replacement> = reply
        .replacements
        .iter()
        .filter(|r| {
            let fk = tokens(&r.from).join("");
            let tk = tokens(&r.to).join("");
            fk != tk
                && r.to.to_lowercase() == lowered
                && !crate::learn::learn(&r.from, &r.to).is_empty()
        })
        .collect();
    if matched.is_empty() {
        return false;
    }
    let Some(lexicon) = lexicon else {
        return true;
    };
    if candidate.contains(' ') || !lexicon.is_word(&lowered) {
        return true;
    }
    if matched
        .iter()
        .any(|r| crate::learn::has_structural_run(&r.from, &r.to))
    {
        return true;
    }
    candidate.chars().skip(1).any(char::is_uppercase)
        || has_unambiguous_mid_sentence(candidate, transcript_words)
}

/// The new terms worth learning from `reply` without a lexicon: its `learned`
/// words then the target of each replacement, normalized, title-cased and
/// compound-expanded like the speaker's spellings, kept only when [`keeps`]
/// agrees, de-duplicated case-insensitively, and none at all when more than
/// [`crate::learn::MAX_RUNS`] qualify.
#[must_use]
pub fn learned_terms(raw: &str, reply: &Reply, terms: &[String]) -> Vec<String> {
    learned_terms_with_lexicon(raw, reply, terms, None)
}

/// [`learned_terms`] with an optional ordinary-word `lexicon` attached.
#[must_use]
pub fn learned_terms_with_lexicon(
    raw: &str,
    reply: &Reply,
    terms: &[String],
    lexicon: Option<&dyn Lexicon>,
) -> Vec<String> {
    let spelled = spelled(raw);
    let transcript_words = crate::learn::words(&reply.transcript);
    let mut candidates: Vec<String> = reply.learned.clone();
    candidates.extend(reply.replacements.iter().map(|r| r.to.clone()));
    let mut kept: Vec<String> = Vec::new();
    for candidate in candidates {
        let symbol = crate::context::trim_symbol_wrappers(candidate.trim());
        if crate::context::is_symbol_term(symbol)
            && terms
                .iter()
                .any(|t| t.to_lowercase() == symbol.to_lowercase())
        {
            continue;
        }
        let words: Vec<String> = candidate
            .split_whitespace()
            .map(|word| {
                word.trim_matches(|c: char| !c.is_alphanumeric())
                    .to_string()
            })
            .filter(|word| !word.is_empty())
            .collect();
        let normalized = words.join(" ");
        let letters = normalized
            .chars()
            .filter(|c: &char| c.is_alphanumeric())
            .count();
        if !(1..=crate::learn::MAX_RUN_WORDS).contains(&words.len())
            || letters < crate::learn::MIN_FIX_CHARS
            || !words
                .iter()
                .all(|word| word.chars().all(|c: char| c.is_alphanumeric() || c == '-'))
        {
            continue;
        }
        let mut expanded = vec![normalized.clone()];
        if words.len() == 1 {
            if normalized.chars().count() >= crate::learn::MIN_FIX_CHARS
                && normalized.chars().all(|c: char| c.is_ascii_uppercase())
                && spelled.iter().any(|s| *s == crate::learn::key(&normalized))
            {
                expanded = vec![titled(&normalized)];
            } else if let Some(s) = spelled
                .iter()
                .find(|s| crate::learn::key(&normalized) == format!("{s}labs"))
            {
                expanded = vec![titled(s), format!("{} Labs", titled(s))];
            }
        }
        for term in expanded {
            if keeps(
                &term,
                raw,
                reply,
                terms,
                &spelled,
                &transcript_words,
                lexicon,
            ) {
                kept.push(term);
            }
        }
    }
    crate::learn::select_terms(&kept)
}

/// The cleaned text and the new terms to learn from `reply` without a lexicon,
/// after [`filter`] reverts its bogus replacements, [`accept`] judges the
/// filtered transcript with the words the speaker spelled out added to the
/// glossary, and the reply pipeline verifies both filter-reversion ambiguity
/// and local glossary grounding.
///
/// Alignment uses linear-space Hirschberg LCS over lowercase wrapper-trimmed
/// tokens (preserving canonical symbol prefixes and stripping trailing
/// `'s`/`’s`), with a deterministic tie rule that prefers the earliest `raw`
/// anchor index on equal LCS length.
///
/// # Errors
///
/// The [`Reject`] for the first rule [`accept`] finds the filtered transcript
/// breaking (taking precedence over the pipeline guards), or
/// [`Reject::NewWords`] when reverting a differing bogus replacement collided
/// with a whole case-insensitive occurrence of its target in `raw` or in
/// another non-identical replacement's target, or when a newly introduced whole
/// glossary term from `terms` is not locally grounded.
pub fn accept_reply(
    raw: &str,
    reply: &Reply,
    terms: &[String],
    app_terms: &[AppTerm],
) -> Result<(String, Vec<String>), Reject> {
    accept_reply_with_lexicon(raw, reply, terms, app_terms, None)
}

/// [`accept_reply`] with an optional ordinary-word `lexicon` attached.
///
/// # Errors
///
/// The [`Reject`] for the first rule [`accept`] finds the filtered transcript
/// breaking (taking precedence over the pipeline guards), or
/// [`Reject::NewWords`] for an ambiguous filter reversion (against `raw` or
/// another non-identical replacement's target, as documented on
/// [`accept_reply`]) or an ungrounded glossary introduction.
pub fn accept_reply_with_lexicon(
    raw: &str,
    reply: &Reply,
    terms: &[String],
    app_terms: &[AppTerm],
    lexicon: Option<&dyn Lexicon>,
) -> Result<(String, Vec<String>), Reject> {
    accept_reply_with_exclusions(raw, reply, terms, app_terms, &[], lexicon)
}

/// [`accept_reply_with_lexicon`] with additional automatic-learning exclusions
/// (for example, frozen explicit ranked spellings and aliases clipped from or
/// overridden in the cleanup glossary) without widening [`filter`] or
/// [`accept`].
///
/// Runs [`filter`] (tracking whether reverting a differing bogus replacement
/// collided with a whole case-insensitive occurrence of `r.to` in `raw` or in
/// another non-identical replacement's target), then [`accept`] (whose
/// rejection takes precedence), then rejects with [`Reject::NewWords`] on
/// ambiguity or on any ungrounded whole glossary term introduction aligned
/// under linear-space LCS preferring the earliest `raw` anchor index on equal
/// LCS length.
///
/// # Errors
///
/// The [`Reject`] for the first rule [`accept`] finds the filtered transcript
/// breaking (taking precedence over the pipeline guards), or
/// [`Reject::NewWords`] for an ambiguous filter reversion (against `raw` or
/// another non-identical replacement's target) or an ungrounded glossary
/// introduction.
pub(crate) fn accept_reply_with_exclusions(
    raw: &str,
    reply: &Reply,
    terms: &[String],
    app_terms: &[AppTerm],
    extra_exclusions: &[String],
    lexicon: Option<&dyn Lexicon>,
) -> Result<(String, Vec<String>), Reject> {
    let (filtered, ambiguous) = filter_with_ambiguity(raw, reply, app_terms);
    let spelled = spelled(raw);
    let mut augmented = terms.to_vec();
    augmented.extend(spelled.iter().cloned());
    for candidate in &filtered.learned {
        if spelled
            .iter()
            .any(|s| crate::learn::key(candidate).contains(s))
        {
            augmented.push(candidate.clone());
        }
    }
    let clean = accept(raw, &filtered.transcript, &augmented)?;
    if ambiguous || !glossary_introductions_grounded(raw, &clean, terms, app_terms, &spelled) {
        return Err(Reject::NewWords);
    }
    let mut excluded = terms.to_vec();
    excluded.extend(app_terms.iter().filter_map(|a| a.spoken.clone()));
    excluded.extend(extra_exclusions.iter().cloned());
    Ok((
        clean,
        learned_terms_with_lexicon(raw, &filtered, &excluded, lexicon),
    ))
}
