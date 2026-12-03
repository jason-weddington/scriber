//! The recording library: every finished session with a transcript, kept in
//! `library/<id>/` in the data folder.
//!
//! ```text
//! library/20261026-140309/entry.json          {"id","title","summary","summary_source","cleanup",["cleanup_error",]"duration_ms"[,"summary_model"]}
//! library/20261026-140309/transcript.txt      the transcript
//! library/20261026-140309/transcript.raw.txt  Whisper's transcript as spoken, when an accepted cleanup or the shortcut glyphs changed the text
//! library/20261026-140309/cleanup.reply.txt   the rejected reply's `transcript` field as the adapter returned it (after its `</think>` cut)
//! library/20261026-140309/context.json        the embedder's turns, context terms and app terms, when it supplied turns or app terms
//! library/20261026-140309/segments/segment-NNNN.wav  with keep_segments on: each part's WAV exactly as stored; a segment that cannot be kept is reported in `keep_error` and never fails the archive
//! library/20261026-140309/audio.m4a          the session's audio (audio.wav until encoded, or when encoding fails; [`audio`] names the one kept)
//! library-trash/20261026-140309/              an entry the user deleted, held for Undo until it goes to the Trash ([`HOLDING`])
//! ```
//!
//! An entry is named after its session's start in local time ([`title`],
//! [`base_id`]). Its summary starts as an [`excerpt`] of the transcript and
//! is replaced by the local model's one sentence ([`clean_summary`]) when
//! that arrives. Every function that takes an id treats one that is not
//! [`valid_id`] as not in the library, so an id can never reach outside it.
//! `cleanup` is the cleanup pass's outcome label ([`crate::cleanup`]) and
//! `cleanup_error` why the model failed, when it did. `summary_model` is the
//! model name sent for the summary (`""` = the engine's default), written
//! once the summary lands. A name the user gives an entry ([`rename`])
//! replaces its summary with `summary_source` `"user"`, and no later model
//! summary replaces it.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::app_terms::AppTerm;
use crate::audio::{SAMPLE_RATE, decode_wav, duration_ms, encode_wav};
use crate::meeting::{NOTES_FILE, Track, mix};
use crate::model::{EntryKind, LibraryEntry};
use crate::ports::{Files, LocalTime, PortError, fail};
use crate::store;

/// The folder that holds the library.
pub const LIBRARY: &str = "library";

/// The folder that holds deleted entries while their Undo is offered: each
/// is moved here from [`LIBRARY`] in one rename, so a folder's place is the
/// journal of its delete. It goes on to the user's Trash when the Undo
/// lapses, at the next delete, or at the next launch.
pub const HOLDING: &str = "library-trash";

/// Seconds in a day, for the automatic clearing's cutoff.
const DAY: i64 = 86_400;

/// Shown in place of a summary that has not arrived: at most this many
/// characters of the transcript, then `...`.
const EXCERPT_CHARS: usize = 30;

/// An excerpt is cut at a word break only when one is at least this far in.
const EXCERPT_MIN_CUT: usize = 20;

/// A session's start as a title: `2026-10-26 14:03:09`.
#[must_use]
pub fn title(t: &LocalTime) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    )
}

/// The entry id for a title: `2026-01-05 09:03:07` becomes
/// `20260105-090307`.
#[must_use]
pub fn base_id(title: &str) -> String {
    title
        .chars()
        .filter_map(|c| match c {
            '-' | ':' => None,
            ' ' => Some('-'),
            other => Some(other),
        })
        .collect()
}

/// Whether `s` is non-empty ASCII digits, exactly `len` of them if given.
fn digits(s: &str, len: Option<usize>) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && len.is_none_or(|n| s.len() == n)
}

/// Whether `id` names a library entry: 8 digits, `-`, 6 digits, and
/// optionally `-` and more digits (`20261026-090000-2`).
#[must_use]
pub fn valid_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('-').collect();
    match parts.as_slice() {
        [date, time] => digits(date, Some(8)) && digits(time, Some(6)),
        [date, time, n] => digits(date, Some(8)) && digits(time, Some(6)) && digits(n, None),
        _ => false,
    }
}

