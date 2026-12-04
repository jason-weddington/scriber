//! Transcript tools for saved recordings: editing a library entry's
//! transcript ([`Action::EditEntry`]), cleaning it up again
//! ([`Action::CleanEntry`]) or transcribing its kept audio again
//! ([`Action::TranscribeEntry`]) as background jobs, and the word-level
//! changes from Whisper's text to a transcript ([`Action::ShowChanges`]).
//!
//! A redo is apart from the session: its jobs carry a token of their own
//! (`Mark::EntryTranscribe`, `Mark::EntryCleanup`) and their outcomes
//! never touch the phase, the slots or the session's learned terms. At most
//! one redo runs at a time; its result is written into the entry under the
//! session lock when its outcome lands, and only while the library still
//! lists the entry, so a delete made meanwhile wins and nothing is written.

use super::{
    Dictation, DictationError, Job, ModelLifecycle, Work, glossary, library_for, remember_terms,
};
use crate::audio::decode_wav;
use crate::cleanup;
use crate::diff;
use crate::learn;
use crate::library::{self, DECODED, RAW, entry_path};
use crate::model::{Action, Changes, EntryEdit, EntryState, EntryStatus, Phase};
use crate::ports::Ports;
use crate::settings;
use crate::shortcuts::to_glyphs;
use crate::store;
use crate::transcript::{is_silent, kept_text, trim_trailing_silence};
use crate::vocabulary;

/// [`Action::ShowChanges`]'s text for the finished session's changes.
pub const SESSION: &str = "session";

/// An edit saved.
pub const SAVED: &str = "Saved.";

/// An edit that changed nothing, so nothing was written.
pub const NO_EDIT: &str = "No changes to save.";

/// While [`Action::TranscribeEntry`]'s transcription runs.
pub const TRANSCRIBING_AGAIN: &str = "Transcribing this recording again…";

/// While a redo's cleanup runs.
pub const CLEANING_AGAIN: &str = "Cleaning up this recording with local AI…";

/// A transcription redo that finished.
pub const TRANSCRIBED_AGAIN: &str = "Transcribed again.";

/// A cleanup redo that changed the transcript.
pub const CLEANED_AGAIN: &str = "Cleaned up again.";

/// A cleanup redo whose result is the transcript as it is.
pub const CLEANUP_UNCHANGED: &str = "Cleanup changed nothing.";

/// A transcription redo that heard nothing, so nothing changed.
pub const NO_SPEECH_AGAIN: &str =
    "No speech was heard in this recording, so its transcript is unchanged.";

/// Why a redo's job read no audio: the entry keeps none.
const NO_AUDIO: &str = "it keeps no audio";

/// A transcription redo that failed, for `why`; nothing changed.
#[must_use]
pub fn transcribe_failed(why: &str) -> String {
    format!("Could not transcribe this recording again: {why}.")
}

/// A cleanup redo whose reply was not used or that failed, for `why` (the
/// rejection's label or the error); nothing changed.
#[must_use]
pub fn clean_failed(why: &str) -> String {
    format!("Could not clean up this recording again: {why}.")
}

/// A transcription redo whose cleanup was not used, for `why`: the new
/// Whisper text is kept as the transcript.
#[must_use]
pub fn cleanup_not_used(why: &str) -> String {
    format!("Transcribed again, without the local AI's cleanup: {why}.")
}

/// A redo whose result could not be written, for `why`.
#[must_use]
pub fn save_failed(why: &str) -> String {
    format!("Could not save the transcript: {why}.")
}

/// `text`, then what was learned when anything was (`Learned: X, Y.`, as
/// the session's status row says it).
#[must_use]
pub fn with_learned(text: &str, learned: &[String]) -> String {
    if learned.is_empty() {
        text.to_string()
    } else {
        format!("{text} Learned: {}.", learned.join(", "))
    }
}

/// The redo running on a library entry.
#[derive(Debug)]
pub(super) struct Redo {
    /// The entry's id.
    pub(super) id: String,
    /// Its jobs' token (`Mark::EntryTranscribe`, `Mark::EntryCleanup`).
    token: u64,
    /// The cleanup's input text and glossary, to judge its reply.
    pub(super) source: String,
    terms: Vec<String>,
    /// For a cleanup after a transcription: Whisper's new text, which is
    /// kept even when the cleanup is not used.
    whisper: Option<String>,
}

