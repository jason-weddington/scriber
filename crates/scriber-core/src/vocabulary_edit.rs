//! Editing the user's two word lists from the app: the glossary file
//! (`vocabulary.txt`, which the user also edits by hand) and the learned
//! list ([`crate::learn`]). Pure functions over text: a glossary edit
//! changes only the line it adds or removes, so comments, blank lines and
//! every other line stay byte for byte as they were.
//!
//! A term is checked by the rules the glossary is read with
//! ([`crate::vocabulary::terms`]): control characters removed and
//! surrounding whitespace trimmed, then it must be non-empty, at most
//! [`MAX_CHARS`] characters, not start with `#` (that line would be a
//! comment), and not already be in the list ignoring case. A glossary term
//! may carry a spoken form, written `TERM (spoken: WORDS)` as cleanup's
//! prompt reads it: at most [`MAX_CHARS`] characters and without
//! parentheses; one equal to the term ignoring case is dropped, as for an
//! app term ([`crate::app_terms::normalize`]).

use crate::learn::MAX_LEARNED;
use crate::model::{TermList, VocabularyTerm};
use crate::vocabulary;

/// The longest term or spoken form, in characters: an app term's limit
/// ([`crate::app_terms::MAX_CHARS`]).
pub const MAX_CHARS: usize = crate::app_terms::MAX_CHARS;

/// What stands between a glossary term and its spoken form.
const SPOKEN: &str = " (spoken: ";

/// Why a term edit was refused. Nothing was written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TermError {
    /// The term is empty once cleaned.
    #[error("A term needs some text.")]
    Empty,
    /// The term is longer than [`MAX_CHARS`].
    #[error("A term is at most {MAX_CHARS} characters.")]
    TooLong,
    /// The term starts with `#`, so its line would be a comment.
    #[error("A term cannot start with #, which marks a comment.")]
    Comment,
    /// The term itself reads as `TERM (spoken: WORDS)`.
    #[error("Put how the term is said in the spoken form.")]
    SpokenInTerm,
    /// The spoken form is longer than [`MAX_CHARS`].
    #[error("A spoken form is at most {MAX_CHARS} characters.")]
    SpokenTooLong,
    /// The spoken form has a parenthesis, which would end the line's form.
    #[error("A spoken form cannot contain parentheses.")]
    SpokenParentheses,
    /// The list already holds the term, ignoring case.
    #[error("That term is already in the {0}.")]
    Taken(TermList),
    /// The list no longer holds the term.
    #[error("That term is no longer in the {0}.")]
    Missing(TermList),
    /// The list's file is not UTF-8, so it is never overwritten.
    #[error("The {0} file is not UTF-8 text, so Scriber leaves it alone.")]
    NotText(TermList),
}

/// `text` as the glossary reader keeps it: control characters removed,
/// then surrounding whitespace trimmed.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// A glossary term ([`vocabulary::terms`]) split into its written form and,
/// when it reads `TERM (spoken: WORDS)` with both parts non-empty, its
/// spoken form.
#[must_use]
pub fn entry(term: &str) -> VocabularyTerm {
    if let Some((written, words)) = term.strip_suffix(')').and_then(|t| t.rsplit_once(SPOKEN)) {
        let (written, words) = (written.trim(), words.trim());
        if !written.is_empty() && !words.is_empty() {
            return VocabularyTerm {
                term: written.to_string(),
                spoken: Some(words.to_string()),
            };
        }
    }
    VocabularyTerm {
        term: term.to_string(),
        spoken: None,
    }
}

/// The glossary file's terms, in file order, each split by [`entry`].
#[must_use]
pub fn entries(file: &str) -> Vec<VocabularyTerm> {
    vocabulary::terms(file).iter().map(|t| entry(t)).collect()
}

/// The glossary line for `entry`: `TERM`, or `TERM (spoken: WORDS)`.
#[must_use]
pub fn line(entry: &VocabularyTerm) -> String {
    match &entry.spoken {
        Some(words) => format!("{}{SPOKEN}{words})", entry.term),
        None => entry.term.clone(),
    }
}