/// Every whitespace run as one space, trimmed.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The summary shown until the model's arrives: the transcript on one line,
/// whole when it is 30 characters or fewer; otherwise its first 30, cut at
/// the last space when that is at character 20 or later, without trailing
/// punctuation, and followed by `...`.
#[must_use]
pub fn excerpt(text: &str) -> String {
    let flat = collapse(text);
    if flat.chars().count() <= EXCERPT_CHARS {
        return flat;
    }
    let head: Vec<char> = flat.chars().take(EXCERPT_CHARS).collect();
    let cut = head
        .iter()
        .rposition(|c| *c == ' ')
        .filter(|i| *i >= EXCERPT_MIN_CUT)
        .unwrap_or(EXCERPT_CHARS);
    let kept: String = head.iter().take(cut).collect();
    let kept = kept.trim_end_matches(|c: char| c.is_whitespace() || ",;:-.".contains(c));
    format!("{kept}...")
}

/// The model's answer as a summary: on one line, without one pair of
/// surrounding straight or curly double quotes; `None` when nothing is
/// left.
#[must_use]
pub fn clean_summary(raw: &str) -> Option<String> {
    let flat = collapse(raw);
    let chars: Vec<char> = flat.chars().collect();
    let quoted = chars.len() >= 2
        && matches!(chars.first(), Some('"' | '\u{201c}'))
        && matches!(chars.last(), Some('"' | '\u{201d}'));
    let clean = if quoted {
        let inner: String = chars
            .iter()
            .skip(1)
            .take(chars.len().saturating_sub(2))
            .collect();
        inner.trim().to_string()
    } else {
        flat
    };
    (!clean.is_empty()).then_some(clean)
}

/// Where the summary in an entry came from.
const EXCERPT: &str = "excerpt";

/// The summary came from the local model.
pub(crate) const OLLAMA: &str = "ollama";

/// The summary is a name the user gave the entry ([`rename`]).
pub(crate) const USER: &str = "user";

/// Why a model summary was not written: the user named the entry first.
pub(crate) const NAMED: &str = "the user named the recording";

/// entry.json as the archive writes it, keys in this order.
#[derive(Serialize)]
struct EntryFile<'a> {
    id: &'a str,
    title: &'a str,
    summary: &'a str,
    summary_source: &'a str,
    cleanup: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cleanup_error: Option<&'a str>,
    duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'a str>,
}

/// entry.json's `kind` for a meeting; a dictation has none.
const MEETING: &str = "meeting";

/// A stored segment's path and its bytes, as read.
type Stored = (String, Result<Vec<u8>, PortError>);

/// Where a meeting's segments start: each index's track and its start in
/// milliseconds of recorded time.
pub(crate) type Starts = BTreeMap<u32, (Track, u64)>;

/// The segments `indexes` of `track` joined into one track's samples (a
/// segment that cannot be read or decoded is left out), and each segment's
/// path and bytes, for keeping. With `starts` (the system audio's track),
/// silence goes before a segment that starts later than the samples so far
/// reach, up to `reach` samples (the microphone's track, which keeps the
/// meeting's time), so the track keeps the meeting's time where it heard
/// nothing.
fn joined(
    files: &dyn Files,
    track: Track,
    indexes: Vec<u32>,
    starts: Option<(&Starts, usize)>,
) -> (Vec<f32>, Vec<Stored>) {
    let mut all = Vec::new();
    let mut parts = Vec::new();
    for index in indexes {
        let path = store::track_path(track, index);
        let bytes = files.read(&path);
        if let Some(samples) = bytes.as_ref().ok().and_then(|b| decode_wav(b).ok()) {
            if let Some(((_, start_ms), reach)) =
                starts.and_then(|(s, reach)| s.get(&index).map(|start| (start, reach)))
            {
                let at = start_ms.saturating_mul(u64::from(SAMPLE_RATE)) / 1_000;
                let at = usize::try_from(at).unwrap_or(reach).min(reach);
                all.resize(all.len().max(at), 0.0);
            }
            all.extend(samples);
        }
        parts.push((path, bytes));
    }
    (all, parts)
}

/// How the cleanup pass went, for a new entry: its outcome label
/// ([`crate::cleanup`]), Whisper's transcript when an accepted cleanup
/// or the shortcut glyphs changed the text, the rejected reply's `transcript`
/// field, and why the model failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CleanupRecord {
    pub(crate) label: &'static str,
    pub(crate) raw: Option<String>,
    pub(crate) reply: Option<String>,
    pub(crate) error: Option<String>,
}

/// The path of `name` in entry `id`'s folder.
#[must_use]
pub fn entry_path(id: &str, name: &str) -> String {
    format!("{LIBRARY}/{id}/{name}")
}

