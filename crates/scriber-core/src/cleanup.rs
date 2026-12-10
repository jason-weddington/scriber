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

/// The reply with every bogus replacement reverted in its transcript and left
/// out, and its learned words passed through. Exact token matches from an
/// app term's spoken form to its written form and normalized spoken-alias
/// matches to canonical symbol-prefixed terms are exempt. Any replacement
/// whose wrapper-trimmed target parses as an email address is kept only when
/// `from` matches the full address and `raw` contains a matching boundary-safe
/// contiguous source, and is otherwise reverted and dropped regardless of
/// length or digits. Otherwise only a
/// short substitution (1 to 3 tokens a side, no ASCII digit) is judged: a
/// replacement whose keys match is bogus when it capitalises a word the
/// speaker spelled out, and one whose keys differ is bogus when its source is
/// a spelled word or its target is neither grounded in a spelled word nor
/// within 40% of its source.
#[must_use]
pub fn filter(raw: &str, reply: &Reply, app_terms: &[AppTerm]) -> Reply {
    let spelled = spelled(raw);
    let mut transcript = reply.transcript.clone();
    let mut kept: Vec<Replacement> = Vec::new();
    for r in &reply.replacements {
        let fw = tokens(&r.from);
        let tw = tokens(&r.to);
        let short = (1..=3).contains(&fw.len())
            && (1..=3).contains(&tw.len())
            && !r.from.chars().any(|c: char| c.is_ascii_digit())
            && !r.to.chars().any(|c: char| c.is_ascii_digit());
        let app_spoken = app_terms.iter().any(|a| {
            a.spoken
                .as_ref()
                .is_some_and(|s| tokens(&r.from) == tokens(s) && tokens(&r.to) == tokens(&a.term))
        });
        let bogus = if app_spoken {
            false
        } else if let Some(email) = parse_email(crate::context::trim_symbol_wrappers(r.to.trim())) {
            !email_replacement_grounded(raw, &r.from, &email)
        } else {
            !symbol_spoken_match(&r.from, &r.to) && short && {
                let fk = fw.join("");
                let tk = tw.join("");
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
                    let fk_chars: Vec<char> = fk.chars().collect();
                    let tk_chars: Vec<char> = tk.chars().collect();
                    let distance = crate::learn::levenshtein(&fk_chars, &tk_chars);
                    let longest = fk_chars.len().max(tk_chars.len());
                    let grounded = spelled.iter().any(|s| tk.contains(s));
                    spelled.contains(&fk)
                        || (!grounded && distance.saturating_mul(5) > longest.saturating_mul(2))
                }
            }
        };
        if bogus && !r.from.is_empty() && !r.to.is_empty() {
            transcript = transcript.replacen(&r.to, &r.from, 1);
        } else {
            kept.push(r.clone());
        }
    }
    Reply {
        replacements: kept,
        learned: reply.learned.clone(),
        transcript,
    }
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
/// after [`filter`] reverts its bogus replacements and [`accept`] judges the
/// result with the words the speaker spelled out added to the glossary.
///
/// # Errors
///
/// The [`Reject`] for the first rule [`accept`] finds the filtered transcript
/// breaking.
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
/// breaking.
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
/// # Errors
///
/// The [`Reject`] for the first rule [`accept`] finds the filtered transcript
/// breaking.
pub(crate) fn accept_reply_with_exclusions(
    raw: &str,
    reply: &Reply,
    terms: &[String],
    app_terms: &[AppTerm],
    extra_exclusions: &[String],
    lexicon: Option<&dyn Lexicon>,
) -> Result<(String, Vec<String>), Reject> {
    let filtered = filter(raw, reply, app_terms);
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
    let mut excluded = terms.to_vec();
    excluded.extend(app_terms.iter().filter_map(|a| a.spoken.clone()));
    excluded.extend(extra_exclusions.iter().cloned());
    Ok((
        clean,
        learned_terms_with_lexicon(raw, &filtered, &excluded, lexicon),
    ))
}
