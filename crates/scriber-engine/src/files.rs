//! The data folder over `std::fs`.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use scriber_core::ports::{Files, PortError, fail};

use crate::editor::{OPEN, TextEditor};

/// Moves a folder (given as an absolute path) to a Trash.
pub type TrashFolder = fn(&Path) -> Result<(), PortError>;

/// The data folder at a root the consumer chooses; the layout inside it is
/// [`scriber_core::store`]'s.
pub struct DataDir {
    root: PathBuf,
    trash: TrashFolder,
    opener: TextEditor,
}

impl DataDir {
    /// The data folder at `root`, which need not exist yet; a trashed folder
    /// goes to the user's Trash, and a revealed one is shown by macOS's
    /// `open -R` ([`OPEN`]).
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self::with_trash(root, crate::trash::to_trash)
    }

    /// The data folder at `root`, moving a trashed folder with `trash`
    /// instead of to the user's Trash (a test's stand-in, say).
    #[must_use]
    pub fn with_trash(root: PathBuf, trash: TrashFolder) -> Self {
        Self {
            root,
            trash,
            opener: TextEditor::new(PathBuf::from(OPEN)),
        }
    }

    /// This data folder, revealing a path with the `open`-like program at
    /// `binary` ([`TextEditor::reveal`]) instead of macOS's.
    #[must_use]
    pub fn with_opener(self, binary: PathBuf) -> Self {
        Self {
            opener: TextEditor::new(binary),
            ..self
        }
    }

    /// The folder's root.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Files for DataDir {
    fn read(&self, path: &str) -> Result<Vec<u8>, PortError> {
        std::fs::read(self.root.join(path)).map_err(fail)
    }

    fn write(&self, path: &str, bytes: &[u8]) -> Result<(), PortError> {
        let file = self.root.join(path);
        std::fs::create_dir_all(file.parent().unwrap_or(&self.root)).map_err(fail)?;
        std::fs::write(file, bytes).map_err(fail)
    }

    fn list(&self, folder: &str) -> Result<Vec<String>, PortError> {
        // Made if missing: the port promises a missing folder lists empty.
        std::fs::create_dir_all(self.root.join(folder)).map_err(fail)?;
        let entries = std::fs::read_dir(self.root.join(folder)).map_err(fail)?;
        let names = entries.flatten().map(|e| e.file_name().into_string());
        Ok(names.flatten().collect())
    }

    fn remove(&self, path: &str) -> Result<(), PortError> {
        std::fs::remove_file(self.root.join(path)).map_err(fail)
    }

    fn append(&self, path: &str, bytes: &[u8]) -> Result<(), PortError> {
        let file = OpenOptions::new().append(true).open(self.root.join(path));
        file.map_err(fail)?.write_all(bytes).map_err(fail)
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), PortError> {
        std::fs::rename(self.root.join(from), self.root.join(to)).map_err(fail)
    }

    fn trash(&self, folder: &str) -> Result<(), PortError> {
        let path = self.root.join(folder);
        if !path.is_dir() {
            return Err(PortError("no such folder".to_string()));
        }
        (self.trash)(&path)
    }

    fn move_folder(&self, from: &str, to: &str) -> Result<(), PortError> {
        let (from, to) = (self.root.join(from), self.root.join(to));
        if !from.is_dir() {
            return Err(PortError("no such folder".to_string()));
        }
        // symlink_metadata, so even a dangling link at `to` is never replaced.
        if to.symlink_metadata().is_ok() {
            return Err(PortError("something is already there".to_string()));
        }
        std::fs::create_dir_all(to.parent().unwrap_or(&self.root)).map_err(fail)?;
        std::fs::rename(from, to).map_err(fail)
    }

    fn reveal(&self, path: &str) -> Result<(), PortError> {
        self.opener.reveal(&self.root.join(path))
    }

    fn open_url(&self, url: &str) -> Result<(), PortError> {
        self.opener.open_url(url)
    }
}
