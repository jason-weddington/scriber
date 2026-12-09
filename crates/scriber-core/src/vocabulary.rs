//! The transcriber's initial prompt: a fixed style sentence that primes punctuation, then the user's glossary file
//! (`vocabulary.txt` in the app's data folder). Naming the terms up front
//! makes Whisper spell project names and jargon the way the user does.

use std::collections::HashSet;

/// A punctuated sentence the prompt always starts with, so Whisper writes
/// periods, commas, a semicolon and contractions.
pub const STYLE: &str =
    "Here's what I need. First, check the board; then, once it's done, let me know.";

/// What the prompt starts with.
pub const PREFIX: &str = "Glossary: ";

/// What separates two terms in the prompt.
pub const SEPARATOR: &str = ", ";

/// The longest prompt, in characters. Whisper reads at most about 224
/// tokens of prompt; 500 characters stays well inside that.
pub const MAX_PROMPT_CHARS: usize = 500;

/// The glossary's terms, in file order: one per line, surrounding
/// whitespace trimmed, lines whose first non-blank character is `#` skipped,
/// control characters removed, and terms left empty skipped.
#[must_use]
pub fn terms(file: &str) -> Vec<String> {
    file.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .map(|line| line.chars().filter(|c| !c.is_control()).collect::<String>())
        .filter(|term| !term.is_empty())
        .collect()
}

/// The prompt for a glossary file's contents: "<STYLE> Glossary: a, b, c.", or [`STYLE`] alone when there are no terms.
///
/// One term per line, surrounding whitespace trimmed. Blank lines and lines
/// whose first non-blank character is `#` are ignored, and control
/// characters are removed from terms. Terms are added in file order while
/// the whole prompt (style sentence included) stays within
/// [`MAX_PROMPT_CHARS`]; the first term that would overflow it ends the
/// list. No terms gives the style sentence alone.
#[must_use]
pub fn prompt(file: &str) -> String {
    prompt_for(&terms(file))
}

/// How the user's glossary file (`vocabulary.txt`) and learned list
/// (`learned.txt`) are ordered in Whisper's prompt and AI cleanup's glossary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VocabularyOrder {
    /// Learned terms first, then vocabulary terms not equal to a learned one
    /// case-insensitively (the default for standalone Scriber).
    #[default]
    LearnedFirst,
    /// Parsed vocabulary terms first in exact file order and spelling, then
    /// learned terms not equal to a vocabulary term case-insensitively.
    VocabularyFirst,
}

/// The glossary as the transcriber and the cleanup pass see it, ordered by
/// `order`: the leading list in full, followed by terms from the trailing
/// list not equal to any leading term case-insensitively.
#[must_use]
pub fn glossary_ordered(
    order: VocabularyOrder,
    learned: &[String],
    vocabulary: &[String],
) -> Vec<String> {
    let (first, second) = match order {
        VocabularyOrder::LearnedFirst => (learned, vocabulary),
        VocabularyOrder::VocabularyFirst => (vocabulary, learned),
    };
    let lowered: Vec<String> = first.iter().map(|t| t.to_lowercase()).collect();
    first
        .iter()
        .chain(
            second
                .iter()
                .filter(|t| !lowered.contains(&t.to_lowercase())),
        )
        .cloned()
        .collect()
}

/// The glossary as the transcriber and the cleanup pass see it: the
/// `learned` terms first ([`crate::learn`]), then the `vocabulary` terms
/// not equal to a learned one case-insensitively.
#[must_use]
pub fn glossary(learned: &[String], vocabulary: &[String]) -> Vec<String> {
    glossary_ordered(VocabularyOrder::LearnedFirst, learned, vocabulary)
}

