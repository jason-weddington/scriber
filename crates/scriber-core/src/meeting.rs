//! Meetings ([`crate::model::Action::RecordMeeting`]): the microphone ("You")
//! and the Mac's system audio ("Others", the remote voices that never reach
//! the microphone through earphones) recorded as two tracks, each segmented
//! at its own silences and transcribed apart, then merged into one
//! transcript of labelled turns in time order; and the notes the cleanup
//! backend writes from it ([`PROMPT`], [`accept`]).

use crate::transcript::SEGMENT_SEPARATOR;

/// The silence split a meeting uses when the setting is off: segments must
/// close while a meeting goes on, so its audio goes to disk as it records and
/// its turns can be put in order.
pub const MEETING_SPLIT_MS: u64 = 1_000;

/// The silence split for a meeting: the setting, or [`MEETING_SPLIT_MS`]
/// when it is 0 (off).
#[must_use]
pub fn split_ms(setting: u64) -> u64 {
    if setting == 0 {
        MEETING_SPLIT_MS
    } else {
        setting
    }
}

/// Which track a meeting's segment came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Track {
    /// The microphone: the person recording.
    You,
    /// The system audio: everyone else on the call.
    Others,
}

impl Track {
    /// The turn's label in the transcript.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::You => "You",
            Self::Others => "Others",
        }
    }
}

/// One transcribed segment of a meeting: its track, where it starts in its
/// track (milliseconds from the meeting's start, pauses left out) and its
/// text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part<'a> {
    /// The track it came from.
    pub track: Track,
    /// Where it starts, in milliseconds of recorded time.
    pub start_ms: u64,
    /// What was heard.
    pub text: &'a str,
}

/// The meeting's transcript: the parts ordered by start (a tie goes to
/// "You"), the empty ones dropped, consecutive parts of one track joined by
/// a space into one turn, and each turn written as `You: …` or `Others: …`,
/// a blank line between turns.
#[must_use]
pub fn transcript(mut parts: Vec<Part<'_>>) -> String {
    parts.sort_by_key(|p| (p.start_ms, p.track));
    let mut turns: Vec<(Track, String)> = Vec::new();
    for part in parts {
        let text = part.text.trim();
        if text.is_empty() {
            continue;
        }
        match turns.last_mut() {
            Some((track, said)) if *track == part.track => {
                said.push(' ');
                said.push_str(text);
            }
            _ => turns.push((part.track, text.to_string())),
        }
    }
    turns
        .iter()
        .map(|(track, said)| format!("{}: {said}", track.label()))
        .collect::<Vec<_>>()
        .join(SEGMENT_SEPARATOR)
}

/// The two tracks played together: sample by sample their sum, clamped to
/// -1..1, as long as the longer one.
#[must_use]
pub fn mix(you: &[f32], others: &[f32]) -> Vec<f32> {
    let len = you.len().max(others.len());
    (0..len)
        .map(|i| {
            let a = you.get(i).copied().unwrap_or_default();
            let b = others.get(i).copied().unwrap_or_default();
            (a + b).clamp(-1.0, 1.0)
        })
        .collect()
}

/// System Settings at Privacy & Security, Screen & System Audio Recording,
/// where the user lets Scriber hear other apps
/// ([`crate::model::Action::OpenAudioCapture`]).
pub const AUDIO_CAPTURE_PANE: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";

/// The status when the system audio could not start, for `why`: the meeting
/// records the microphone alone.
#[must_use]
pub fn others_not_captured(why: &str) -> String {
    format!("Others' voices are not being captured: {why}. Only your microphone is recording.")
}

/// Why the others' voices were not captured, once a meeting whose system
/// audio held nothing but exact zeros finishes: what a denied System Audio
/// Recording permission delivers (and a call where nobody else made a
/// sound).
pub const OTHERS_SILENT: &str = "Others' voices were not captured: the system audio was silent the whole meeting. If you were on a call, let Scriber record system audio in System Settings.";

/// The notice when a meeting finishes and its notes are being written.
pub const SAVED_WRITING: &str = "Meeting saved. Writing the notes…";

/// Why a finished meeting's notes wait: another recording is being redone.
pub const NOTES_LATER: &str = "Write its notes once the other recording is done.";

/// The system audio's name, as the microphone log gives it.
pub const SYSTEM_AUDIO: &str = "System audio";

/// The notice when a meeting finishes and no notes can be written.
pub const SAVED: &str = "Meeting saved.";

/// While the notes are being written.
pub const WRITING_NOTES: &str = "Writing the meeting notes…";

/// The notes were written.
pub const NOTES_WRITTEN: &str = "Notes written.";

/// Why there are no notes when no cleanup backend can write them.
pub const NOTES_NEED: &str = "Notes need the local AI (Ollama) or Claude; the transcript is saved.";

/// The notes could not be written, for `why`.
#[must_use]
pub fn notes_failed(why: &str) -> String {
    format!("Could not write the notes: {why}. {NOTES_NEED}")
}

/// The notes' file in a meeting's library folder.
pub const NOTES_FILE: &str = "notes.md";

/// The four sections the notes hold, in order.
pub const SECTIONS: [&str; 4] = [SUMMARY, "Decisions", "Action items", "Open questions"];

/// The section the notes must have.
const SUMMARY: &str = "Summary";

/// The system prompt for the notes; the request is the transcript itself.
pub const PROMPT: &str = "You write meeting notes from a transcript. Each turn starts with \"You:\" (the person who recorded the meeting) or \"Others:\" (everyone else on the call, possibly several people). Write Markdown with exactly these four sections, in this order, each a level-2 heading: \"## Summary\", \"## Decisions\", \"## Action items\", \"## Open questions\". Summary: two to five plain sentences. Decisions, Action items and Open questions: bulleted lists, one \"- \" line per item; start an action item with its owner and a colon when the transcript says who will do it (\"- Priya: send the draft by Friday\"), else write just the task. Write \"- None.\" under a section with nothing in it. Use only what the transcript says: never invent names, dates, numbers or decisions. No preamble, no closing remarks, no other headings, no HTML.";

/// Why a reply was not used as the notes.
pub const NOT_NOTES: &str = "the reply was not meeting notes";

/// The notes in the model's `reply`: trimmed, an outer code fence (three
/// backticks, bare or tagged `markdown` or `md`) removed, line endings made
/// `\n`, ending in one newline. A reply with no heading line naming the summary (`# Summary` at
/// any level, any case) is not notes.
///
/// # Errors
///
/// [`NOT_NOTES`]: the reply has no summary heading.
pub fn accept(reply: &str) -> Result<String, &'static str> {
    let text = reply.replace("\r\n", "\n");
    let mut text = text.trim();
    if let Some(rest) = text.strip_prefix("```")
        && let Some((tag, body)) = rest.split_once('\n')
        && ["", "markdown", "md"].contains(&tag.trim().to_lowercase().as_str())
        && let Some(inner) = body.trim_end().strip_suffix("```")
    {
        text = inner.trim();
    }
    let summary = text.lines().any(|line| {
        let heading = line.trim_start_matches('#');
        heading.len() < line.len() && heading.trim().eq_ignore_ascii_case(SUMMARY)
    });
    if summary {
        Ok(format!("{text}\n"))
    } else {
        Err(NOT_NOTES)
    }
}
