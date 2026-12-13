//! Scriber's logic, with no Tauri, no async runtime and no direct I/O.
//!
//! Every effect goes through a trait in [`ports`]: the real implementations
//! live in the engine crate (`crates/scriber-engine`; the clipboard's in the
//! desktop app, `apps/desktop/src-tauri`) and the fakes in this crate's
//! tests. The bridge contract (command names and JSON shapes) is in
//! `docs/design.md`; the types in [`model`] are its Rust side.
//!
//! The feature is dictation: [`dictation::Dictation`] is the session's state
//! machine, [`audio`] turns captured sound into 16 kHz mono and WAV files,
//! [`transcript`] filters and joins what the transcriber heard,
//! [`vocabulary`] builds the transcriber's prompt: a style sentence for punctuation, then the user's glossary,
//! [`learn`] learns vocabulary from the corrections the user copies and enforces its spelling,
//! [`store`] lays out the data folder, [`level`] meters the microphone for
//! the window's waveform, [`download`] fetches and verifies a missing speech
//! model, and [`sync`] holds the model that loads once for every caller.
//! [`menubar`] decides the menu bar's six items and the phase each enables,
//! what a press of each of the two global shortcuts does, the three icons and
//! the busy icon's pulse frames, the finished session's notification, the copy
//! sound's rule and the menu bar's log lines.
//! With the library on, [`library`] keeps every finished session (titled by
//! its start, summarized by a local model or an excerpt, its audio
//! compressed) and [`settings`] holds the user's settings. [`cleanup`] is
//! the optional local-model pass over the finished transcript, which fixes
//! misheard glossary terms and spoken self-corrections in a structured reply
//! and learns the names a speaker spelled out, [`context`] extracts the jargon
//! of the conversation turns an embedder supplies (six symbol-prefixed
//! developer shapes, camel case, digits, inner separators, acronyms and words
//! no word list knows) and derives spoken aliases for symbol terms, and
//! [`decimals`] normalizes spoken decimals and dotted versions in the
//! finished transcript, [`shortcuts`] writes spoken keyboard shortcuts as Mac
//! glyphs in the finished transcript, [`speech`] owns the Rust-only speech
//! model catalog, pure automatic selection, and third-party credits, and
//! [`updater`] owns the pure macOS updater wire values, check scheduling
//! policy, safe failure classification, and install-readiness blocker rules.

pub mod app_terms;
pub mod audio;
pub mod cleanup;
pub mod context;
pub mod decimals;
pub mod dictation;
pub mod download;
pub mod learn;
pub mod level;
pub mod library;
pub mod menubar;
pub mod model;
pub mod ports;
pub mod settings;
pub mod shortcuts;
pub mod speech;
pub mod store;
pub mod sync;
pub mod transcript;
pub mod updater;
pub mod vocabulary;

pub use dictation::assemble_transcribe_hint;