/// A finished session, as it was kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Archived {
    /// The entry's id.
    pub(crate) id: String,
    /// The audio files written, by name without `.wav` (`audio`, and for a
    /// meeting `you` and `others`), each to be encoded.
    pub(crate) audio: Vec<&'static str>,
    /// The first segment that could not be kept, when `keep_segments` was on; `None` otherwise.
    pub(crate) keep_error: Option<PortError>,
}

/// The ids already in the library, with any id-like name counted.
pub(crate) fn taken(files: &dyn Files) -> Result<BTreeSet<String>, PortError> {
    names(files, LIBRARY)
}

/// The first path segment of every name listed in `folder`.
fn names(files: &dyn Files, folder: &str) -> Result<BTreeSet<String>, PortError> {
    Ok(files
        .list(folder)?
        .iter()
        .filter_map(|name| name.split('/').next())
        .map(str::to_string)
        .collect())
}

/// The embedder's conversation turns as they stood when a recording's cleanup
/// job was built, and the context terms appended to that job's glossary.
#[derive(Debug)]
pub(crate) struct RecordedContext {
    /// The turns, oldest first, verbatim.
    pub(crate) turns: Vec<String>,
    /// The terms the turns contributed and the glossary did not already hold.
    pub(crate) terms: Vec<String>,
    /// All normalized embedder terms at finish or cleanup-job creation.
    pub(crate) app_terms: Vec<AppTerm>,
}

impl RecordedContext {
    /// Records turns and app terms; returns `None` only when both are empty.
    pub(crate) fn of(turns: &[String], terms: Vec<String>, app_terms: &[AppTerm]) -> Option<Self> {
        if turns.is_empty() && app_terms.is_empty() {
            return None;
        }
        Some(Self {
            turns: turns.to_vec(),
            terms,
            app_terms: app_terms.to_vec(),
        })
    }
}

/// `context.json`: the embedder's turns and the context terms of one
/// recording, compact and in that key order.
#[derive(Serialize)]
struct ContextFile<'a> {
    turns: &'a [String],
    terms: &'a [String],
    #[serde(skip_serializing_if = "<[AppTerm]>::is_empty")]
    app_terms: &'a [AppTerm],
}

/// Keeps the finished session titled `title`, with transcript `text`, as a
/// new entry: its stored segments joined into `audio.wav`, its transcript,
/// then `transcript.raw.txt` and `cleanup.reply.txt` when `cleanup` has them,
/// then `context.json` when the embedder supplied conversation turns or app terms, and
/// last its entry.json, so an entry without one never lists. The
/// segments themselves are left for the caller to remove. With
/// `keep_segments`, each stored segment is also copied unchanged to
/// `library/<id>/segments/segment-NNNN.wav`, before entry.json; a segment that
/// cannot be kept is reported in `keep_error` and never fails the archive.
/// A meeting (`meeting` is where its segments start) keeps each track
/// joined apart, `you.wav` (the microphone) and `others.wav` (the system
/// audio, kept segments as `segments/others-NNNN.wav`), each segment at its
/// start, and the two mixed as `audio.wav` ([`crate::meeting::mix`]), for
/// listening; its entry.json says `"kind":"meeting"`, and lasts as long as
/// the longer track.
///
/// # Errors
///
/// The library cannot be listed, or a file cannot be written.
pub(crate) fn archive(
    files: &dyn Files,
    title: &str,
    text: &str,
    cleanup: &CleanupRecord,
    context: Option<&RecordedContext>,
    keep_segments: bool,
    meeting: Option<&Starts>,
) -> Result<Archived, PortError> {
    let base = base_id(title);
    let mut taken = taken(files)?;
    taken.extend(held(files));
    let mut id = base.clone();
    let mut n: u32 = 1;
    while taken.contains(&id) {
        n = n.saturating_add(1);
        id = format!("{base}-{n}");
    }
    let (you, mut parts) = joined(files, Track::You, store::stored(files)?, None);
    let (others, others_parts) = match meeting {
        Some(starts) => joined(
            files,
            Track::Others,
            store::stored_others(files)?,
            Some((starts, you.len())),
        ),
        None => (Vec::new(), Vec::new()),
    };
    parts.extend(others_parts);
    let mut audio = Vec::new();
    let all = if meeting.is_some() {
        for (name, samples) in [("you", &you), ("others", &others)] {
            if !samples.is_empty() {
                files.write(
                    &entry_path(&id, &format!("{name}.wav")),
                    &encode_wav(samples),
                )?;
                audio.push(name);
            }
        }
        mix(&you, &others)
    } else {
        you
    };
    if !all.is_empty() {
        files.write(&entry_path(&id, "audio.wav"), &encode_wav(&all))?;
        audio.insert(0, "audio");
    }
    files.write(&entry_path(&id, "transcript.txt"), text.as_bytes())?;
    if let Some(raw) = &cleanup.raw {
        files.write(&entry_path(&id, RAW), raw.as_bytes())?;
    }
    if let Some(reply) = &cleanup.reply {
        files.write(&entry_path(&id, "cleanup.reply.txt"), reply.as_bytes())?;
    }
    if let Some(context) = context {
        let bytes = serde_json::to_vec(&ContextFile {
            turns: &context.turns,
            terms: &context.terms,
            app_terms: &context.app_terms,
        })
        .map_err(fail)?;
        files.write(&entry_path(&id, "context.json"), &bytes)?;
    }
    let mut keep_error = None;
    if keep_segments {
        for (path, bytes) in parts {
            let kept = bytes.and_then(|b| files.write(&entry_path(&id, &path), &b));
            if let Err(e) = kept {
                let _first = keep_error.get_or_insert(e);
            }
        }
    }
    let entry = EntryFile {
        id: &id,
        title,
        summary: &excerpt(text),
        summary_source: EXCERPT,
        cleanup: cleanup.label,
        cleanup_error: cleanup.error.as_deref(),
        duration_ms: duration_ms(all.len()),
        kind: meeting.map(|_| MEETING),
    };
    let json = serde_json::to_vec(&entry).map_err(fail)?;
    let partial = entry_path(&id, "entry.json.partial");
    files.write(&partial, &json)?;
    files.rename(&partial, &entry_path(&id, "entry.json"))?;
    Ok(Archived {
        id,
        audio,
        keep_error,
    })
}