/// The typed `term` and `spoken` form (`""` for none), cleaned and checked.
///
/// # Errors
///
/// The term is empty, too long, starts with `#` or reads as a spoken form;
/// the spoken form is too long or has a parenthesis.
pub fn check(term: &str, spoken: &str) -> Result<VocabularyTerm, TermError> {
    let term = clean(term);
    if term.is_empty() {
        return Err(TermError::Empty);
    }
    if term.chars().count() > MAX_CHARS {
        return Err(TermError::TooLong);
    }
    if term.starts_with('#') {
        return Err(TermError::Comment);
    }
    if entry(&term).spoken.is_some() {
        return Err(TermError::SpokenInTerm);
    }
    let words = clean(spoken);
    let said = if words.is_empty() || words.to_lowercase() == term.to_lowercase() {
        None
    } else if words.chars().count() > MAX_CHARS {
        return Err(TermError::SpokenTooLong);
    } else if words.contains(['(', ')']) {
        return Err(TermError::SpokenParentheses);
    } else {
        Some(words)
    };
    Ok(VocabularyTerm { term, spoken: said })
}

/// The glossary `file` with `entry`'s line added at its end (after a
/// newline, when the last line has none), every other byte kept.
///
/// # Errors
///
/// [`TermError::Taken`]: a glossary term equals `entry`'s ignoring case.
pub fn add(file: &str, entry: &VocabularyTerm) -> Result<String, TermError> {
    let lowered = entry.term.to_lowercase();
    if entries(file)
        .iter()
        .any(|e| e.term.to_lowercase() == lowered)
    {
        return Err(TermError::Taken(TermList::Vocabulary));
    }
    let mut out = file.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&line(entry));
    out.push('\n');
    Ok(out)
}

/// The glossary `file` without the first line whose term ([`entry`]) is
/// exactly `term`, its line ending included; every other byte kept.
///
/// # Errors
///
/// [`TermError::Missing`]: no line holds that term.
pub fn remove(file: &str, term: &str) -> Result<String, TermError> {
    let mut out = String::new();
    let mut removed = false;
    for raw in file.split_inclusive('\n') {
        let matches = vocabulary::terms(raw).first().map(|t| entry(t).term);
        if !removed && matches.as_deref() == Some(term) {
            removed = true;
        } else {
            out.push_str(raw);
        }
    }
    if removed {
        Ok(out)
    } else {
        Err(TermError::Missing(TermList::Vocabulary))
    }
}

/// The learned `list` with `term` (already checked) at its head, keeping
/// the newest [`MAX_LEARNED`], like [`crate::learn::remember`].
///
/// # Errors
///
/// [`TermError::Taken`]: the list holds it ignoring case, or a glossary
/// term in `vocabulary` is spelled exactly like it (learning never adds
/// one).
pub fn add_learned(
    list: &[String],
    term: &str,
    vocabulary: &[VocabularyTerm],
) -> Result<Vec<String>, TermError> {
    let lowered = term.to_lowercase();
    if list.iter().any(|t| t.to_lowercase() == lowered) {
        return Err(TermError::Taken(TermList::Learned));
    }
    if vocabulary.iter().any(|e| e.term == term) {
        return Err(TermError::Taken(TermList::Vocabulary));
    }
    let mut new = vec![term.to_string()];
    new.extend(list.iter().cloned());
    new.truncate(MAX_LEARNED);
    Ok(new)
}

/// The learned `list` without `term`, which it must hold exactly.
///
/// # Errors
///
/// [`TermError::Missing`]: the list does not hold it.
pub fn remove_learned(list: &[String], term: &str) -> Result<Vec<String>, TermError> {
    if !list.iter().any(|t| t == term) {
        return Err(TermError::Missing(TermList::Learned));
    }
    Ok(list.iter().filter(|t| *t != term).cloned().collect())
}
