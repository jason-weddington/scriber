//! The vocabulary editor: the glossary's and the learned list's terms in
//! [`crate::model::Snapshot::vocabulary_view`] while it is open
//! ([`Action::OpenVocabulary`]), and adding, removing and promoting terms
//! ([`Action::AddTerm`], [`Action::RemoveTerm`], [`Action::PromoteTerm`])
//! by the rules in [`crate::vocabulary_edit`].
//!
//! Both files are written atomically (`<path>.partial`, then renamed). An
//! edit made in Ready, before the session's first Record, reads the
//! glossary again for that recording, as New does; otherwise the next New
//! reads it. A learned term removed (or promoted) is also dropped from the
//! terms the last learning Copy added and from the list Undo learning would
//! restore, so Undo never writes it back; a learned term added is kept in
//! that list too.

use super::{Dictation, DictationError};
use crate::model::{Action, Phase, TermAdd, TermList, TermRemove, VocabularyView};
use crate::ports::Ports;
use crate::store;
use crate::vocabulary_edit::{self, TermError};

/// The two lists as the files hold them now.
fn view(ports: &Ports<'_>) -> VocabularyView {
    VocabularyView {
        vocabulary: vocabulary_edit::entries(&store::vocabulary(ports.files).unwrap_or_default()),
        learned: store::learned(ports.files).unwrap_or_default(),
    }
}

/// The glossary's text, `""` when it cannot be read.
fn glossary_text(ports: &Ports<'_>) -> Result<String, DictationError> {
    store::vocabulary_text(ports.files).ok_or(DictationError::Term(TermError::NotText(
        TermList::Vocabulary,
    )))
}

/// The learned list, empty when it cannot be read.
fn learned_list(ports: &Ports<'_>) -> Result<Vec<String>, DictationError> {
    store::learned(ports.files).ok_or(DictationError::Term(TermError::NotText(TermList::Learned)))
}

/// Writes the glossary.
fn save_glossary(text: &str, ports: &Ports<'_>) -> Result<(), DictationError> {
    store::save_vocabulary(ports.files, text)
        .map_err(|e| DictationError::TermSave(TermList::Vocabulary, e))
}

/// Writes the learned list.
fn save_learned(list: &[String], ports: &Ports<'_>) -> Result<(), DictationError> {
    store::save_learned(ports.files, list)
        .map_err(|e| DictationError::TermSave(TermList::Learned, e))
}

impl Dictation {
    /// [`Action::OpenVocabulary`] and [`Action::CloseVocabulary`]: shows or
    /// hides the editor's lists (filled by [`Self::refresh_vocabulary`]).
    pub(super) fn show_vocabulary(&mut self, open: bool) {
        self.vocabulary_view = open.then(VocabularyView::default);
    }

    /// Reads the editor's lists again while it is open.
    pub(super) fn refresh_vocabulary(&mut self, ports: &Ports<'_>) {
        if self.vocabulary_view.is_some() {
            self.vocabulary_view = Some(view(ports));
        }
    }

    /// [`Action::AddTerm`]: adds the checked term to the end of the glossary
    /// (with its spoken form) or the head of the learned list.
    ///
    /// # Errors
    ///
    /// The term breaks a rule ([`crate::vocabulary_edit::check`]) or is
    /// already in the list; a spoken form for the learned list; a file is
    /// not UTF-8 or cannot be written.
    pub fn add_term(&mut self, add: &TermAdd, ports: &Ports<'_>) -> Result<(), DictationError> {
        match add.list {
            TermList::Vocabulary => {
                let entry = vocabulary_edit::check(&add.term, &add.spoken)?;
                let text = vocabulary_edit::add(&glossary_text(ports)?, &entry)?;
                save_glossary(&text, ports)?;
            }
            TermList::Learned => {
                if !add.spoken.is_empty() {
                    return Err(DictationError::BadRequest(Action::AddTerm));
                }
                let term = vocabulary_edit::check(&add.term, "")?.term;
                let glossary = vocabulary_edit::entries(&glossary_text(ports)?);
                let list = vocabulary_edit::add_learned(&learned_list(ports)?, &term, &glossary)?;
                save_learned(&list, ports)?;
                if let Some(prior) = &mut self.undo
                    && let Ok(kept) = vocabulary_edit::add_learned(prior, &term, &glossary)
                {
                    *prior = kept;
                }
            }
        }
        self.vocabulary_changed(ports);
        Ok(())
    }

    /// [`Action::RemoveTerm`]: removes the term's line from the glossary, or
    /// the term from the learned list (and from the session's memory of it).
    ///
    /// # Errors
    ///
    /// The list does not hold it; a file is not UTF-8 or cannot be written.
    pub fn remove_term(
        &mut self,
        remove: &TermRemove,
        ports: &Ports<'_>,
    ) -> Result<(), DictationError> {
        match remove.list {
            TermList::Vocabulary => {
                let text = vocabulary_edit::remove(&glossary_text(ports)?, &remove.term)?;
                save_glossary(&text, ports)?;
            }
            TermList::Learned => {
                let list = vocabulary_edit::remove_learned(&learned_list(ports)?, &remove.term)?;
                save_learned(&list, ports)?;
                self.forget(&remove.term);
            }
        }
        self.vocabulary_changed(ports);
        Ok(())
    }

    /// [`Action::PromoteTerm`]: adds the learned `term` to the end of the
    /// glossary, then removes it from the learned list.
    ///
    /// # Errors
    ///
    /// The learned list does not hold it; it breaks a rule or the glossary
    /// holds it ignoring case; a file is not UTF-8 or cannot be written
    /// (when the learned list cannot be, the glossary already holds it).
    pub fn promote_term(&mut self, term: &str, ports: &Ports<'_>) -> Result<(), DictationError> {
        let list = vocabulary_edit::remove_learned(&learned_list(ports)?, term)?;
        let entry = vocabulary_edit::check(term, "")?;
        let text = vocabulary_edit::add(&glossary_text(ports)?, &entry)?;
        save_glossary(&text, ports)?;
        self.vocabulary_changed(ports);
        save_learned(&list, ports)?;
        self.forget(term);
        Ok(())
    }

    /// Drops `term` from the terms the last learning Copy added and from
    /// the list Undo learning would restore.
    fn forget(&mut self, term: &str) {
        let lowered = term.to_lowercase();
        self.learned.retain(|t| t.to_lowercase() != lowered);
        if let Some(prior) = &mut self.undo {
            prior.retain(|t| t.to_lowercase() != lowered);
        }
    }

    /// After a list changed: a Ready session reads its glossary again, so
    /// its first Record uses the edit.
    fn vocabulary_changed(&mut self, ports: &Ports<'_>) {
        if self.phase == Phase::Ready {
            self.read_glossary(ports);
        }
    }
}