/// Rewrites entry `id`'s entry.json after `edit` changes it, keeping every
/// key `edit` leaves alone: through `entry.json.partial` and a rename, so a
/// reader sees the old file or the new one, never part of it.
///
/// # Errors
///
/// The entry cannot be read, is not a JSON object, `edit` refuses it, or it
/// cannot be rewritten.
fn rewrite(
    files: &dyn Files,
    id: &str,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<(), PortError>,
) -> Result<(), PortError> {
    let path = entry_path(id, "entry.json");
    let mut entry: Map<String, Value> =
        serde_json::from_slice(&files.read(&path)?).map_err(fail)?;
    edit(&mut entry)?;
    let json = serde_json::to_vec(&entry).map_err(fail)?;
    let partial = entry_path(id, "entry.json.partial");
    files.write(&partial, &json)?;
    files.rename(&partial, &path)
}

/// Replaces entry `id`'s summary with `summary` from the local model,
/// keeping every other key of its entry.json, unless the user has named
/// the entry ([`rename`]).
///
/// # Errors
///
/// The entry cannot be read, is not a JSON object, or cannot be rewritten;
/// [`NAMED`], writing nothing, when its `summary_source` is `"user"`.
pub(crate) fn set_summary(
    files: &dyn Files,
    id: &str,
    summary: &str,
    model: &str,
) -> Result<(), PortError> {
    rewrite(files, id, |entry| {
        if entry.get("summary_source").and_then(Value::as_str) == Some(USER) {
            return Err(PortError(NAMED.to_string()));
        }
        let _summary = entry.insert("summary".to_string(), Value::from(summary));
        let _source = entry.insert("summary_source".to_string(), Value::from(OLLAMA));
        let _model = entry.insert("summary_model".to_string(), Value::from(model));
        Ok(())
    })
}

/// A name the user typed, as kept: on one line (every whitespace run as one
/// space, trimmed); `None` when nothing is left.
#[must_use]
pub fn clean_name(raw: &str) -> Option<String> {
    let name = collapse(raw);
    (!name.is_empty()).then_some(name)
}

