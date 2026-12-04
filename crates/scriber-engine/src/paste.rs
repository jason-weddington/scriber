//! Pasting a finished transcript into the app the user was using: the
//! [`Paster`] port, a stand-in that never pastes, and the engine's step that
//! carries out [`menubar::should_paste`] and [`menubar::may_post`] after
//! [`crate::EngineConfig::paste_delay`]. The real keystroke is
//! [`crate::SystemPaster`] (`keystroke.rs`).

use std::sync::Arc;

use scriber_core::menubar::{self, Finish, Paste};
use scriber_core::ports::PortError;
use scriber_core::settings;

use crate::{Inner, Phase, Snapshot, phase_name};

/// Posts the paste keystroke into the frontmost app, and says whether macOS
/// lets it.
pub trait Paster {
    /// Whether macOS lets Scriber post keystrokes now (the Accessibility
    /// permission), without asking.
    fn allowed(&self) -> bool;

    /// Asks macOS for the permission (its prompt shows at most once, and adds
    /// Scriber to the Accessibility list), answering whether it is granted.
    fn request(&self) -> bool;

    /// Whether Scriber itself is the frontmost app, so a paste would land in
    /// its own window.
    fn scriber_frontmost(&self) -> bool;

    /// Posts ⌘V to the frontmost app.
    ///
    /// # Errors
    ///
    /// The keystroke could not be made or posted.
    fn paste(&self) -> Result<(), PortError>;
}

/// A paster for an app that never pastes (the web host, say): never allowed,
/// never frontmost, and refusing to paste.
pub struct NoPaster;

impl Paster for NoPaster {
    fn allowed(&self) -> bool {
        false
    }

    fn request(&self) -> bool {
        false
    }

    fn scriber_frontmost(&self) -> bool {
        false
    }

    fn paste(&self) -> Result<(), PortError> {
        Err(PortError("this app does not paste".to_string()))
    }
}

/// Judges the snapshot `now`, reported after `previous` for a session
/// finished `from` there, for the paste: only a transition into `finished` is
/// judged (and logged to `menubar-log.jsonl`, without the transcript). When
/// [`menubar::should_paste`] says so, a `scriber-paste` thread waits
/// [`crate::EngineConfig::paste_delay`], asks [`menubar::may_post`] and
/// posts ⌘V. Called with the session lock held; the thread takes no lock.
pub(crate) fn judge(
    inner: &Arc<Inner>,
    from: Finish,
    previous: Phase,
    now: &Snapshot,
    cleanup: &str,
) {
    if now.phase != Phase::Finished || previous == Phase::Finished {
        return;
    }
    let on = settings::load(&inner.files).paste_into_app;
    let decision = menubar::should_paste(previous, now, on, from, cleanup);
    if decision != Paste::Paste {
        log(inner, from, previous, on, decision, "skipped", None);
        return;
    }
    let inner = Arc::clone(inner);
    let thread = std::thread::Builder::new().name("scriber-paste".to_string());
    let _spawned = thread.spawn(move || {
        std::thread::sleep(inner.paste_delay);
        let paster = &inner.adapters.paster;
        let verdict = menubar::may_post(paster.allowed(), paster.scriber_frontmost());
        let (outcome, error) = match verdict {
            Paste::Paste => match paster.paste() {
                Ok(()) => ("pasted", None),
                Err(e) => ("failed", Some(e.0)),
            },
            Paste::Off
            | Paste::NotFinished
            | Paste::AlreadyFinished
            | Paste::Window
            | Paste::Notice
            | Paste::Cleanup
            | Paste::Permission
            | Paste::Frontmost => ("skipped", None),
        };
        log(
            &inner,
            from,
            previous,
            on,
            verdict,
            outcome,
            error.as_deref(),
        );
    });
}

/// Writes one `paste` line of `menubar-log.jsonl`.
fn log(
    inner: &Inner,
    from: Finish,
    previous: Phase,
    on: bool,
    decision: Paste,
    outcome: &str,
    error: Option<&str>,
) {
    let line = menubar::Log::Paste {
        from: from.name(),
        phase: phase_name(Phase::Finished),
        previous: phase_name(previous),
        paste_into_app: on,
        reason: decision.reason(),
        outcome,
        error,
    };
    if let Ok(text) = serde_json::to_string(&line) {
        scriber_core::store::log_menubar(&inner.files, &text);
    }
}
