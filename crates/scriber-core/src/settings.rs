//! The user's settings, kept in `settings.json` in the data folder.
//!
//! On disk the file is a JSON object with the `snake_case` keys `summaries`,
//! `library_open`, `vocabulary`, `cleanup`, `summary_model`,
//! `cleanup_model`, `library_width`, `input_device`, `silence_split_ms`,
//! `keep_segments`, `learned_vocabulary`, `model_folder`, `toggle_shortcut`,
//! `pause_shortcut`, `copy_sound`, `copy_notification`, `speech_model` `auto_check_updates` and `auto_paste`. Reading is lenient: a missing, unreadable or invalid file
//! means the defaults (`summaries` and `library_open` true, `vocabulary`
//! empty, `cleanup` false, both models `""` (unset unless an embedder sets an
//! explicit fallback), `library_width` 220, `input_device` `""`, meaning the Mac's default
//! input device, `silence_split_ms` 0, meaning no split, `keep_segments` false,
//! `learned_vocabulary` empty, meaning `learned.txt` in the data folder,
//! `model_folder` empty, meaning `models` in the data folder, `copy_sound` and
//! `copy_notification` true,
//! `speech_model` `""`, meaning Automatic, `auto_check_updates` and `auto_paste` false),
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
//! of range, negative, a fraction, another type) means 0. `keep_segments` is true only for the JSON boolean true; anything else means false. `learned_vocabulary` is kept only when it is an absolute path (it starts with `/`); anything else means `""`, the default learned list in the data folder. `model_folder` is kept only when it is an absolute path (it starts with `/`); anything else means `""`, the default `models` folder in the data folder. `toggle_shortcut` is kept only when `crate::menubar::accelerator` accepts it; anything else (missing, not a string, not Scriber's form, or no ⌥/⌘) means `Opt+Cmd+D`. `copy_sound` is true only for the JSON boolean true; anything else (missing, another type) means true. `speech_model` is kept only when it is a recognized exact catalog ID ([`crate::speech::SpeechModel::from_id`]); missing, `""` or another type means `""` (Automatic), and an unrecognized non-empty string normalizes to `""` (Automatic) and is reported as [`SpeechModelInput::Dropped`] by [`load_with_speech_model`]. `auto_check_updates` and `auto_paste` are true only for the JSON boolean true; missing or any other type means false. Saving writes the file beside itself and renames it
//! into place.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::model::Settings;
use crate::ports::{Files, PortError, fail};
use crate::speech::SpeechModel;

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
    copy_notification: bool,
    speech_model: String,
    auto_check_updates: bool,
    auto_paste: bool,
}

/// How a raw `speech_model` input was classified when normalized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeechModelInput {
    /// Absent, wrong-type on disk, or `""` (Automatic).
    Automatic,
    /// A recognized exact catalog model identifier.
    Recognized(SpeechModel),
    /// An unrecognized non-empty string, normalized to Automatic.
    Dropped,
}

/// Classifies a raw `speech_model` string value: `""` is Automatic, exact
/// catalog identifiers ([`SpeechModel::from_id`]) are kept, and any other
/// non-empty string is dropped to Automatic.
#[must_use]
pub fn classify_speech_model(raw: &str) -> SpeechModelInput {
    if raw.is_empty() {
        SpeechModelInput::Automatic
    } else if let Some(model) = SpeechModel::from_id(raw) {
        SpeechModelInput::Recognized(model)
    } else {
        SpeechModelInput::Dropped
    }
}

/// The saved settings, or the defaults where there are none, together with
/// how `speech_model` was classified (wrong-type stored values are treated as
/// absent, i.e. [`SpeechModelInput::Automatic`]).
#[must_use]
pub fn load_with_speech_model(files: &dyn Files) -> (Settings, SpeechModelInput) {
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
    let speech_input = object
        .get("speech_model")
        .and_then(Value::as_str)
        .map_or(SpeechModelInput::Automatic, classify_speech_model);
    let speech_model = match speech_input {
        SpeechModelInput::Recognized(model) => model.id().to_string(),
        SpeechModelInput::Automatic | SpeechModelInput::Dropped => String::new(),
    };
    (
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
            copy_notification: flag("copy_notification", true),
            speech_model,
            auto_check_updates: flag("auto_check_updates", false),
            auto_paste: flag("auto_paste", false),
        },
        speech_input,
    )
}

/// The saved settings, or the defaults where there are none.
#[must_use]
pub fn load(files: &dyn Files) -> Settings {
    load_with_speech_model(files).0
}

/// Every setting back at its default, except the four that are set outside the
/// Settings window, taken from `saved`: `input_device`, `library_open`,
/// `library_width` and the hidden `keep_segments`.
#[must_use]
pub fn reset_defaults(saved: &Settings) -> Settings {
    Settings {
        summaries: true,
        library_open: saved.library_open,
        vocabulary: String::new(),
        cleanup: false,
        summary_model: String::new(),
        cleanup_model: String::new(),
        library_width: saved.library_width,
        input_device: saved.input_device.clone(),
        silence_split_ms: 0,
        keep_segments: saved.keep_segments,
        learned_vocabulary: String::new(),
        model_folder: String::new(),
        toggle_shortcut: crate::menubar::DEFAULT_SHORTCUT.to_string(),
        pause_shortcut: crate::menubar::DEFAULT_PAUSE_SHORTCUT.to_string(),
        copy_sound: true,
        copy_notification: true,
        speech_model: String::new(),
        auto_check_updates: false,
        auto_paste: false,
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
        copy_notification: s.copy_notification,
        speech_model: s.speech_model.clone(),
        auto_check_updates: s.auto_check_updates,
        auto_paste: s.auto_paste,
    };
    let bytes = serde_json::to_vec(&disk).map_err(fail)?;
    files.write(SETTINGS_PARTIAL, &bytes)?;
    files.rename(SETTINGS_PARTIAL, SETTINGS)
}