/// Names entry `id` `name` (already a [`clean_name`]): its summary becomes
/// `name` with `summary_source` `"user"`, every other key kept, written
/// like [`set_summary`]. Only an entry [`list`] shows is renamed: `false`,
/// touching nothing, otherwise.
///
/// # Errors
///
/// The entry cannot be rewritten.
pub(crate) fn rename(files: &dyn Files, id: &str, name: &str) -> Result<bool, PortError> {
    if !listed(files, id) {
        return Ok(false);
    }
    rewrite(files, id, |entry| {
        let _summary = entry.insert("summary".to_string(), Value::from(name));
        let _source = entry.insert("summary_source".to_string(), Value::from(USER));
        Ok(())
    })?;
    Ok(true)
}

/// Entry `id` as Markdown: its summary (the name the window shows) as a `#`
/// heading, a blank line, then its transcript without trailing whitespace
/// and one final newline. A meeting with notes has them (without trailing
/// whitespace) between the heading and a `## Transcript` heading over the
/// transcript. `None` when [`list`] does not show the entry or its
/// transcript is unreadable.
#[must_use]
pub fn markdown(files: &dyn Files, id: &str) -> Option<String> {
    if !valid_id(id) {
        return None;
    }
    let entry = read_entry(files, id)?;
    let text = transcript(files, id)?;
    let notes = entry
        .notes
        .map(|notes| format!("{}\n\n## Transcript\n\n", notes.trim_end()))
        .unwrap_or_default();
    Some(format!(
        "# {}\n\n{notes}{}\n",
        entry.summary,
        text.trim_end()
    ))
}

/// The audio files an entry can keep, in the order [`audio`] prefers them.
const AUDIO_FILES: [&str; 2] = ["audio.wav", "audio.m4a"];

/// An entry's Whisper transcript as spoken, kept when cleanup, the shortcut
/// glyphs, the learned spellings or an edit changed the text.
pub(crate) const RAW: &str = "transcript.raw.txt";

/// Where a redo decodes an entry's `audio.m4a` to read it, removed once read.
pub(crate) const DECODED: &str = "audio.decoded.wav";

/// The file among `names` (an entry folder's listing) that holds its audio:
/// `audio.wav` while it is there (until the encode succeeds, an `audio.m4a`
/// beside it may be half written), else `audio.m4a`; `None` when it holds
/// neither.
fn audio_in(names: &[String]) -> Option<String> {
    AUDIO_FILES
        .into_iter()
        .find(|file| names.iter().any(|name| name == file))
        .map(str::to_string)
}

/// The file in entry `id`'s folder that holds its audio ([`audio_in`]);
/// `None` when the folder cannot be listed.
pub(crate) fn audio(files: &dyn Files, id: &str) -> Option<String> {
    audio_in(&files.list(&folder(id)).ok()?)
}

/// Entry `id` as listed, if its entry.json has a string title and summary.
fn read_entry(files: &dyn Files, id: &str) -> Option<LibraryEntry> {
    let bytes = files.read(&entry_path(id, "entry.json")).ok()?;
    let entry: Map<String, Value> = serde_json::from_slice(&bytes).ok()?;
    let names = files.list(&folder(id)).unwrap_or_default();
    let kind = if entry.get("kind").and_then(Value::as_str) == Some(MEETING) {
        EntryKind::Meeting
    } else {
        EntryKind::Dictation
    };
    Some(LibraryEntry {
        id: id.to_string(),
        title: entry.get("title")?.as_str()?.to_string(),
        summary: entry.get("summary")?.as_str()?.to_string(),
        audio: audio_in(&names),
        raw: names.iter().any(|name| name == RAW),
        kind,
        notes: if kind == EntryKind::Meeting {
            files
                .read(&entry_path(id, NOTES_FILE))
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
        } else {
            None
        },
    })
}

/// Entry `id`'s Whisper text from before it changed ([`RAW`]), or `None`
/// when it keeps none (or it is not UTF-8).
pub(crate) fn raw(files: &dyn Files, id: &str) -> Option<String> {
    String::from_utf8(files.read(&entry_path(id, RAW)).ok()?).ok()
}

/// Writes `text` as `name` in entry `id`'s folder through `<name>.partial`
/// and a rename, so a reader sees the old file or the new one, never part of
/// it.
///
/// # Errors
///
/// The file cannot be written or renamed into place.
pub(crate) fn save_text(
    files: &dyn Files,
    id: &str,
    name: &str,
    text: &str,
) -> Result<(), PortError> {
    let partial = entry_path(id, &format!("{name}.partial"));
    files.write(&partial, text.as_bytes())?;
    files.rename(&partial, &entry_path(id, name))
}