/// A redo job's work: transcribes library entry `id`'s kept audio with
/// `prompt` (only with the model already loaded under `loaded_only`) by the
/// same rules as a segment, the entry's whole audio as one segment. An
/// `audio.m4a` is decoded first ([`crate::ports::Encoder::to_wav`]) to
/// [`DECODED`], which is removed once read.
pub(super) fn heard_again(
    id: &str,
    prompt: Option<&str>,
    loaded_only: bool,
    ports: &Ports<'_>,
) -> Result<Option<cleanup::Reply>, String> {
    let samples = samples(id, ports)?;
    if is_silent(&samples) {
        return Ok(None);
    }
    let heard = trim_trailing_silence(&samples);
    let phrases = if loaded_only {
        ports.transcriber.transcribe_loaded(heard, prompt)
    } else {
        ports.transcriber.transcribe(heard, prompt)
    };
    phrases
        .map(|phrases| kept_text(heard, &phrases).map(cleanup::Reply::new))
        .map_err(|e| e.to_string())
}

/// Entry `id`'s kept audio as samples.
fn samples(id: &str, ports: &Ports<'_>) -> Result<Vec<f32>, String> {
    let lib = library_for(id, ports)?;
    let (path, decoded) = match library::audio(ports.files, id).as_deref() {
        Some("audio.wav") => (entry_path(id, "audio.wav"), false),
        Some(_) => {
            let path = entry_path(id, DECODED);
            lib.encoder
                .to_wav(&entry_path(id, "audio.m4a"), &path)
                .map_err(|e| e.to_string())?;
            (path, true)
        }
        None => return Err(NO_AUDIO.to_string()),
    };
    let bytes = ports.files.read(&path);
    if decoded {
        // Left behind, it is only a stray file in the entry's folder.
        let _removed = ports.files.remove(&path);
    }
    bytes
        .map_err(|e| e.to_string())
        .and_then(|b| decode_wav(&b).map_err(|e| e.to_string()))
        .map_err(|e| format!("its audio could not be read: {e}"))
}

/// [`DictationError::MeetingEntry`] when entry `id` is a meeting.
fn refuse_meeting(id: &str, ports: &Ports<'_>) -> Result<(), DictationError> {
    if library::entry(ports.files, id).is_some_and(|e| e.kind == crate::model::EntryKind::Meeting) {
        Err(DictationError::MeetingEntry)
    } else {
        Ok(())
    }
}

impl Dictation {
    /// Sets entry `id`'s status: in `state`, saying `text`.
    pub(super) fn say(&mut self, id: &str, state: EntryState, text: String) {
        self.entry_status = Some(EntryStatus {
            id: id.to_string(),
            state,
            text,
        });
    }

    /// [`Action::EditEntry`]: writes the edited transcript into its entry
    /// atomically (keeping the text before the first edit, or Whisper's, in
    /// `transcript.raw.txt` first when the entry keeps none), refreshes an
    /// excerpt summary, learns from the edit as Copy does and bumps the
    /// library revision. An edit that changes nothing writes nothing. Legal
    /// in every phase; the session is untouched.
    ///
    /// # Errors
    ///
    /// Each touching nothing: [`DictationError::NotInLibrary`]: the library
    /// is off or lists no such entry; [`DictationError::EntryBusy`]: a redo
    /// runs on it; [`DictationError::EditSave`]: a file cannot be written.
    pub(super) fn edit_entry(
        &mut self,
        edit: &EntryEdit,
        ports: &Ports<'_>,
    ) -> Result<(), DictationError> {
        let id = edit.id.as_str();
        let entry = ports
            .library
            .and_then(|_| library::entry(ports.files, id))
            .ok_or(DictationError::NotInLibrary)?;
        if self.redo.as_ref().is_some_and(|r| r.id == id) {
            return Err(DictationError::EntryBusy);
        }
        let before = library::transcript(ports.files, id).ok_or(DictationError::NotInLibrary)?;
        if before == edit.text {
            self.say(id, EntryState::Done, NO_EDIT.to_string());
            return Ok(());
        }
        if !entry.raw {
            library::save_text(ports.files, id, RAW, &before).map_err(DictationError::EditSave)?;
        }
        library::save_text(ports.files, id, "transcript.txt", &edit.text)
            .map_err(DictationError::EditSave)?;
        // A summary left as the old excerpt is all a failure here costs.
        let _summary = library::retranscribed(ports.files, id, &edit.text, None);
        let found = learn::candidates_with_lexicon(&before, &edit.text, ports.lexicon);
        let terms = learn::select_terms(&found);
        let learned = remember_terms(&found, &terms, Some(entry.title.as_str()), ports)
            .map(|(placed, _)| placed)
            .unwrap_or_default();
        self.bump_library();
        self.say(id, EntryState::Done, with_learned(SAVED, &learned));
        Ok(())
    }

