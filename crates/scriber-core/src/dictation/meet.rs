//! A meeting in the session ([`Action::RecordMeeting`]): the system audio
//! started and stopped beside the microphone, its segments kept apart
//! ([`store::others_path`]), and the notes written for the meeting's library
//! entry as a redo ([`Action::WriteNotes`]) when it is archived, or again on
//! request.

use std::collections::BTreeMap;

use super::{Dictation, DictationError, Job, Work, log};
use crate::audio::{decode_wav, duration_ms};
use crate::cleanup;
use crate::library;
use crate::meeting::{self, NOTES_FILE, Track};
use crate::model::{Action, EntryKind, EntryState, Phase};
use crate::ports::Ports;
use crate::settings;
use crate::store;

/// Why a cleanup job did nothing, when there is no cleanup model.
const NO_BACKEND: &str = "no cleanup backend is attached";

/// A [`store::MICROPHONE_LOG`] line for the system audio's start.
#[derive(serde::Serialize)]
struct OthersLine<'a> {
    event: &'static str,
    started: Option<&'a str>,
    outcome: &'static str,
    error: Option<String>,
}

/// A notes job's work: the cleanup backend's answer to `text` under
/// [`meeting::PROMPT`], with the cleanup model the settings name.
pub(super) fn notes(text: &str, ports: &Ports<'_>) -> Result<Option<cleanup::Reply>, String> {
    let cleaner = ports.cleaner.ok_or(NO_BACKEND)?;
    let model = settings::load(ports.files).cleanup_model;
    cleaner
        .notes(&model, meeting::PROMPT, text)
        .map(|answer| Some(cleanup::Reply::new(answer)))
        .map_err(|e| e.to_string())
}

/// [`Action::CopyNotes`]: puts meeting entry `id`'s notes on the clipboard.
///
/// # Errors
///
/// [`DictationError::NotInLibrary`]: the library is off or lists no such
/// entry; [`DictationError::NoNotes`]: it has no notes;
/// [`DictationError::Clipboard`]: the clipboard cannot be written.
pub(super) fn copy_notes(id: &str, ports: &Ports<'_>) -> Result<(), DictationError> {
    let entry = ports
        .library
        .and_then(|_| library::entry(ports.files, id))
        .ok_or(DictationError::NotInLibrary)?;
    let notes = entry.notes.ok_or(DictationError::NoNotes)?;
    ports
        .clipboard
        .write(&notes)
        .map_err(DictationError::Clipboard)
}

/// Each segment of a meeting stored in the data folder: its track and where
/// it starts (the length of the track's segments before it), for a relaunch.
/// A segment that cannot be read counts as empty.
pub(super) fn stored_tracks(ports: &Ports<'_>) -> BTreeMap<u32, (Track, u64)> {
    let mut tracks = BTreeMap::new();
    for track in [Track::You, Track::Others] {
        let indexes = match track {
            Track::You => store::stored(ports.files),
            Track::Others => store::stored_others(ports.files),
        };
        let mut start = 0_u64;
        for index in indexes.unwrap_or_default() {
            let _: Option<(Track, u64)> = tracks.insert(index, (track, start));
            let samples = ports
                .files
                .read(&store::track_path(track, index))
                .ok()
                .and_then(|bytes| decode_wav(&bytes).ok())
                .map_or(0, |s| s.len());
            start = start.saturating_add(duration_ms(samples));
        }
    }
    tracks
}

impl Dictation {
    /// Record meeting: Record, with the system audio as a second track. The
    /// session is marked a meeting on disk ([`store::MEETING`]) first. When
    /// the system audio will not start, the meeting records the microphone
    /// alone and the snapshot says why ([`meeting::others_not_captured`]).
    ///
    /// # Errors
    ///
    /// [`DictationError::NoMeetings`]: there is no system audio port;
    /// otherwise Record's.
    pub(super) fn record_meeting(&mut self, ports: &Ports<'_>) -> Result<(), DictationError> {
        self.allow(Action::RecordMeeting, &[Phase::Ready])?;
        if ports.system_audio.is_none() {
            return Err(DictationError::NoMeetings);
        }
        self.meeting = true;
        if let Err(e) = self.record_as(Action::RecordMeeting, ports) {
            self.meeting = false;
            return Err(e);
        }
        // Losing it only means a relaunch sees a dictation.
        let _marked = ports.files.write(store::MEETING, b"meeting\n");
        self.start_others(ports);
        Ok(())
    }