/// The prompt for a list of terms, by the same budget rule as [`prompt`].
#[must_use]
pub fn prompt_for(terms: &[String]) -> String {
    let mut prompt = format!("{STYLE} {PREFIX}");
    let mut length = prompt.chars().count();
    let mut added = 0usize;
    for term in terms {
        let separator = if added == 0 { "" } else { SEPARATOR };
        let grown = length
            .saturating_add(separator.chars().count())
            .saturating_add(term.chars().count());
        if grown.saturating_add(1) > MAX_PROMPT_CHARS {
            break;
        }
        prompt.push_str(separator);
        prompt.push_str(term);
        length = grown;
        added = added.saturating_add(1);
    }
    if added == 0 {
        return STYLE.to_string();
    }
    prompt.push('.');
    prompt
}

/// Prioritizes app spellings within their fixed share, retaining the user's
/// spelling for duplicates and giving unused space back to user terms.
#[must_use]
pub fn prompt_with_app(app: &[crate::app_terms::AppTerm], user: &[String]) -> String {
    prompt_with_app_ordered(VocabularyOrder::LearnedFirst, app, user)
}

/// Orders `app` and `user` terms under `order`, optionally capping the app
/// prefix at `app_share` characters (including `, ` separators).
fn ordered_with_app(
    order: VocabularyOrder,
    app: &[crate::app_terms::AppTerm],
    user: &[String],
    app_share: Option<usize>,
) -> Vec<String> {
    let mut remaining = user.to_vec();
    let mut prefix = Vec::new();
    let mut length: usize = 0;
    for a in app {
        let found = remaining
            .iter()
            .position(|t| t.to_lowercase() == a.term.to_lowercase());
        if order == VocabularyOrder::VocabularyFirst && found.is_some() {
            continue;
        }
        let text = found
            .and_then(|i| remaining.get(i))
            .unwrap_or(&a.term)
            .clone();
        if let Some(share) = app_share {
            let grown = length
                .saturating_add(if prefix.is_empty() { 0 } else { 2 })
                .saturating_add(text.chars().count());
            if grown > share {
                break;
            }
            length = grown;
        }
        if let Some(i) = found {
            let _removed = remaining.remove(i);
        }
        prefix.push(text);
    }
    prefix.extend(remaining);
    prefix
}

/// Keeps only the first case-insensitive occurrence of each term in `terms`.
fn dedup_case_insensitive(terms: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    terms
        .into_iter()
        .filter(|term| seen.insert(term.to_lowercase()))
        .collect()
}

/// The priority-ordered, untruncated vocabulary for typed speech hints,
/// combining `app` and `user` terms under `order` without Whisper's
/// [`crate::app_terms::PROMPT_SHARE`] or [`MAX_PROMPT_CHARS`] limits.
///
/// Under [`VocabularyOrder::LearnedFirst`], overlapping app terms promote the
/// first matching user spelling into the app prefix; under
/// [`VocabularyOrder::VocabularyFirst`], overlapping app terms stay in their
/// user position and spelling. Keeps only the first case-insensitive
/// occurrence among the resulting terms.
#[must_use]
pub fn terms_with_app_ordered(
    order: VocabularyOrder,
    app: &[crate::app_terms::AppTerm],
    user: &[String],
) -> Vec<String> {
    dedup_case_insensitive(ordered_with_app(order, app, user, None))
}

/// Like [`prompt_with_app`], respecting `order`: under
/// [`VocabularyOrder::LearnedFirst`], duplicate app terms promote the user's
/// spelling into the app prefix; under [`VocabularyOrder::VocabularyFirst`],
/// only app terms absent from `user` enter the app prefix, keeping overlaps in
/// their user position and spelling while preserving the same character
/// budgets and first-overflow truncation.
#[must_use]
pub fn prompt_with_app_ordered(
    order: VocabularyOrder,
    app: &[crate::app_terms::AppTerm],
    user: &[String],
) -> String {
    let ordered = ordered_with_app(order, app, user, Some(crate::app_terms::PROMPT_SHARE));
    prompt_for(&ordered)
}
