//! AAC encoding through macOS's `afconvert`, for a library entry's audio, and
//! decoding it back to 16 kHz mono WAV to transcribe it again.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use scriber_core::ports::{Encoder, PortError, fail};

/// Where macOS keeps `afconvert`. Other systems have none, so encoding
/// fails there and the library keeps the WAV.
pub const AFCONVERT: &str = "/usr/bin/afconvert";

/// `afconvert` at `binary`, with paths relative to the data folder at
/// `root`.
pub struct Afconvert {
    binary: PathBuf,
    root: PathBuf,
}

impl Afconvert {
    /// The encoder at `binary` for the data folder at `root`.
    #[must_use]
    pub fn new(binary: PathBuf, root: PathBuf) -> Self {
        Self { binary, root }
    }

    /// The arguments that encode `input` as 32 kbit/s AAC in an M4A file at
    /// `output`.
    #[must_use]
    pub fn args(input: &Path, output: &Path) -> Vec<OsString> {
        let mut args: Vec<OsString> = ["-f", "m4af", "-d", "aac", "-b", "32000"]
            .into_iter()
            .map(OsString::from)
            .collect();
        args.push(input.into());
        args.push(output.into());
        args
    }

    /// The arguments that decode `input` as 16 kHz mono 16-bit little-endian
    /// PCM in a WAV file at `output`, the form the transcriber reads.
    #[must_use]
    pub fn wav_args(input: &Path, output: &Path) -> Vec<OsString> {
        let mut args: Vec<OsString> = ["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"]
            .into_iter()
            .map(OsString::from)
            .collect();
        args.push(input.into());
        args.push(output.into());
        args
    }

    /// Runs `afconvert` with `args`.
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
                "afconvert failed ({}): {}",
                output.status,
                stderr.trim()
            )))
        }
    }
}

impl Encoder for Afconvert {
    fn to_m4a(&self, wav: &str, m4a: &str) -> Result<(), PortError> {
        self.run(Self::args(&self.root.join(wav), &self.root.join(m4a)))
    }

    fn to_wav(&self, m4a: &str, wav: &str) -> Result<(), PortError> {
        self.run(Self::wav_args(&self.root.join(m4a), &self.root.join(wav)))
    }
}