/// After entry `id`'s transcript became `text`: its summary becomes the
/// [`excerpt`] of `text` while it is still an excerpt (a model summary or
/// the user's name stays), and with `label` its `cleanup` outcome becomes
/// `label` and any `cleanup_error` goes; every other key is kept.
///
/// # Errors
///
/// entry.json cannot be read, is not a JSON object, or cannot be rewritten.
pub(crate) fn retranscribed(
    files: &dyn Files,
    id: &str,
    text: &str,
    label: Option<&str>,
) -> Result<(), PortError> {
    rewrite(files, id, |entry| {
        if entry.get("summary_source").and_then(Value::as_str) == Some(EXCERPT) {
            let _summary = entry.insert("summary".to_string(), Value::from(excerpt(text)));
        }
        if let Some(label) = label {
            let _label = entry.insert("cleanup".to_string(), Value::from(label));
            let _error = entry.remove("cleanup_error");
        }
        Ok(())
    })
}

/// How an id sorts: its base id, then its suffix (none counts as 1).
fn order(id: &str) -> (String, u128) {
    let mut parts = id.splitn(3, '-');
    let date = parts.next().unwrap_or_default();
    let time = parts.next().unwrap_or_default();
    let n = parts.next().and_then(|n| n.parse().ok()).unwrap_or(1);
    (format!("{date}-{time}"), n)
}

/// Every entry, newest first. Folders that are not entries, and entries
/// whose entry.json is missing or invalid, are skipped; a library that
/// cannot be read lists empty.
#[must_use]
pub fn list(files: &dyn Files) -> Vec<LibraryEntry> {
    let Ok(ids) = taken(files) else {
        return Vec::new();
    };
    let mut entries: Vec<LibraryEntry> = ids
        .iter()
        .filter(|id| valid_id(id))
        .filter_map(|id| read_entry(files, id))
        .collect();
    entries.sort_by_key(|e| std::cmp::Reverse(order(&e.id)));
    entries
}

/// The entries [`list`] shows whose summary or transcript contains
/// `query`, ignoring case and treating every whitespace run (in both) as one
/// space, newest first; every entry when `query` is blank. An entry whose
/// summary matches is kept without its transcript being read.
#[must_use]
pub fn search(files: &dyn Files, query: &str) -> Vec<LibraryEntry> {
    let needle = collapse(&query.to_lowercase());
    let found = |text: &str| collapse(&text.to_lowercase()).contains(&needle);
    list(files)
        .into_iter()
        .filter(|e| found(&e.summary) || transcript(files, &e.id).is_some_and(|t| found(&t)))
        .collect()
}

/// Whether [`list`] shows entry `id`: a valid id whose entry.json is there
/// and valid.
pub(crate) fn listed(files: &dyn Files, id: &str) -> bool {
    entry(files, id).is_some()
}

/// Entry `id` as [`list`] shows it, or `None` when it does not.
pub(crate) fn entry(files: &dyn Files, id: &str) -> Option<LibraryEntry> {
    if valid_id(id) {
        read_entry(files, id)
    } else {
        None
    }
}

/// Entry `id`'s folder, relative to the data folder.
pub(crate) fn folder(id: &str) -> String {
    format!("{LIBRARY}/{id}")
}

/// Entry `id`'s folder while it is held for Undo, relative to the data
/// folder.
#[must_use]
pub fn held_folder(id: &str) -> String {
    format!("{HOLDING}/{id}")
}

/// The ids of the entries held for Undo ([`HOLDING`]); names that are not
/// ids are left alone, and a folder that cannot be read holds none.
#[must_use]
pub fn held(files: &dyn Files) -> Vec<String> {
    names(files, HOLDING)
        .unwrap_or_default()
        .into_iter()
        .filter(|id| valid_id(id))
        .collect()
}

/// Moves entry `id`'s folder out of the library into [`HOLDING`], in one
/// step: it no longer lists, and [`unhold`] puts it back.
///
/// # Errors
///
/// The folder cannot be moved, or something is already held under its id.
pub(crate) fn hold(files: &dyn Files, id: &str) -> Result<(), PortError> {
    files.move_folder(&folder(id), &held_folder(id))
}

/// Moves held entry `id` back into the library, in one step; the port
/// refuses when anything is at `library/<id>` already.
///
/// # Errors
///
/// The folder cannot be moved.
pub(crate) fn unhold(files: &dyn Files, id: &str) -> Result<(), PortError> {
    files.move_folder(&held_folder(id), &folder(id))
}

