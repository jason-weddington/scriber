//! Downloading the speech model when it is missing.
//!
//! Each invocation reserves its own sibling partial beside the target through
//! [`Files::reserve_partial`] (using exclusive filesystem creation), streams
//! one block at a time through the [`Downloader`] port into only that partial,
//! and atomically renames it to the target path only once its size and SHA-256
//! match [`Source`]. A download that fails, or that does not match, deletes
//! only its own reserved partial and leaves any other writer's partial and any
//! verified final target intact: the transcriber never sees a half-written
//! model.

use std::io::ErrorKind;

use sha2::{Digest, Sha256};

use crate::ports::{Downloader, Files, PortError, fail};
use crate::store;

/// Where the model is downloaded from.
pub const MODEL_URL: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo.bin";

/// The model's size in bytes.
pub const MODEL_BYTES: u64 = 1_624_555_275;

/// The model's SHA-256, in lowercase hex.
pub const MODEL_SHA256: &str = "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69";

/// `models/ggml-large-v3-turbo.bin.part`: the legacy default model partial
/// path; kept public so existing callers and docs compile while [`fetch_to`]
/// reserves an exclusive per-invocation sibling partial through
/// [`Files::reserve_partial`].
pub const PARTIAL: &str = "models/ggml-large-v3-turbo.bin.part";

/// Maximum attempts to reserve an exclusive sibling partial before failing.
const MAX_RESERVE_ATTEMPTS: usize = 256;

/// A file to download and what it must turn out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Where it is.
    pub url: String,
    /// Its exact size in bytes.
    pub bytes: u64,
    /// Its SHA-256, in lowercase hex.
    pub sha256: String,
}

impl Default for Source {
    /// The speech model.
    fn default() -> Self {
        Self {
            url: MODEL_URL.to_string(),
            bytes: MODEL_BYTES,
            sha256: MODEL_SHA256.to_string(),
        }
    }
}

/// The outcome of [`fetch_to_report`], pairing the exclusively reserved
/// sibling partial path (when reservation succeeded) with the transfer result.
pub(crate) struct FetchReport {
    /// The sibling partial path reserved for this transfer, or `None` if
    /// reservation itself failed before any partial was owned.
    pub(crate) partial: Option<String>,
    /// `Ok(())` once verified bytes were atomically promoted to the target, or
    /// the failure phrase.
    pub(crate) result: Result<(), String>,
}

/// Downloads `source` to the model's path ([`store::model_path`]), calling
/// `progress` with the bytes received each time another whole percent has
/// arrived. Thin wrapper over [`fetch_to`] for the legacy Whisper `.bin` path;
/// each invocation exclusively owns its own sibling partial.
///
/// # Errors
///
/// Why the model is not in place, as a phrase ("it stopped after 10 of 20
/// bytes"); any partial reserved by this invocation has been deleted
/// best-effort.
pub fn fetch(
    source: &Source,
    files: &dyn Files,
    downloader: &dyn Downloader,
    progress: &dyn Fn(u64),
) -> Result<(), String> {
    let target = store::model_path(files);
    fetch_to(&target, source, files, downloader, progress)
}

/// Downloads `source` to `target`, calling `progress` with the bytes received
/// each time another whole percent has arrived.
///
/// Each invocation reserves its own sibling partial beside `target` via
/// [`Files::reserve_partial`] (with bounded collision retries that never touch
/// another writer's partial), streams blocks into that owned partial, and
/// renames it to `target` in one step only once its exact byte length and
/// SHA-256 match `source`. On any failure, only this invocation's reserved
/// partial (if any) is deleted best-effort; any other writer's partial and any
/// existing file at `target` remain untouched.
///
/// Progress reports received bytes at whole-percent boundaries as blocks are
/// appended and may reach `source.bytes` before verification and rename
/// complete; only `Ok(())` confirms promotion to `target`.
///
/// Concurrent invocations targeting the same or different paths run
/// independently without a global lock; concurrent verifiers of the same
/// catalog artifact may both atomically promote the same verified bytes.
///
/// # Errors
///
/// Why `target` is not in place, as a phrase ("it stopped after 10 of 20
/// bytes"); any partial reserved by this invocation has been removed
/// best-effort.
pub fn fetch_to(
    target: &str,
    source: &Source,
    files: &dyn Files,
    downloader: &dyn Downloader,
    progress: &dyn Fn(u64),
) -> Result<(), String> {
    fetch_to_report(target, source, files, downloader, progress).result
}

/// Downloads `source` to `target` and reports both the actual reserved sibling
/// partial path (if any) and the transfer outcome.
pub(crate) fn fetch_to_report(
    target: &str,
    source: &Source,
    files: &dyn Files,
    downloader: &dyn Downloader,
    progress: &dyn Fn(u64),
) -> FetchReport {
    let partial = match reserve(target, files) {
        Ok(partial) => partial,
        Err(e) => {
            return FetchReport {
                partial: None,
                result: Err(e.to_string()),
            };
        }
    };
    let result = stream(source, &partial, files, downloader, progress)
        .map_err(|e| e.to_string())
        .and_then(|(received, sha256)| {
            if received != source.bytes {
                Err(format!(
                    "it stopped after {received} of {} bytes",
                    source.bytes
                ))
            } else if sha256 != source.sha256 {
                Err("its checksum does not match".to_string())
            } else {
                files.rename(&partial, target).map_err(|e| e.to_string())
            }
        });
    if result.is_err() {
        let _removed = files.remove(&partial);
    }
    FetchReport {
        partial: Some(partial),
        result,
    }
}

/// Reserves an exclusive sibling partial beside `target`, retrying bounded
/// times on reservation collisions without touching any colliding file.
fn reserve(target: &str, files: &dyn Files) -> Result<String, PortError> {
    for _ in 0..MAX_RESERVE_ATTEMPTS {
        if let Some(partial) = files.reserve_partial(target)? {
            return Ok(partial);
        }
    }
    Err(PortError(
        "could not reserve a temporary download file".to_string(),
    ))
}

/// How much of the body is read at a time.
const BLOCK: usize = 1 << 16;

/// Streams `source` onto the end of `path`. Returns the bytes received
/// and their SHA-256 in lowercase hex.
fn stream(
    source: &Source,
    path: &str,
    files: &dyn Files,
    downloader: &dyn Downloader,
    progress: &dyn Fn(u64),
) -> Result<(u64, String), PortError> {
    let mut body = downloader.open(&source.url)?;
    let mut buffer = vec![0u8; BLOCK];
    let mut hasher = Sha256::new();
    let mut received = 0u64;
    let mut percent = 0u64;
    loop {
        let bytes = match body.read(&mut buffer) {
            Ok(n) => buffer.get(..n).unwrap_or_default(),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(fail(e)),
        };
        if bytes.is_empty() {
            return Ok((received, format!("{:x}", hasher.finalize())));
        }
        let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        received = received.saturating_add(length);
        if received > source.bytes {
            return Err(PortError("it is larger than expected".to_string()));
        }
        hasher.update(bytes);
        files.append(path, bytes)?;
        let now = received.saturating_mul(100).checked_div(source.bytes);
        if now != Some(percent) {
            percent = now.unwrap_or(percent);
            progress(received);
        }
    }
}
