//! The transcriber's initial prompt: a fixed style sentence that primes punctuation, then the user's glossary file
//! (`vocabulary.txt` in the app's data folder). Naming the terms up front
//! makes Whisper spell project names and jargon the way the user does.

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

/// The prompt for a list of terms within `max_chars` Unicode scalar values:
/// `<STYLE> Glossary: a, b, c.`, or [`STYLE`] alone when no term fits.
///
/// Terms are added whole in order while the entire prompt (style sentence,
/// prefix, separators, and final period) stays within `max_chars`; the first
/// term that would overflow ends the list.
#[must_use]
pub fn prompt_for_budget(terms: &[String], max_chars: usize) -> String {
    let mut prompt = format!("{STYLE} {PREFIX}");
    let mut length = prompt.chars().count();
    let mut added = 0usize;
    for term in terms {
        let separator = if added == 0 { "" } else { SEPARATOR };
        let grown = length
            .saturating_add(separator.chars().count())
            .saturating_add(term.chars().count());
        if grown.saturating_add(1) > max_chars {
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

/// The prompt for a list of terms, by the same budget rule as [`prompt`].
#[must_use]
pub fn prompt_for(terms: &[String]) -> String {
    prompt_for_budget(terms, MAX_PROMPT_CHARS)
}