/// A title's moment (`2026-10-26 14:03:09`, local time) as seconds on a
/// calendar without time zones or daylight saving, counted from an
/// arbitrary origin: only differences mean anything. `None` unless `title`
/// is exactly that shape with a month 1 to 12, a day 1 to 31, an hour 0 to
/// 23 and a minute and second 0 to 59.
#[must_use]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "every field is at most four digits, far from overflowing an i64"
)]
pub fn title_seconds(title: &str) -> Option<i64> {
    let (date, time) = title.split_once(' ')?;
    let date: Vec<&str> = date.split('-').collect();
    let time: Vec<&str> = time.split(':').collect();
    let [year, month, day] = date.as_slice() else {
        return None;
    };
    let [hour, minute, second] = time.as_slice() else {
        return None;
    };
    let field = |s: &str, len: usize| -> Option<i64> {
        if digits(s, Some(len)) {
            s.parse().ok()
        } else {
            None
        }
    };
    let year = field(year, 4)?;
    let month = field(month, 2).filter(|m| (1..=12).contains(m))?;
    let day = field(day, 2).filter(|d| (1..=31).contains(d))?;
    let hour = field(hour, 2).filter(|h| (0..=23).contains(h))?;
    let minute = field(minute, 2).filter(|m| (0..=59).contains(m))?;
    let second = field(second, 2).filter(|s| (0..=59).contains(s))?;
    // Days since an origin, with the year starting in March so that the
    // leap day is the year's last (Howard Hinnant's days_from_civil, without
    // its constant offset).
    let y = if month <= 2 { year - 1 } else { year };
    let march = (month + 9) % 12;
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (153 * march + 2) / 5 + day;
    Some(days * DAY + hour * 3_600 + minute * 60 + second)
}

/// The entries [`list`] shows whose title is more than `days` days before
/// `now` (exactly `days` days is kept), newest first. An entry whose title
/// is not a moment ([`title_seconds`]) is never among them.
#[must_use]
pub fn expired(files: &dyn Files, now: &LocalTime, days: u64) -> Vec<String> {
    let Some(now) = title_seconds(&title(now)) else {
        return Vec::new();
    };
    let span = i64::try_from(days).map_or(i64::MAX, |d| d.saturating_mul(DAY));
    let cutoff = now.saturating_sub(span);
    list(files)
        .into_iter()
        .filter(|e| title_seconds(&e.title).is_some_and(|t| t < cutoff))
        .map(|e| e.id)
        .collect()
}

/// Entry `id`'s transcript, or `None` when it is not in the library.
#[must_use]
pub fn transcript(files: &dyn Files, id: &str) -> Option<String> {
    if !valid_id(id) {
        return None;
    }
    String::from_utf8(files.read(&entry_path(id, "transcript.txt")).ok()?).ok()
}

#[cfg(test)]
mod app_tests {
    use super::{ContextFile, RecordedContext};
    use crate::app_terms::AppTerm;

    #[test]
    fn recorded_context_serializes_app_terms_after_terms_and_omits_empty_apps() {
        let apps = vec![
            AppTerm {
                term: "tightbeam-lead".into(),
                spoken: Some("tightbeam lead".into()),
            },
            AppTerm {
                term: "Zed".into(),
                spoken: None,
            },
        ];
        let context = RecordedContext::of(&["Use X".into()], vec!["X".into()], &apps).unwrap();
        let bytes = serde_json::to_string(&ContextFile {
            turns: &context.turns,
            terms: &context.terms,
            app_terms: &context.app_terms,
        })
        .unwrap();
        assert_eq!(
            bytes,
            r#"{"turns":["Use X"],"terms":["X"],"app_terms":[{"term":"tightbeam-lead","spoken":"tightbeam lead"},{"term":"Zed"}]}"#
        );
        let without_apps = RecordedContext::of(&["Use X".into()], vec!["X".into()], &[]).unwrap();
        assert_eq!(
            serde_json::to_string(&ContextFile {
                turns: &without_apps.turns,
                terms: &without_apps.terms,
                app_terms: &without_apps.app_terms
            })
            .unwrap(),
            r#"{"turns":["Use X"],"terms":["X"]}"#
        );
        assert!(RecordedContext::of(&[], vec![], &[]).is_none());
    }
}