    /// Checks that a redo (`action`) of entry `id` may start: not while
    /// dictating, only on an entry the library lists, and not while another
    /// redo runs.
    pub(super) fn may_redo(
        &self,
        action: Action,
        id: &str,
        ports: &Ports<'_>,
    ) -> Result<(), DictationError> {
        if matches!(
            self.phase,
            Phase::Recording | Phase::Paused | Phase::Transcribing
        ) {
            return Err(DictationError::Dictating(action));
        }
        if ports.library.is_none() || !library::listed(ports.files, id) {
            return Err(DictationError::NotInLibrary);
        }
        if self.redo.is_some() {
            return Err(DictationError::EntryBusy);
        }
        Ok(())
    }

    /// Starts a redo of entry `id` saying `text` in its status, and answers
    /// its token.
    pub(super) fn start_redo(
        &mut self,
        id: &str,
        source: String,
        whisper: Option<String>,
        text: &str,
        ports: &Ports<'_>,
    ) -> u64 {
        self.redos = self.redos.wrapping_add(1);
        let mut terms = glossary(self.vocabulary_order, ports);
        terms.truncate(cleanup::MAX_TERMS);
        self.redo = Some(Redo {
            id: id.to_string(),
            token: self.redos,
            source,
            terms,
            whisper,
        });
        self.say(id, EntryState::Working, text.to_string());
        self.redos
    }

    /// The cleanup job for the redo just started.
    fn cleanup_job(&self, token: u64) -> Job {
        let (text, terms) = self
            .redo
            .as_ref()
            .map(|r| (r.source.clone(), r.terms.clone()))
            .unwrap_or_default();
        Job(Work::EntryCleanup { token, text, terms })
    }

    /// [`Action::CleanEntry`]: cleans up entry `id` again from Whisper's
    /// text (`transcript.raw.txt`, else the transcript) with the current
    /// glossary and cleanup model, as a job.
    ///
    /// # Errors
    ///
    /// [`DictationError::Dictating`], [`DictationError::NotInLibrary`],
    /// [`DictationError::EntryBusy`] ([`Self::may_redo`]);
    /// [`DictationError::NoCleaner`]: there is no cleanup model.
    pub(super) fn clean_entry(
        &mut self,
        id: &str,
        ports: &Ports<'_>,
    ) -> Result<Job, DictationError> {
        self.may_redo(Action::CleanEntry, id, ports)?;
        refuse_meeting(id, ports)?;
        if ports.cleaner.is_none() {
            return Err(DictationError::NoCleaner);
        }
        let source = library::raw(ports.files, id)
            .or_else(|| library::transcript(ports.files, id))
            .ok_or(DictationError::NotInLibrary)?;
        let token = self.start_redo(id, source, None, CLEANING_AGAIN, ports);
        Ok(self.cleanup_job(token))
    }

    /// [`Action::TranscribeEntry`]: transcribes entry `id`'s kept audio
    /// again with the current glossary's prompt, as a job; its outcome
    /// cleans it up when cleanup is on.
    ///
    /// # Errors
    ///
    /// [`Self::may_redo`]'s; the model is missing or downloading (in
    /// [`ModelLifecycle::Managed`] mode, also not loaded);
    /// [`DictationError::NoAudio`]: the entry keeps no audio.
    pub(super) fn transcribe_entry(
        &mut self,
        id: &str,
        ports: &Ports<'_>,
    ) -> Result<Job, DictationError> {
        self.may_redo(Action::TranscribeEntry, id, ports)?;
        refuse_meeting(id, ports)?;
        let managed = self.lifecycle == ModelLifecycle::Managed;
        if managed {
            self.ensure_managed_speech_ready(ports)?;
        } else {
            self.ensure_model_installed(ports)?;
        }
        if library::audio(ports.files, id).is_none() {
            return Err(DictationError::NoAudio);
        }
        let token = self.start_redo(id, String::new(), None, TRANSCRIBING_AGAIN, ports);
        let prompt = vocabulary::prompt_with_app_ordered(
            self.vocabulary_order,
            &[],
            &glossary(self.vocabulary_order, ports),
        );
        Ok(Job(Work::EntryTranscribe {
            token,
            id: id.to_string(),
            prompt: Some(prompt),
            loaded_only: managed,
        }))
    }

