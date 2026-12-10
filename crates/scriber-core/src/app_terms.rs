//! Priority-ordered, process-local terminology supplied by an embedder.
use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// The most unique valid explicit app terms retained.
pub const MAX_TERMS: usize = crate::cleanup::MAX_TERMS;
/// The longest written or spoken form, in characters.
pub const MAX_CHARS: usize = 64;

/// A written term and, optionally, how the speaker says it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppTerm {
    /// The spelling to write.
    pub term: String,
    /// The spoken form, when different from the spelling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spoken: Option<String>,
}

/// One entry in a caller-ranked vocabulary list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RankedTerm {
    /// An explicit term supplied by the embedding application.
    Term(AppTerm),
    /// Marker where the user's live glossary (`vocabulary.txt` + `learned.txt`
    /// under `VocabularyOrder`) is spliced in.
    UserVocabulary,
}

fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

fn normalize_app_term(app: AppTerm, seen: &mut HashSet<String>) -> Option<AppTerm> {
    if seen.len() == MAX_TERMS {
        return None;
    }
    let term = clean(&app.term);
    if term.is_empty() || term.chars().count() > MAX_CHARS {
        return None;
    }
    let lowered = term.to_lowercase();
    if seen.contains(&lowered) {
        return None;
    }
    let spoken = app.spoken.map(|s| clean(&s)).filter(|s| {
        !s.is_empty()
            && s.chars().count() <= MAX_CHARS
            && !s.contains(['(', ')'])
            && s.to_lowercase() != lowered
    });
    let _inserted = seen.insert(lowered);
    Some(AppTerm { term, spoken })
}

/// Cleans forms, keeps the first case-insensitive spelling and limits the list
/// to [`MAX_TERMS`].
#[must_use]
pub fn normalize(terms: Vec<AppTerm>) -> Vec<AppTerm> {
    let mut seen = HashSet::new();
    terms
        .into_iter()
        .filter_map(|app| normalize_app_term(app, &mut seen))
        .collect()
}

/// Cleans a caller-ranked list, keeping at most [`MAX_TERMS`] unique valid
/// explicit [`AppTerm`] entries while preserving [`RankedTerm::UserVocabulary`]
/// marker positions (including markers appearing beyond the explicit limit).
#[must_use]
pub fn normalize_ranked(terms: Vec<RankedTerm>) -> Vec<RankedTerm> {
    let mut seen = HashSet::new();
    let mut kept = Vec::new();
    for entry in terms {
        match entry {
            RankedTerm::Term(app) => {
                if let Some(clean_app) = normalize_app_term(app, &mut seen) {
                    kept.push(RankedTerm::Term(clean_app));
                }
            }
            RankedTerm::UserVocabulary => kept.push(RankedTerm::UserVocabulary),
        }
    }
    kept
}
