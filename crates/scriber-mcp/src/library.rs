//! `search_recordings` and `get_recording`: the desktop app's recording
//! library, read through a data folder that refuses every write.

use std::fmt::Write as _;
use std::path::PathBuf;

use scriber_core::library;
use scriber_engine::{DataDir, EntryKind, Files, LibraryEntry, PortError, fail};

use crate::tools::ToolResult;

/// How many recordings `search_recordings` answers by default.
pub(crate) const DEFAULT_LIMIT: u64 = 10;

/// The most it answers.
pub(crate) const MAX_LIMIT: u64 = 50;

/// What every refused write says.
pub(crate) const READ_ONLY: &str = "the Scriber app's data folder is read-only here";

/// The app's data folder for reading only: reads go to a [`DataDir`], a
/// missing folder lists empty without being made, and every write, removal,
/// rename, trash, reveal or open is refused, so nothing in the app's folder
/// changes.
pub(crate) struct ReadOnly(DataDir);

impl ReadOnly {
    /// The data folder at `root`.
    pub(crate) fn new(root: PathBuf) -> Self {
        Self(DataDir::new(root))
    }
}

/// The refusal for every changing call.
fn refused() -> Result<(), PortError> {
    Err(PortError(READ_ONLY.to_string()))
}

impl Files for ReadOnly {
    fn read(&self, path: &str) -> Result<Vec<u8>, PortError> {
        self.0.read(path)
    }

    fn write(&self, _path: &str, _bytes: &[u8]) -> Result<(), PortError> {
        refused()
    }

    fn list(&self, folder: &str) -> Result<Vec<String>, PortError> {
        // DataDir::list makes a missing folder; this must not.
        match std::fs::read_dir(self.0.root().join(folder)) {
            Ok(entries) => Ok(entries
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(fail(e)),
        }
    }

    fn remove(&self, _path: &str) -> Result<(), PortError> {
        refused()
    }

    fn append(&self, _path: &str, _bytes: &[u8]) -> Result<(), PortError> {
        refused()
    }

    fn rename(&self, _from: &str, _to: &str) -> Result<(), PortError> {
        refused()
    }

    fn trash(&self, _folder: &str) -> Result<(), PortError> {
        refused()
    }

    fn move_folder(&self, _from: &str, _to: &str) -> Result<(), PortError> {
        refused()
    }

    fn reveal(&self, _path: &str) -> Result<(), PortError> {
        refused()
    }

    fn open_url(&self, _url: &str) -> Result<(), PortError> {
        refused()
    }
}

/// A library entry's kind as the tools name it.
pub(crate) fn kind_name(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::Dictation => "dictation",
        EntryKind::Meeting => "meeting",
    }
}

/// The desktop app's library, read-only.
pub(crate) struct Library {
    /// The app's data folder.
    files: ReadOnly,
}

impl Library {
    /// The library in the app's data folder `root`.
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            files: ReadOnly::new(root),
        }
    }

    /// The newest `limit` entries whose summary or transcript contains
    /// `query` (all of them when it is empty), one per line.
    pub(crate) fn search(&self, query: &str, limit: usize) -> ToolResult {
        let found = library::search(&self.files, query);
        if found.is_empty() {
            return ToolResult::ok(if query.is_empty() {
                "The Scriber library has no recordings.".to_string()
            } else {
                format!("No recordings match \"{query}\".")
            });
        }
        let shown: Vec<&LibraryEntry> = found.iter().take(limit).collect();
        let heading = if shown.len() < found.len() {
            format!(
                "The newest {} of {} recordings (id | started | kind | summary):\n",
                shown.len(),
                found.len()
            )
        } else {
            format!(
                "{} recordings, newest first (id | started | kind | summary):\n",
                found.len()
            )
        };
        let mut text = heading;
        for entry in shown {
            // Writing to a String cannot fail.
            let _written = writeln!(
                text,
                "{} | {} | {} | {}",
                entry.id,
                entry.title,
                kind_name(entry.kind),
                entry.summary
            );
        }
        ToolResult::ok(text)
    }

    /// Entry `id`'s transcript under a short header, with a meeting's notes
    /// before it.
    pub(crate) fn get(&self, id: &str) -> ToolResult {
        if !library::valid_id(id) {
            return ToolResult::error(format!(
                "\"{id}\" is not a recording id; ids look like 20261026-140309 (search_recordings lists them)."
            ));
        }
        let Some(entry) = library::list(&self.files).into_iter().find(|e| e.id == id) else {
            return ToolResult::error(format!(
                "There is no recording {id} in the Scriber library."
            ));
        };
        let Some(transcript) = library::transcript(&self.files, id) else {
            return ToolResult::error(format!("Recording {id} has no readable transcript."));
        };
        let notes = match entry.kind {
            EntryKind::Dictation => String::new(),
            EntryKind::Meeting => format!(
                "## Meeting notes\n\n{}\n\n",
                entry
                    .notes
                    .as_deref()
                    .map_or("(No notes have been written yet.)", str::trim_end)
            ),
        };
        ToolResult::ok(format!(
            "Recording {id} ({}), started {}\nSummary: {}\n\n{notes}## Transcript\n\n{}\n",
            kind_name(entry.kind),
            entry.title,
            entry.summary,
            transcript.trim_end()
        ))
    }
}