    /// The redo with `token`, taken (it is over), while the library still
    /// lists its entry; a redo whose entry went says so and is dropped.
    pub(super) fn take_redo(&mut self, token: u64, ports: &Ports<'_>) -> Option<Redo> {
        if self.redo.as_ref().is_none_or(|r| r.token != token) {
            return None;
        }
        let redo = self.redo.take()?;
        self.revision = self.revision.wrapping_add(1);
        if library::listed(ports.files, &redo.id) {
            Some(redo)
        } else {
            let gone = DictationError::NotInLibrary.to_string();
            self.say(&redo.id, EntryState::Failed, gone);
            None
        }
    }

    /// A transcription redo's outcome: with cleanup on (and a model) the
    /// new text goes to the cleanup model as the redo's next job; otherwise
    /// it is written into the entry. Silence or a failure changes nothing.
    pub(super) fn heard_entry(
        &mut self,
        token: u64,
        result: Result<Option<cleanup::Reply>, String>,
        ports: &Ports<'_>,
    ) {
        let Some(redo) = self.take_redo(token, ports) else {
            return;
        };
        let id = redo.id;
        let whisper = match result {
            Err(e) => {
                self.say(&id, EntryState::Failed, transcribe_failed(&e));
                return;
            }
            Ok(None) => {
                self.say(&id, EntryState::Failed, NO_SPEECH_AGAIN.to_string());
                return;
            }
            Ok(Some(reply)) => reply.transcript,
        };
        if ports.cleaner.is_some() && settings::load(ports.files).cleanup {
            let next = self.start_redo(&id, whisper.clone(), Some(whisper), CLEANING_AGAIN, ports);
            let job = self.cleanup_job(next);
            self.queue(vec![job], ports);
        } else {
            let done = (TRANSCRIBED_AGAIN, &[][..]);
            self.redone(&id, Some(&whisper), &whisper, cleanup::OFF, done, ports);
        }
        self.refresh_changes(ports);
    }

    /// A cleanup redo's outcome, judged like the session's
    /// ([`cleanup::accept_reply_with_lexicon`], learning its terms): kept, it
    /// is written into the entry; not kept, nothing changes, except after a
    /// transcription redo, whose Whisper text is written instead.
    pub(super) fn cleaned_entry(
        &mut self,
        token: u64,
        result: Result<Option<cleanup::Reply>, String>,
        ports: &Ports<'_>,
    ) {
        let Some(redo) = self.take_redo(token, ports) else {
            return;
        };
        let verdict = result.and_then(|reply| {
            cleanup::accept_reply_with_lexicon(
                &redo.source,
                &reply.unwrap_or_default(),
                &redo.terms,
                &[],
                ports.lexicon,
            )
            .map_err(|r| r.label().to_string())
        });
        let id = redo.id.as_str();
        match (verdict, redo.whisper.as_deref()) {
            (Ok((clean, learned)), whisper) => {
                let title = library::entry(ports.files, id).map(|e| e.title);
                let learned = remember_terms(&learned, &learned, title.as_deref(), ports)
                    .map(|(placed, _)| placed)
                    .unwrap_or_default();
                let label = if clean == redo.source {
                    cleanup::UNCHANGED
                } else {
                    cleanup::CLEANED
                };
                let done = if whisper.is_some() {
                    TRANSCRIBED_AGAIN
                } else {
                    CLEANED_AGAIN
                };
                self.redone(id, whisper, &clean, label, (done, &learned), ports);
            }
            (Err(why), Some(whisper)) => {
                let done = cleanup_not_used(&why);
                self.redone(
                    id,
                    Some(whisper),
                    whisper,
                    cleanup::FAILED,
                    (&done, &[]),
                    ports,
                );
            }
            (Err(why), None) => {
                self.say(id, EntryState::Failed, clean_failed(&why));
            }
        }
        self.refresh_changes(ports);
    }