    /// In a meeting, starts the system audio with the meeting's split; a
    /// failure is kept for the snapshot and logged, and the meeting goes on.
    pub(super) fn start_others(&mut self, ports: &Ports<'_>) {
        let Some(system) = ports.system_audio.filter(|_| self.meeting) else {
            return;
        };
        let split = meeting::split_ms(settings::load(ports.files).silence_split_ms);
        // The microphone keeps the meeting's time: the system audio's next
        // part starts where the microphone's does.
        self.others_ms = self.recorded_ms;
        let started = system.start("", split);
        self.others_on = started.is_ok();
        self.others_error = started
            .as_ref()
            .err()
            .map(|e| meeting::others_not_captured(&e.to_string()));
        log(
            ports,
            &OthersLine {
                event: "others",
                started: self.started.as_deref(),
                outcome: if self.others_on { "opened" } else { "failed" },
                error: started.err().map(|e| e.to_string()),
            },
        );
    }

    /// Stops the system audio, when it is capturing, and queues what it
    /// captured as an "Others" segment. A failure loses that part and says
    /// so.
    pub(super) fn close_others(&mut self, ports: &Ports<'_>) {
        let Some(system) = ports.system_audio.filter(|_| self.others_on) else {
            return;
        };
        self.others_on = false;
        match system.stop() {
            Ok(captured) => {
                let job = self.close_captured(&captured, "stop", Track::Others, ports);
                self.queue(vec![job], ports);
            }
            Err(e) => {
                self.others_error = Some(meeting::others_not_captured(&e.to_string()));
            }
        }
    }

    /// Once a meeting is archived as entry `id`: its notes job, when a
    /// cleanup backend is attached and no other redo runs; otherwise the
    /// notice says why there are none.
    pub(super) fn notes_after_meeting(&mut self, id: &str, ports: &Ports<'_>) -> Option<Job> {
        if ports.cleaner.is_none() {
            self.notice = Some(format!("{} {}", meeting::SAVED, meeting::NOTES_NEED));
            self.say(id, EntryState::Failed, meeting::NOTES_NEED.to_string());
            return None;
        }
        if self.redo.is_some() {
            self.notice = Some(format!("{} {}", meeting::SAVED, meeting::NOTES_LATER));
            return None;
        }
        self.notice = Some(meeting::SAVED_WRITING.to_string());
        Some(self.notes_job(id, self.text.clone(), ports))
    }

    /// Starts the notes redo of entry `id` from its transcript `text`.
    fn notes_job(&mut self, id: &str, text: String, ports: &Ports<'_>) -> Job {
        let token = self.start_redo(id, text.clone(), None, meeting::WRITING_NOTES, ports);
        Job(Work::EntryNotes { token, text })
    }

    /// [`Action::WriteNotes`]: writes meeting entry `id`'s notes again from
    /// its transcript, as a job.
    ///
    /// # Errors
    ///
    /// [`Self::may_redo`]'s; [`DictationError::NotAMeeting`]: the entry is a
    /// dictation; [`DictationError::NoNotesBackend`]: there is no cleanup
    /// backend.
    pub(super) fn write_notes(
        &mut self,
        id: &str,
        ports: &Ports<'_>,
    ) -> Result<Job, DictationError> {
        self.may_redo(Action::WriteNotes, id, ports)?;
        let entry = library::entry(ports.files, id).ok_or(DictationError::NotInLibrary)?;
        if entry.kind != EntryKind::Meeting {
            return Err(DictationError::NotAMeeting);
        }
        if ports.cleaner.is_none() {
            return Err(DictationError::NoNotesBackend);
        }
        let text = library::transcript(ports.files, id).ok_or(DictationError::NotInLibrary)?;
        Ok(self.notes_job(id, text, ports))
    }

    /// A notes job's outcome: notes the reply holds ([`meeting::accept`])
    /// are written as the entry's [`NOTES_FILE`] and the library revision is
    /// bumped; a failure or a reply that is not notes changes nothing and
    /// says why.
    pub(super) fn noted(
        &mut self,
        token: u64,
        result: Result<Option<cleanup::Reply>, String>,
        ports: &Ports<'_>,
    ) {
        let Some(redo) = self.take_redo(token, ports) else {
            return;
        };
        let id = redo.id.as_str();
        let notes = result.and_then(|reply| {
            meeting::accept(&reply.unwrap_or_default().transcript).map_err(str::to_string)
        });
        let written = notes.and_then(|notes| {
            library::save_text(ports.files, id, NOTES_FILE, &notes).map_err(|e| e.to_string())
        });
        match written {
            Ok(()) => {
                self.bump_library();
                self.say(id, EntryState::Done, meeting::NOTES_WRITTEN.to_string());
            }
            Err(why) => self.say(id, EntryState::Failed, meeting::notes_failed(&why)),
        }
    }
}
