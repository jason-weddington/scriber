//! The user's settings, kept in `settings.json` in the data folder.
//!
//! On disk the file is a JSON object with the `snake_case` keys `summaries`,
//! `library_open`, `vocabulary`, `cleanup`, `summary_model`,
//! `cleanup_model`, `library_width`, `input_device`, `silence_split_ms`,
//! `keep_segments`, `learned_vocabulary`, `model_folder`, `toggle_shortcut`,
//! `pause_shortcut`, `copy_sound`, `paste_into_app`, `trash_after_days`, `cleanup_backend` and `meeting_consent`. Reading is lenient: a missing, unreadable or invalid file
//! means the defaults (`summaries` and `library_open` true, `vocabulary`
//! empty, `cleanup` false, both models `""`, meaning the engine's default
//! model, `library_width` 220, `input_device` `""`, meaning the Mac's default
//! input device, `silence_split_ms` 0, meaning no split, `keep_segments` false,
//! `learned_vocabulary` empty, meaning `learned.txt` in the data folder,
//! `model_folder` empty, meaning `models` in the data folder, `copy_sound` true),
//! and each key is taken on its own, so a missing key or one of another type
//! takes its default and unknown keys are ignored. `vocabulary` is kept only
//! when it is an absolute path (it starts with `/`); anything else means `""`,
//! the default glossary. `summary_model` and `cleanup_model` are kept exactly
//! as stored when they are strings, else `""`. `library_width` is a
//! non-negative integer clamped to 110..=440 on read; anything else (a
//! negative number, a fraction, another type) means 220. `input_device` is
//! kept exactly as stored when it is a string, else `""`.
//! `silence_split_ms` is kept when it is a non-negative integer that is 0 or
//! in [`SILENCE_SPLIT_MIN_MS`]..=[`SILENCE_SPLIT_MAX_MS`]; anything else (out
//! of range, negative, a fraction, another type) means 0. `keep_segments` is true only for the JSON boolean true; anything else means false. `learned_vocabulary` is kept only when it is an absolute path (it starts with `/`); anything else means `""`, the default learned list in the data folder. `model_folder` is kept only when it is an absolute path (it starts with `/`); anything else means `""`, the default `models` folder in the data folder. `toggle_shortcut` is kept only when `crate::menubar::accelerator` accepts it; anything else (missing, not a string, not Scriber's form, or no ⌥/⌘) means `Opt+Cmd+D`. `copy_sound` is true only for the JSON boolean true; anything else (missing, another type) means true. `paste_into_app` is true only for the JSON boolean true; anything else (missing, another type) means false, off. `paste_permission` is never read or written: it is always false here, and the engine fills it in. `trash_after_days` is kept only when it is one of [`TRASH_AFTER_DAYS`]; anything else means 0, off, and it is written only when it is not 0. `cleanup_backend` is `"claude"` only for exactly that string; anything else (missing, another string, another type) means `"ollama"`, the default, and it is written (last) only when it is `"claude"`, so a file left at the defaults is byte-for-byte what it was before the key existed. `meeting_consent` is true only for the JSON boolean true; anything else means false, and it is written (last) only when it is true, for the same reason. Saving writes the file beside itself and renames it
//! into place.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::model::{CleanupBackend, Settings};
use crate::ports::{Files, PortError, fail};

/// The library drawer's default width in pixels.
pub const LIBRARY_WIDTH_DEFAULT: u64 = 220;

/// The narrowest the drawer may be, in pixels.
pub const LIBRARY_WIDTH_MIN: u64 = 110;

/// The widest the drawer may be, in pixels.
pub const LIBRARY_WIDTH_MAX: u64 = 440;

/// The shortest silence split, in milliseconds, kept on read.
pub const SILENCE_SPLIT_MIN_MS: u64 = 1_000;

/// The longest silence split, in milliseconds, kept on read.
pub const SILENCE_SPLIT_MAX_MS: u64 = 10_000;

/// The ages, in days, after which library entries may go to the Trash
/// automatically (30 days, 90 days, a year); any other value is off.
pub const TRASH_AFTER_DAYS: [u64; 3] = [30, 90, 365];

/// The settings file.
pub const SETTINGS: &str = "settings.json";

/// Where the settings are written before they are renamed into place.
const SETTINGS_PARTIAL: &str = "settings.json.partial";

