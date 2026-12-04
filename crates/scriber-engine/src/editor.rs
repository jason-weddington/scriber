//! Opening the glossary in the user's text editor, showing a library
//! entry's folder in the Finder, and opening a URL (System Settings'
//! Accessibility pane), through macOS's `open`.

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use scriber_core::ports::{PortError, fail};

/// Where macOS keeps `open`. Other systems have none, so opening fails
/// there (after the file is created).
pub const OPEN: &str = "/usr/bin/open";

/// A file opener at `binary` that takes `-t <path>`, as macOS's `open` does:
/// the file opens in the app registered for plain text; and `-R <path>`:
/// the Finder shows it, selected.
pub struct TextEditor {
    binary: PathBuf,
}

impl TextEditor {
    /// The opener at `binary`.
    #[must_use]
    pub fn new(binary: PathBuf) -> Self {
        Self { binary }
    }

    /// The arguments that open `path` in the default text editor.
    #[must_use]
    pub fn args(path: &Path) -> Vec<OsString> {
        vec![OsString::from("-t"), path.into()]
    }

    /// The arguments that show `path` selected in the Finder.
    #[must_use]
    pub fn reveal_args(path: &Path) -> Vec<OsString> {
        vec![OsString::from("-R"), path.into()]
    }

    /// Shows `path` selected in the Finder, changing nothing.
    ///
    /// # Errors
    ///
    /// The opener cannot be started, or it exits with a failure (as `open`
    /// does when nothing is at `path`).
    pub fn reveal(&self, path: &Path) -> Result<(), PortError> {
        self.run(Self::reveal_args(path))
    }

    /// Opens `url` in the app registered for it, as `open <url>` does
    /// (System Settings for an `x-apple.systempreferences:` URL).
    ///
    /// # Errors
    ///
    /// The opener cannot be started, or it exits with a failure.
    pub fn open_url(&self, url: &str) -> Result<(), PortError> {
        self.run(vec![OsString::from(url)])
    }

    /// Opens `path` in the default text editor, first creating it (and its
    /// folder) empty when it is missing. An existing file is never
    /// truncated, and a file created here stays even when the editor fails.
    ///
    /// # Errors
    ///
    /// The folder or the file cannot be created (the editor is then not
    /// run), the editor cannot be started, or it exits with a failure.
    pub fn open(&self, path: &Path) -> Result<(), PortError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(fail)?;
        }
        let created = OpenOptions::new().write(true).create_new(true).open(path);
        if let Err(e) = created
            && e.kind() != ErrorKind::AlreadyExists
        {
            return Err(fail(e));
        }
        self.run(Self::args(path))
    }

    /// Runs the opener with `args`; a failed exit is an error carrying its
    /// status and standard error.
    fn run(&self, args: Vec<OsString>) -> Result<(), PortError> {
        let output = Command::new(&self.binary)
            .args(args)
            .output()
            .map_err(fail)?;
        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(PortError(format!(
                "open failed ({}): {}",
                output.status,
                stderr.trim()
            )))
        }
    }
}
