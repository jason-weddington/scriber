//! Shared state for the app's threads: a lock that carries on past a panic,
//! and a value that loads once on demand, stays resident across callers, can
//! be released reversibly to reclaim memory, and is closed terminally at
//! shutdown.
//!
//! The speech model is the reason [`LoadOnce`] exists. It takes seconds to
//! load, so callers share one context: a transcription or explicit load that
//! arrives while a load is already running waits for it rather than loading a
//! second copy, and a load that fails can be tried again next time. Reversible
//! [`LoadOnce::release`] drops the value so a later call can load it again,
//! while [`LoadOnce::with_loaded`] uses only an already-resident value without
//! invoking a loader. At shutdown the model is freed terminally with
//! [`LoadOnce::close`], and nothing loads it again.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Locks `m`, carrying on past a panic on another thread that held it: the
/// values the app keeps behind locks stay valid between statements.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The refusal of a [`LoadOnce`] that has been closed: its value is freed and
/// is never loaded again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Closed;

/// The refusal of [`LoadOnce::with_loaded`] when no value is currently
/// resident (and the cell has not been closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotLoaded;

/// A value loaded on demand and kept until [`LoadOnce::release`] or
/// [`LoadOnce::close`]. Callers are served one at a time: one that arrives
/// during a load waits for it and then uses its result. Residency is mirrored
/// in an atomic so [`LoadOnce::is_loaded`] can report it without taking the
/// value mutex.
pub struct LoadOnce<T> {
    value: Mutex<Option<T>>,
    loaded: AtomicBool,
    closed: AtomicBool,
}

impl<T> Default for LoadOnce<T> {
    fn default() -> Self {
        Self {
            value: Mutex::new(None),
            loaded: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        }
    }
}

impl<T> LoadOnce<T> {
    /// Whether a value is currently resident in this cell. Reads an atomic
    /// maintained under the value mutex, so it never blocks on an in-flight
    /// load, `work`, release or close.
    #[must_use]
    pub fn is_loaded(&self) -> bool {
        self.loaded.load(Ordering::SeqCst)
    }

    /// Runs `work` on the value, loading it with `load` first if no value is
    /// currently resident. The value stays loaded whatever `work` returns,
    /// until [`LoadOnce::release`] or [`LoadOnce::close`].
    ///
    /// # Errors
    ///
    /// The value has been closed (or is closing), so neither `load` nor
    /// `work` runs; `load` failed (the value stays unloaded, so the next
    /// call loads again); or `work` failed.
    pub fn with<R, E: From<Closed>>(
        &self,
        load: &mut dyn FnMut() -> Result<T, E>,
        work: &mut dyn FnMut(&mut T) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut held = lock(&self.value);
        if self.closed.load(Ordering::SeqCst) {
            return Err(E::from(Closed));
        }
        let value = match &mut *held {
            Some(value) => value,
            empty => {
                let value = empty.insert(load()?);
                self.loaded.store(true, Ordering::SeqCst);
                value
            }
        };
        work(value)
    }

    /// Runs `work` on the resident value without invoking a loader.
    ///
    /// # Errors
    ///
    /// [`Closed`] if the cell has been closed (checked before empty state);
    /// [`NotLoaded`] if the cell is open and currently empty; or `work`'s
    /// error.
    pub fn with_loaded<R, E: From<Closed> + From<NotLoaded>>(
        &self,
        work: &mut dyn FnMut(&mut T) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut held = lock(&self.value);
        if self.closed.load(Ordering::SeqCst) {
            return Err(E::from(Closed));
        }
        let Some(value) = held.as_mut() else {
            return Err(E::from(NotLoaded));
        };
        work(value)
    }

    /// Reversibly frees the resident value so a later [`LoadOnce::with`] can
    /// load it again. Waits for any in-flight call to finish and retains the
    /// value mutex until destruction completes so a racing [`LoadOnce::close`]
    /// cannot return while the value is still dropping. Returns whether a
    /// loaded value was freed: false when the cell was already empty.
    #[must_use]
    pub fn release(&self) -> bool {
        let mut held = lock(&self.value);
        let Some(taken) = held.take() else {
            return false;
        };
        self.loaded.store(false, Ordering::SeqCst);
        drop(taken);
        drop(held);
        true
    }

    /// Terminally frees the value and refuses every later call, including
    /// callers already waiting for the value mutex. Sets the closed flag
    /// before waiting, waits for any in-flight call or release destruction to
    /// finish, and retains the value mutex through destruction so concurrent
    /// `close` calls cannot return early. Returns whether a loaded value was
    /// freed: false when nothing was loaded or it was already freed.
    #[must_use]
    pub fn close(&self) -> bool {
        self.closed.store(true, Ordering::SeqCst);
        let mut held = lock(&self.value);
        let Some(taken) = held.take() else {
            return false;
        };
        self.loaded.store(false, Ordering::SeqCst);
        drop(taken);
        drop(held);
        true
    }
}