/// The settings as they are written to disk.
#[derive(Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a flat bag of independent settings, mirrored by the JSON shape"
)]
struct Disk {
    summaries: bool,
    library_open: bool,
    vocabulary: String,
    cleanup: bool,
    summary_model: String,
    cleanup_model: String,
    library_width: u64,
    input_device: String,
    silence_split_ms: u64,
    keep_segments: bool,
    learned_vocabulary: String,
    model_folder: String,
    toggle_shortcut: String,
    pause_shortcut: String,
    copy_sound: bool,
    paste_into_app: bool,
    #[serde(skip_serializing_if = "is_off")]
    trash_after_days: u64,
    #[serde(skip_serializing_if = "is_ollama")]
    cleanup_backend: CleanupBackend,
    #[serde(skip_serializing_if = "is_false")]
    meeting_consent: bool,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
const fn is_false(flag: &bool) -> bool {
    !*flag
}

/// Whether cleanup asks the local model (the default), so the file leaves
/// its key out.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
fn is_ollama(backend: &CleanupBackend) -> bool {
    *backend == CleanupBackend::Ollama
}

/// Whether the automatic clearing is off, so the file leaves its key out.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
const fn is_off(days: &u64) -> bool {
    *days == 0
}

/// The saved settings, or the defaults where there are none.
#[must_use]
pub fn load(files: &dyn Files) -> Settings {
    let object = files
        .read(SETTINGS)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Map<String, Value>>(&bytes).ok())
        .unwrap_or_default();
    let flag =
        |key: &str, default: bool| object.get(key).and_then(Value::as_bool).unwrap_or(default);
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let toggle_shortcut = object
        .get("toggle_shortcut")
        .and_then(Value::as_str)
        .filter(|s| crate::menubar::accelerator(s).is_some())
        .unwrap_or(crate::menubar::DEFAULT_SHORTCUT)
        .to_string();
    let toggle_accelerator = crate::menubar::accelerator(&toggle_shortcut);
    let pause_shortcut = object
        .get("pause_shortcut")
        .and_then(Value::as_str)
        .filter(|s| crate::menubar::accelerator(s).is_some())
        .filter(|s| crate::menubar::accelerator(s) != toggle_accelerator)
        .map_or_else(
            || {
                if crate::menubar::accelerator(crate::menubar::DEFAULT_PAUSE_SHORTCUT)
                    == toggle_accelerator
                {
                    String::new()
                } else {
                    crate::menubar::DEFAULT_PAUSE_SHORTCUT.to_string()
                }
            },
            str::to_string,
        );
    Settings {
        summaries: flag("summaries", true),
        library_open: flag("library_open", true),
        vocabulary: object
            .get("vocabulary")
            .and_then(Value::as_str)
            .filter(|path| path.starts_with('/'))
            .unwrap_or_default()
            .to_string(),
        cleanup: flag("cleanup", false),
        summary_model: text("summary_model"),
        cleanup_model: text("cleanup_model"),
        library_width: object
            .get("library_width")
            .and_then(Value::as_u64)
            .map_or(LIBRARY_WIDTH_DEFAULT, |w| {
                w.clamp(LIBRARY_WIDTH_MIN, LIBRARY_WIDTH_MAX)
            }),
        input_device: text("input_device"),
        silence_split_ms: object
            .get("silence_split_ms")
            .and_then(Value::as_u64)
            .filter(|ms| *ms == 0 || (SILENCE_SPLIT_MIN_MS..=SILENCE_SPLIT_MAX_MS).contains(ms))
            .unwrap_or(0),
        keep_segments: flag("keep_segments", false),
        learned_vocabulary: object
            .get("learned_vocabulary")
            .and_then(Value::as_str)
            .filter(|path| path.starts_with('/'))
            .unwrap_or_default()
            .to_string(),
        model_folder: object
            .get("model_folder")
            .and_then(Value::as_str)
            .filter(|path| path.starts_with('/'))
            .unwrap_or_default()
            .to_string(),
        toggle_shortcut,
        pause_shortcut,
        copy_sound: flag("copy_sound", true),
        paste_into_app: flag("paste_into_app", false),
        paste_permission: false,
        trash_after_days: object
            .get("trash_after_days")
            .and_then(Value::as_u64)
            .filter(|days| TRASH_AFTER_DAYS.contains(days))
            .unwrap_or(0),
        cleanup_backend: if object.get("cleanup_backend").and_then(Value::as_str) == Some("claude")
        {
            CleanupBackend::Claude
        } else {
            CleanupBackend::Ollama
        },
        meeting_consent: flag("meeting_consent", false),
    }
}

/// Keeps `s`, atomically.
///
/// # Errors
///
/// The file cannot be written or renamed into place.
pub fn save(files: &dyn Files, s: &Settings) -> Result<(), PortError> {
    let disk = Disk {
        summaries: s.summaries,
        library_open: s.library_open,
        vocabulary: s.vocabulary.clone(),
        cleanup: s.cleanup,
        summary_model: s.summary_model.clone(),
        cleanup_model: s.cleanup_model.clone(),
        library_width: s.library_width,
        input_device: s.input_device.clone(),
        silence_split_ms: s.silence_split_ms,
        keep_segments: s.keep_segments,
        learned_vocabulary: s.learned_vocabulary.clone(),
        model_folder: s.model_folder.clone(),
        toggle_shortcut: s.toggle_shortcut.clone(),
        pause_shortcut: s.pause_shortcut.clone(),
        copy_sound: s.copy_sound,
        paste_into_app: s.paste_into_app,
        trash_after_days: s.trash_after_days,
        cleanup_backend: s.cleanup_backend,
        meeting_consent: s.meeting_consent,
    };
    let bytes = serde_json::to_vec(&disk).map_err(fail)?;
    files.write(SETTINGS_PARTIAL, &bytes)?;
    files.rename(SETTINGS_PARTIAL, SETTINGS)
}