    /// Writes a redo's result `text` (after the shortcut glyphs and the
    /// learned spellings, as a finished session's) into entry `id`, saying
    /// `done` ([`with_learned`] its sentence and the terms learned):
    /// `transcript.raw.txt` first (Whisper's new text `whisper` after a
    /// transcription; after a cleanup the transcript as it was, when the
    /// entry keeps no raw text yet), then `transcript.txt`, then entry.json's
    /// `cleanup` outcome `label` (and an excerpt summary); bumps the library
    /// revision. A cleanup whose result is the transcript as it is writes
    /// nothing and says [`CLEANUP_UNCHANGED`].
    fn redone(
        &mut self,
        id: &str,
        whisper: Option<&str>,
        text: &str,
        label: &str,
        (done, learned): (&str, &[String]),
        ports: &Ports<'_>,
    ) {
        let files = ports.files;
        let text = learn::enforce(&to_glyphs(text), &store::learned(files).unwrap_or_default());
        let current = library::transcript(files, id);
        if whisper.is_none() && current.as_deref() == Some(text.as_str()) {
            let said = with_learned(CLEANUP_UNCHANGED, learned);
            self.say(id, EntryState::Done, said);
            return;
        }
        let keeps_raw = library::entry(files, id).is_some_and(|e| e.raw);
        let raw = match whisper {
            Some(whisper) => Some(whisper.to_string()),
            None if keeps_raw => None,
            None => current,
        };
        let written = raw
            .map_or(Ok(()), |raw| library::save_text(files, id, RAW, &raw))
            .and_then(|()| library::save_text(files, id, "transcript.txt", &text));
        if let Err(e) = written {
            self.say(id, EntryState::Failed, save_failed(&e.to_string()));
            return;
        }
        // A summary left as the old excerpt is all a failure here costs.
        let _entry = library::retranscribed(files, id, &text, Some(label));
        self.bump_library();
        self.say(id, EntryState::Done, with_learned(done, learned));
    }

    /// [`Action::ShowChanges`]: keeps the changes for `target` (an entry's
    /// id, or [`SESSION`]) up to date in the snapshot, or none for `""`.
    ///
    /// # Errors
    ///
    /// [`Self::changes_for`]'s, changing nothing.
    pub(super) fn show_changes(
        &mut self,
        target: &str,
        ports: &Ports<'_>,
    ) -> Result<(), DictationError> {
        self.changes = if target.is_empty() {
            None
        } else {
            Some(self.changes_for(target, ports)?)
        };
        Ok(())
    }

    /// Recomputes the changes shown, which go when they can no longer be
    /// computed (the session left finished, the entry went).
    pub(super) fn refresh_changes(&mut self, ports: &Ports<'_>) {
        if let Some(target) = self.changes.as_ref().map(|c| c.id.clone()) {
            self.changes = self.changes_for(&target, ports).ok();
        }
    }

    /// The word-level changes ([`diff::diff`]) from Whisper's text to the
    /// transcript: the finished session's (`rawText` to `text`) for
    /// [`SESSION`], else library entry `target`'s (`transcript.raw.txt` to
    /// `transcript.txt`).
    ///
    /// # Errors
    ///
    /// [`DictationError::NoRaw`]: the session is not finished or has no
    /// Whisper text (after a relaunch), or the entry keeps none;
    /// [`DictationError::NotInLibrary`]: the library is off or lists no such
    /// entry.
    fn changes_for(&self, target: &str, ports: &Ports<'_>) -> Result<Changes, DictationError> {
        let (from, to) = if target == SESSION {
            match (&self.raw, self.phase) {
                (Some(raw), Phase::Finished) => (raw.clone(), self.text.clone()),
                _ => return Err(DictationError::NoRaw),
            }
        } else {
            if ports.library.is_none() || !library::listed(ports.files, target) {
                return Err(DictationError::NotInLibrary);
            }
            let raw = library::raw(ports.files, target).ok_or(DictationError::NoRaw)?;
            let text =
                library::transcript(ports.files, target).ok_or(DictationError::NotInLibrary)?;
            (raw, text)
        };
        Ok(Changes {
            id: target.to_string(),
            parts: diff::diff(&from, &to),
        })
    }
}
