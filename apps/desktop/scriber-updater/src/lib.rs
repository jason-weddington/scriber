//! Isolated macOS Sparkle 2 updater controller, platform driver trait, and
//! safe runtime bridge for Scriber desktop.
//!
//! Only `apps/desktop/src-tauri` depends on this crate, leaving
//! `scriber-core`, `scriber-engine`, and `scriber-server` platform-neutral and
//! Sparkle-free. On macOS, a private Objective-C shim (`objc/sparkle_bridge.m`)
//! dynamically validates and loads `Contents/Frameworks/Sparkle.framework` at
//! runtime; on non-macOS targets, an inert adapter reports `Unconfigured` while
//! the full controller test suite runs on Linux in `scripts/gate.sh`.

#![deny(unsafe_code)]

#[cfg(target_os = "macos")]
mod macos;

use std::cmp::Ordering;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, PoisonError};

use scriber_core::updater::{
    CheckDecision, CheckFailure, CheckHistoryEntry, CheckTrigger, MAX_SAFE_JS_INTEGER,
    OfferedUpdate, UpdateBlocker, UpdateConfig, UpdateErrorKind, UpdateFailure, UpdatePolicy,
    UpdateStatus,
};
pub use scriber_core::updater::{UpdaterAction, UpdaterSnapshot};
use scriber_engine::{Engine, UpdateInstallError, UpdateInstallPermit};

/// Timeout in seconds to wait for Sparkle to confirm cancelling an active or
/// staged update session during an ordinary Quit before failing closed.
pub const QUIT_CANCEL_TIMEOUT_SECS: u64 = 5;

/// Wall-clock source in whole Unix seconds for update scheduling and timeouts.
pub trait UpdaterClock: Send + Sync {
    /// Returns the current Unix timestamp in whole seconds.
    fn now_secs(&self) -> u64;
}

/// Production wall clock backed by [`std::time::SystemTime`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl UpdaterClock for SystemClock {
    fn now_secs(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs())
            .min(MAX_SAFE_JS_INTEGER)
    }
}

/// Safe-to-quit admission gate abstraction wrapping [`Engine::try_begin_update_install`]
/// and [`Engine::cancel_update_install`].
pub trait InstallGate: Send + Sync {
    /// Opaque, attempt-bound permit returned when admission is reserved.
    type Permit: Send;

    /// Atomically stops admitting new work, checks all active work classes,
    /// flushes pending saves, and returns a live permit on success.
    ///
    /// # Errors
    ///
    /// Returns [`UpdateInstallError`] when active work blocks installation,
    /// flushing pending saves fails, an install is already reserved, or the
    /// engine has shut down.
    fn try_begin_update_install(&self) -> Result<Self::Permit, UpdateInstallError>;

    /// Releases a previously granted permit if and only if it matches the
    /// currently held attempt.
    fn cancel_update_install(&self, permit: &Self::Permit) -> bool;
}

impl InstallGate for Engine {
    type Permit = UpdateInstallPermit;

    fn try_begin_update_install(&self) -> Result<Self::Permit, UpdateInstallError> {
        Self::try_begin_update_install(self)
    }

    fn cancel_update_install(&self, permit: &Self::Permit) -> bool {
        Self::cancel_update_install(self, permit)
    }
}

/// Safe error sentinel returned when a platform driver synchronously refuses
/// an operation (startup, check launch, or one-shot reply delivery).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriverError;

/// Embedded bundle metadata discovered by the platform driver at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverConfig {
    /// Embedded release channel, display version, and numeric build string.
    pub config: UpdateConfig,
    /// Whether the configured `SUFeedURL` host targets a private/local network.
    pub feed_is_private: bool,
}

/// Safe driver-level classification of an update feed check failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DriverCheckError {
    /// Transport/network reachability failure (connection refused, host
    /// unreachable, DNS lookup failure, timeout, or local-network block).
    UnreachableNetwork,
    /// TLS certificate or handshake failure.
    Tls,
    /// HTTP 4xx/5xx error (server was reached).
    HttpStatus,
    /// Appcast XML parse, signature, or validation failure.
    FeedOrSignature,
    /// Check was cancelled.
    Cancelled,
    /// Any other failure.
    Other,
}

/// Synchronous result of initiating ordinary-Quit cancellation in the driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuitCancelStart {
    /// No active Sparkle cycle remained; exiting immediately is safe.
    SafeNow,
    /// Cancellation was sent; wait for confirmation before exiting.
    Pending,
    /// Cancellation could not be started; fail closed and keep the app open.
    Failed,
}

/// Decision returned to `AppKit`'s `applicationShouldTerminate:` hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppKitTerminateDecision {
    /// Safe to terminate immediately (`NSTerminateNow`).
    TerminateNow,
    /// Asynchronous cancellation in progress (`NSTerminateLater`).
    TerminateLater,
    /// Fail closed and refuse termination (`NSTerminateCancel`).
    TerminateCancel,
}

/// Platform driver isolating macOS Sparkle 2 FFI from updater policy and tests.
pub trait SparkleDriver: Send + Sync {
    /// Probes bundle metadata and embedded `Sparkle.framework`. Returns `None`
    /// for unconfigured, ad-hoc, or non-macOS builds.
    fn probe_config(&self) -> Option<DriverConfig>;

    /// Initializes the underlying updater and attaches driver callbacks.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError`] if the driver refuses to start.
    fn start(&self, callbacks: Arc<dyn DriverCallbacks>) -> Result<(), DriverError>;

    /// Arms or re-arms the native periodic check timer for `delay_secs`.
    fn arm_timer(&self, delay_secs: u64);

    /// Disarms any pending native periodic check timer.
    fn disarm_timer(&self);

    /// Registers native wake and foreground catch-up observers.
    fn register_observers(&self);

    /// Unregisters native wake and foreground catch-up observers.
    fn unregister_observers(&self);

    /// Starts a silent feed check correlated with `session_id`.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError`] if the driver synchronously refuses to start.
    fn start_check(&self, session_id: u64) -> Result<(), DriverError>;

    /// Replies to a pending offer for `session_id` (`true` to download, `false`
    /// to dismiss).
    ///
    /// # Errors
    ///
    /// Returns [`DriverError`] if no matching pending offer exists or reply fails.
    fn reply_offer(&self, session_id: u64, download: bool) -> Result<(), DriverError>;

    /// Replies `Install` to a pending ready-to-install prompt for `session_id`.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError`] if no matching pending install prompt exists or reply fails.
    fn reply_install(&self, session_id: u64) -> Result<(), DriverError>;

    /// Cancels an active or staged Sparkle session so ordinary Quit never
    /// installs a staged update.
    fn cancel_for_ordinary_quit(&self, session_id: u64) -> QuitCancelStart;

    /// Arms a one-shot quit-cancellation timeout for `session_id`.
    fn arm_quit_timeout(&self, session_id: u64, delay_secs: u64);

    /// Disarms any pending quit-cancellation timeout.
    fn disarm_quit_timeout(&self);

    /// Delivers the deferred `AppKit` termination reply (`true` to exit safely,
    /// `false` to fail closed and keep Scriber open).
    fn reply_appkit_terminate(&self, allow: bool);

    /// Tears down timers, observers, and native state on shutdown.
    fn shutdown(&self);
}

/// Callbacks delivered from the platform driver into the controller.
pub trait DriverCallbacks: Send + Sync {
    /// Native automatic check trigger (`Timer`, `Wake`, or `Foreground`).
    fn on_trigger(&self, trigger: CheckTrigger);

    /// Feed check found a candidate release for `session_id`.
    fn on_update_found(
        &self,
        session_id: u64,
        version: String,
        build: String,
        release_notes: Option<String>,
    );

    /// Feed check completed with an authenticated no-update response.
    fn on_no_update(&self, session_id: u64);

    /// Feed check failed for `session_id`.
    fn on_check_error(&self, session_id: u64, error: DriverCheckError);

    /// Download progress update for `session_id`.
    fn on_download_progress(
        &self,
        session_id: u64,
        bytes_downloaded: u64,
        bytes_total: Option<u64>,
    );

    /// Download finished and signature/extraction verification started.
    fn on_verifying(&self, session_id: u64);

    /// Verified package is staged and waiting for explicit user consent.
    fn on_ready_to_install(&self, session_id: u64);

    /// macOS installation authorization was cancelled for `session_id`.
    fn on_install_auth_cancelled(&self, session_id: u64, can_retry_immediately: bool);

    /// Post-check failure (`Download`, `Verify`, `Swap`, or `Relaunch`).
    fn on_phase_error(&self, session_id: u64, failure: UpdateFailure);

    /// Driver confirmed active session cancellation for ordinary Quit.
    fn on_quit_cancel_confirmed(&self, session_id: u64);

    /// Driver reported ordinary-Quit cancellation failed.
    fn on_quit_cancel_failed(&self, session_id: u64);

    /// Ordinary-Quit cancellation timed out.
    fn on_quit_cancel_timeout(&self, session_id: u64);

    /// `AppKit` invoked `applicationShouldTerminate:`.
    fn on_appkit_should_terminate(&self, sparkle_authorized: bool) -> AppKitTerminateDecision;
}

/// Inert non-macOS [`SparkleDriver`] that always reports `Unconfigured`.
#[derive(Debug, Default, Clone, Copy)]
pub struct InertDriver;

impl SparkleDriver for InertDriver {
    fn probe_config(&self) -> Option<DriverConfig> {
        None
    }

    fn start(&self, _callbacks: Arc<dyn DriverCallbacks>) -> Result<(), DriverError> {
        Err(DriverError)
    }

    fn arm_timer(&self, _delay_secs: u64) {}

    fn disarm_timer(&self) {}

    fn register_observers(&self) {}

    fn unregister_observers(&self) {}

    fn start_check(&self, _session_id: u64) -> Result<(), DriverError> {
        Err(DriverError)
    }

    fn reply_offer(&self, _session_id: u64, _download: bool) -> Result<(), DriverError> {
        Err(DriverError)
    }

    fn reply_install(&self, _session_id: u64) -> Result<(), DriverError> {
        Err(DriverError)
    }

    fn cancel_for_ordinary_quit(&self, _session_id: u64) -> QuitCancelStart {
        QuitCancelStart::SafeNow
    }

    fn arm_quit_timeout(&self, _session_id: u64, _delay_secs: u64) {}

    fn disarm_quit_timeout(&self) {}

    fn reply_appkit_terminate(&self, _allow: bool) {}

    fn shutdown(&self) {}
}

/// Validates a strict positive base-10 build number string (`^[1-9][0-9]*$`).
#[must_use]
pub fn is_positive_decimal_build(value: &str) -> bool {
    !value.is_empty() && !value.starts_with('0') && value.bytes().all(|b| b.is_ascii_digit())
}

/// Compares two validated positive base-10 build strings numerically
/// (arbitrary precision, independent of display version strings).
#[must_use]
pub fn compare_positive_decimal_builds(a: &str, b: &str) -> Option<Ordering> {
    if !is_positive_decimal_build(a) || !is_positive_decimal_build(b) {
        return None;
    }
    Some(a.len().cmp(&b.len()).then_with(|| a.cmp(b)))
}

const PRIVATE_DNS_SUFFIXES: [&str; 6] = [
    ".local",
    ".home.arpa",
    ".lan",
    ".home",
    ".internal",
    ".localdomain",
];

/// Returns `true` when `host` identifies a private/local-network host eligible
/// for the macOS Local Network permission hint (RFC 1918 IPv4, IPv4 link-local,
/// IPv6 ULA/link-local, single-label non-localhost hostnames, or local DNS
/// suffixes), and `false` for public hosts and loopback (`localhost`,
/// `127.0.0.0/8`, `::1`).
#[must_use]
pub fn is_private_network_host(host: &str) -> bool {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let lowered = unbracketed.to_ascii_lowercase();
    let normalized = lowered.trim_end_matches('.');
    if normalized.is_empty() || normalized == "localhost" || normalized.ends_with(".localhost") {
        return false;
    }
    if let Ok(ip) = normalized.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => !v4.is_loopback() && (v4.is_private() || v4.is_link_local()),
            IpAddr::V6(v6) => {
                if v6.is_loopback() {
                    return false;
                }
                if let Some(v4) = v6.to_ipv4_mapped() {
                    return !v4.is_loopback() && (v4.is_private() || v4.is_link_local());
                }
                let seg0 = v6.segments()[0];
                let is_ula = (seg0 & 0xfe00) == 0xfc00;
                let is_link_local = (seg0 & 0xffc0) == 0xfe80;
                is_ula || is_link_local
            }
        };
    }
    if !normalized.contains('.') {
        return true;
    }
    PRIVATE_DNS_SUFFIXES
        .iter()
        .any(|suffix| normalized.ends_with(suffix))
}

/// Maps a driver check error and feed host privacy into `scriber-core`'s safe
/// [`CheckFailure`] classification.
#[must_use]
pub const fn classify_check_error(feed_is_private: bool, error: DriverCheckError) -> CheckFailure {
    match (feed_is_private, error) {
        (true, DriverCheckError::UnreachableNetwork) => CheckFailure::UnreachablePrivateFeed,
        (
            false,
            DriverCheckError::UnreachableNetwork
            | DriverCheckError::Tls
            | DriverCheckError::HttpStatus
            | DriverCheckError::FeedOrSignature
            | DriverCheckError::Cancelled
            | DriverCheckError::Other,
        )
        | (
            true,
            DriverCheckError::Tls
            | DriverCheckError::HttpStatus
            | DriverCheckError::FeedOrSignature
            | DriverCheckError::Cancelled
            | DriverCheckError::Other,
        ) => CheckFailure::Other,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OfferIdentity {
    version: String,
    build: String,
}

impl OfferIdentity {
    fn from_offer(offer: &OfferedUpdate) -> Self {
        Self {
            version: offer.version.clone(),
            build: offer.build.clone(),
        }
    }

    fn matches(&self, offer: &OfferedUpdate) -> bool {
        self.version == offer.version && self.build == offer.build
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingRetry {
    Download(OfferIdentity),
    Install(OfferIdentity),
    InstallAfterDownload(OfferIdentity),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenState {
    None,
    OfferPending,
    InstallPending,
    InstallSent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuitSource {
    Tray,
    AppKit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuitState {
    Idle,
    Cancelling {
        session_id: u64,
        tray_requested: bool,
        appkit_waiting: bool,
        deadline_secs: u64,
    },
    Completed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PhaseKind {
    Unconfigured,
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Verifying,
    ReadyToRestart,
    Blocked,
    Installing,
    Error(UpdateErrorKind),
}

impl PhaseKind {
    const fn from_status(status: &UpdateStatus) -> Self {
        match status {
            UpdateStatus::Unconfigured => Self::Unconfigured,
            UpdateStatus::Idle { .. } => Self::Idle,
            UpdateStatus::Checking { .. } => Self::Checking,
            UpdateStatus::UpToDate { .. } => Self::UpToDate,
            UpdateStatus::Available { .. } => Self::Available,
            UpdateStatus::Downloading { .. } => Self::Downloading,
            UpdateStatus::Verifying { .. } => Self::Verifying,
            UpdateStatus::ReadyToRestart { .. } => Self::ReadyToRestart,
            UpdateStatus::Blocked { .. } => Self::Blocked,
            UpdateStatus::Installing { .. } => Self::Installing,
            UpdateStatus::Error { kind, .. } => Self::Error(*kind),
        }
    }

    const fn blocks_background_auto_check(self) -> bool {
        match self {
            Self::Downloading
            | Self::Verifying
            | Self::ReadyToRestart
            | Self::Blocked
            | Self::Installing
            | Self::Error(UpdateErrorKind::Relaunch) => true,
            Self::Unconfigured
            | Self::Idle
            | Self::Checking
            | Self::UpToDate
            | Self::Available
            | Self::Error(
                UpdateErrorKind::Check
                | UpdateErrorKind::Download
                | UpdateErrorKind::Verify
                | UpdateErrorKind::Swap,
            ) => false,
        }
    }
}

struct Inner<P> {
    policy: UpdatePolicy,
    feed_is_private: bool,
    status: UpdateStatus,
    offer: Option<OfferedUpdate>,
    last_emitted: UpdaterSnapshot,
    auto_check_updates: bool,
    timer_armed: bool,
    last_save_seq: u64,
    next_session_id: u64,
    active_session_id: Option<u64>,
    token: TokenState,
    install_gating_session: Option<u64>,
    held_permit: Option<(u64, P)>,
    pending_retry: Option<PendingRetry>,
    quit_state: QuitState,
}

impl<P> Inner<P> {
    fn new(driver_config: Option<DriverConfig>, initial_auto_check: bool) -> Self {
        let (config, feed_is_private) = match driver_config {
            Some(dc) => (Some(dc.config), dc.feed_is_private),
            None => (None, false),
        };
        let policy = UpdatePolicy::new(config);
        let status = policy.status().clone();
        let snapshot = UpdaterSnapshot {
            status: status.clone(),
            offer: None,
        };
        Self {
            policy,
            feed_is_private,
            status,
            offer: None,
            last_emitted: snapshot,
            auto_check_updates: initial_auto_check,
            timer_armed: false,
            last_save_seq: 0,
            next_session_id: 0,
            active_session_id: None,
            token: TokenState::None,
            install_gating_session: None,
            held_permit: None,
            pending_retry: None,
            quit_state: QuitState::Idle,
        }
    }

    fn snapshot(&self) -> UpdaterSnapshot {
        UpdaterSnapshot {
            status: self.status.clone(),
            offer: self.offer.clone(),
        }
    }

    fn config(&self) -> Option<UpdateConfig> {
        self.policy.config().cloned()
    }

    fn allocate_session(&mut self) -> u64 {
        self.next_session_id = self.next_session_id.saturating_add(1);
        self.active_session_id = Some(self.next_session_id);
        self.token = TokenState::None;
        self.next_session_id
    }

    fn clear_session(&mut self) {
        self.active_session_id = None;
        self.token = TokenState::None;
    }

    fn queue_emit_if_changed(&mut self, effects: &mut Vec<Effect<P>>) {
        let current = self.snapshot();
        if current != self.last_emitted {
            self.last_emitted = current.clone();
            effects.push(Effect::Emit(Box::new(current)));
        }
    }

    fn queue_timer_reconcile(&mut self, now_secs: u64, effects: &mut Vec<Effect<P>>) {
        if self.policy.config().is_none() || self.quit_state != QuitState::Idle {
            return;
        }
        if !self.auto_check_updates {
            if self.timer_armed {
                self.timer_armed = false;
                effects.push(Effect::DisarmTimer);
            }
            return;
        }
        if self.policy.check_in_flight() {
            return;
        }
        if let Some(due_at) = self.policy.next_auto_check_at() {
            let delay = due_at.saturating_sub(now_secs);
            self.timer_armed = true;
            effects.push(Effect::ArmTimer(delay));
        }
    }

    fn take_matching_permit(&mut self, session_id: u64) -> Option<P> {
        let matches = self
            .held_permit
            .as_ref()
            .is_some_and(|(sid, _)| *sid == session_id);
        if matches {
            self.held_permit.take().map(|(_, permit)| permit)
        } else {
            None
        }
    }

    fn fail_closed_unconfigured(&mut self, effects: &mut Vec<Effect<P>>) {
        self.policy = UpdatePolicy::new(None);
        self.feed_is_private = false;
        self.status = UpdateStatus::Unconfigured;
        self.offer = None;
        self.clear_session();
        self.pending_retry = None;
        self.queue_emit_if_changed(effects);
    }

    fn activate_started_check(&mut self, effects: &mut Vec<Effect<P>>) {
        let sid = self.allocate_session();
        self.status = self.policy.status().clone();
        self.queue_emit_if_changed(effects);
        effects.push(Effect::StartCheck(sid));
    }

    fn try_start_check(&mut self, trigger: CheckTrigger, now: u64, effects: &mut Vec<Effect<P>>) {
        let auto_check = self.auto_check_updates;
        let decision = self.policy.request_check(trigger, now, auto_check);
        match decision {
            CheckDecision::Start => self.activate_started_check(effects),
            CheckDecision::Coalesce => {}
            CheckDecision::Defer(_) => self.queue_timer_reconcile(now, effects),
        }
    }

    fn try_start_auto_check(
        &mut self,
        trigger: CheckTrigger,
        now: u64,
        effects: &mut Vec<Effect<P>>,
    ) {
        let auto_check = self.auto_check_updates;
        let decision = self.policy.request_check(trigger, now, auto_check);
        match decision {
            CheckDecision::Start => {
                if self.token == TokenState::OfferPending
                    && let Some(old_sid) = self.active_session_id
                {
                    effects.push(Effect::ReplyOffer {
                        session_id: old_sid,
                        download: false,
                    });
                    self.clear_session();
                }
                self.pending_retry = None;
                self.offer = None;
                self.activate_started_check(effects);
            }
            CheckDecision::Coalesce => {}
            CheckDecision::Defer(_) => self.queue_timer_reconcile(now, effects),
        }
    }

    fn recover_late_quit_cancel(
        &mut self,
        session_id: u64,
        now: u64,
        effects: &mut Vec<Effect<P>>,
    ) {
        if self.quit_state != QuitState::Idle || self.active_session_id != Some(session_id) {
            return;
        }
        let phase = PhaseKind::from_status(&self.status);
        if let Some(permit) = self.take_matching_permit(session_id) {
            effects.push(Effect::CancelPermit(permit));
        }
        self.clear_session();
        self.pending_retry = None;
        match phase {
            PhaseKind::Checking => {
                self.offer = None;
                self.status = self.policy.record_check_failure(now, CheckFailure::Other);
                self.queue_emit_if_changed(effects);
                self.queue_timer_reconcile(now, effects);
            }
            PhaseKind::Downloading => {
                if let Some(config) = self.config() {
                    self.status = UpdateStatus::error(
                        config,
                        self.policy.last_successful_check(),
                        UpdateFailure::Download,
                    );
                    self.queue_emit_if_changed(effects);
                    if !self.timer_armed {
                        self.queue_timer_reconcile(now, effects);
                    }
                }
            }
            PhaseKind::Verifying => {
                if let Some(config) = self.config() {
                    self.status = UpdateStatus::error(
                        config,
                        self.policy.last_successful_check(),
                        UpdateFailure::Verify,
                    );
                    self.queue_emit_if_changed(effects);
                    if !self.timer_armed {
                        self.queue_timer_reconcile(now, effects);
                    }
                }
            }
            PhaseKind::ReadyToRestart | PhaseKind::Blocked => {
                if let Some(config) = self.config() {
                    if let Some(offer) = self.offer.clone() {
                        self.status = UpdateStatus::Available {
                            config,
                            last_successful_check: self.policy.last_successful_check(),
                            version: offer.version,
                            build: offer.build,
                            release_notes: offer.release_notes,
                        };
                    } else {
                        self.status = UpdateStatus::Idle {
                            config,
                            last_successful_check: self.policy.last_successful_check(),
                        };
                    }
                    self.queue_emit_if_changed(effects);
                    if !self.timer_armed {
                        self.queue_timer_reconcile(now, effects);
                    }
                }
            }
            PhaseKind::Unconfigured
            | PhaseKind::Idle
            | PhaseKind::UpToDate
            | PhaseKind::Available
            | PhaseKind::Installing
            | PhaseKind::Error(_) => {}
        }
    }
}

enum Effect<P> {
    Emit(Box<UpdaterSnapshot>),
    ArmTimer(u64),
    DisarmTimer,
    RegisterObservers,
    UnregisterObservers,
    StartCheck(u64),
    ReplyOffer { session_id: u64, download: bool },
    ReplyInstall(u64),
    CancelPermit(P),
    DisarmQuitTimeout,
    ReplyAppKitTerminate(bool),
    SafeExit,
    BeginInstallGate(u64),
}

/// Platform-neutral updater state machine wrapping [`UpdatePolicy`],
/// [`InstallGate`], and [`SparkleDriver`].
pub struct Controller<D: SparkleDriver, G: InstallGate, C: UpdaterClock> {
    driver: Arc<D>,
    gate: Arc<G>,
    clock: Arc<C>,
    on_change: Arc<dyn Fn(UpdaterSnapshot) + Send + Sync>,
    on_safe_exit: Arc<dyn Fn() + Send + Sync>,
    inner: Mutex<Inner<G::Permit>>,
}

impl<D: SparkleDriver + 'static, G: InstallGate + 'static, C: UpdaterClock + 'static>
    Controller<D, G, C>
{
    /// Probes the driver, initializes Sparkle if configured, registers native
    /// observers, and evaluates the launch catch-up check.
    #[must_use]
    pub fn start(
        driver: Arc<D>,
        gate: Arc<G>,
        clock: Arc<C>,
        initial_auto_check: bool,
        on_change: Arc<dyn Fn(UpdaterSnapshot) + Send + Sync>,
        on_safe_exit: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Self> {
        let probed = driver.probe_config();
        let controller = Arc::new(Self {
            driver,
            gate,
            clock,
            on_change,
            on_safe_exit,
            inner: Mutex::new(Inner::new(probed.clone(), initial_auto_check)),
        });

        if probed.is_none() {
            return controller;
        }

        let callbacks: Arc<dyn DriverCallbacks> = controller.clone();
        if controller.driver.start(callbacks).is_err() {
            let mut effects = Vec::new();
            {
                let mut inner = controller
                    .inner
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                inner.fail_closed_unconfigured(&mut effects);
            }
            controller.run_effects(effects);
            return controller;
        }

        let now = controller.clock.now_secs();
        let mut effects = vec![Effect::RegisterObservers];
        {
            let mut inner = controller
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if inner.auto_check_updates {
                inner.try_start_auto_check(CheckTrigger::Launch, now, &mut effects);
            } else {
                effects.push(Effect::DisarmTimer);
            }
        }
        controller.run_effects(effects);
        controller
    }

    /// Returns the current [`UpdaterSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> UpdaterSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .snapshot()
    }

    /// Returns the policy's bounded in-memory check scheduling history.
    #[must_use]
    pub fn check_history(&self) -> Vec<CheckHistoryEntry> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .policy
            .check_history()
            .to_vec()
    }

    /// Applies a saved `auto_check_updates` preference change with monotonic
    /// sequence protection so reordered notifications cannot overwrite newer
    /// committed saves.
    pub fn sync_auto_check_updates(&self, save_seq: u64, enabled: bool) {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if save_seq <= inner.last_save_seq {
                return;
            }
            inner.last_save_seq = save_seq;
            inner.auto_check_updates = enabled;
            if inner.policy.config().is_none() || inner.quit_state != QuitState::Idle {
                return;
            }
            if !enabled {
                if inner.timer_armed {
                    inner.timer_armed = false;
                    effects.push(Effect::DisarmTimer);
                }
            } else if !PhaseKind::from_status(&inner.status).blocks_background_auto_check() {
                inner.try_start_auto_check(CheckTrigger::Timer, now, &mut effects);
            }
        }
        self.run_effects(effects);
    }

    /// Executes an explicit user [`UpdaterAction`] and returns the resulting
    /// [`UpdaterSnapshot`]. Inapplicable actions are no-ops and emit no event.
    pub fn act(self: &Arc<Self>, action: UpdaterAction) -> UpdaterSnapshot {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.policy.config().is_none() || inner.quit_state != QuitState::Idle {
                return inner.snapshot();
            }
            let phase = PhaseKind::from_status(&inner.status);
            match action {
                UpdaterAction::Check => {
                    Self::handle_check_action(&mut inner, phase, now, &mut effects);
                }
                UpdaterAction::Download => {
                    Self::handle_download_action(&mut inner, phase, now, &mut effects);
                }
                UpdaterAction::Install => {
                    Self::handle_install_action(&mut inner, phase, now, &mut effects);
                }
            }
        }
        self.run_effects(effects);
        self.snapshot()
    }

    /// Requests an ordinary Quit (for example from the menu bar tray).
    /// Ordinary Quit never installs a staged update and completes exit at most
    /// once only on a verified safe path.
    pub fn request_ordinary_quit(&self) {
        let _decision = self.begin_ordinary_quit(QuitSource::Tray, false);
    }

    /// Tears down timers, observers, and native driver resources on `RunEvent::Exit`.
    pub fn shutdown(&self) {
        self.driver.disarm_timer();
        self.driver.disarm_quit_timeout();
        self.driver.unregister_observers();
        self.driver.shutdown();
    }

    fn handle_check_action(
        inner: &mut Inner<G::Permit>,
        phase: PhaseKind,
        now: u64,
        effects: &mut Vec<Effect<G::Permit>>,
    ) {
        match phase {
            PhaseKind::Idle
            | PhaseKind::UpToDate
            | PhaseKind::Available
            | PhaseKind::Error(
                UpdateErrorKind::Check
                | UpdateErrorKind::Download
                | UpdateErrorKind::Verify
                | UpdateErrorKind::Swap
                | UpdateErrorKind::Relaunch,
            ) => {
                if inner.token == TokenState::OfferPending
                    && let Some(old_sid) = inner.active_session_id
                {
                    effects.push(Effect::ReplyOffer {
                        session_id: old_sid,
                        download: false,
                    });
                    inner.clear_session();
                }
                inner.pending_retry = None;
                inner.offer = None;
                inner.try_start_check(CheckTrigger::Manual, now, effects);
            }
            PhaseKind::Checking => {
                let auto_check = inner.auto_check_updates;
                let _coalesced = inner
                    .policy
                    .request_check(CheckTrigger::Manual, now, auto_check);
            }
            PhaseKind::Unconfigured
            | PhaseKind::Downloading
            | PhaseKind::Verifying
            | PhaseKind::ReadyToRestart
            | PhaseKind::Blocked
            | PhaseKind::Installing => {}
        }
    }

    fn handle_download_action(
        inner: &mut Inner<G::Permit>,
        phase: PhaseKind,
        now: u64,
        effects: &mut Vec<Effect<G::Permit>>,
    ) {
        match phase {
            PhaseKind::Available => {
                let Some(config) = inner.config() else {
                    return;
                };
                if inner.token == TokenState::OfferPending
                    && let Some(sid) = inner.active_session_id
                {
                    inner.token = TokenState::None;
                    inner.pending_retry = None;
                    inner.status = UpdateStatus::Downloading {
                        config,
                        last_successful_check: inner.policy.last_successful_check(),
                        bytes_downloaded: 0,
                        bytes_total: None,
                    };
                    inner.queue_emit_if_changed(effects);
                    effects.push(Effect::ReplyOffer {
                        session_id: sid,
                        download: true,
                    });
                } else if let Some(expected) = inner.offer.as_ref().map(OfferIdentity::from_offer) {
                    inner.pending_retry = Some(PendingRetry::Download(expected));
                    inner.try_start_check(CheckTrigger::Manual, now, effects);
                }
            }
            PhaseKind::Error(UpdateErrorKind::Download | UpdateErrorKind::Verify) => {
                let Some(expected) = inner.offer.as_ref().map(OfferIdentity::from_offer) else {
                    return;
                };
                inner.pending_retry = Some(PendingRetry::Download(expected));
                inner.try_start_check(CheckTrigger::Manual, now, effects);
            }
            PhaseKind::Unconfigured
            | PhaseKind::Idle
            | PhaseKind::Checking
            | PhaseKind::UpToDate
            | PhaseKind::Downloading
            | PhaseKind::Verifying
            | PhaseKind::ReadyToRestart
            | PhaseKind::Blocked
            | PhaseKind::Installing
            | PhaseKind::Error(
                UpdateErrorKind::Check | UpdateErrorKind::Swap | UpdateErrorKind::Relaunch,
            ) => {}
        }
    }

    fn handle_install_action(
        inner: &mut Inner<G::Permit>,
        phase: PhaseKind,
        now: u64,
        effects: &mut Vec<Effect<G::Permit>>,
    ) {
        match phase {
            PhaseKind::ReadyToRestart
            | PhaseKind::Blocked
            | PhaseKind::Error(UpdateErrorKind::Swap) => {
                if inner.install_gating_session.is_some() || inner.token == TokenState::InstallSent
                {
                    return;
                }
                if inner.token == TokenState::InstallPending
                    && let Some(sid) = inner.active_session_id
                {
                    inner.install_gating_session = Some(sid);
                    effects.push(Effect::BeginInstallGate(sid));
                } else if let Some(expected) = inner.offer.as_ref().map(OfferIdentity::from_offer) {
                    inner.pending_retry = Some(PendingRetry::Install(expected));
                    inner.try_start_check(CheckTrigger::Manual, now, effects);
                }
            }
            PhaseKind::Unconfigured
            | PhaseKind::Idle
            | PhaseKind::Checking
            | PhaseKind::UpToDate
            | PhaseKind::Available
            | PhaseKind::Downloading
            | PhaseKind::Verifying
            | PhaseKind::Installing
            | PhaseKind::Error(
                UpdateErrorKind::Check
                | UpdateErrorKind::Download
                | UpdateErrorKind::Verify
                | UpdateErrorKind::Relaunch,
            ) => {}
        }
    }

    fn begin_ordinary_quit(
        &self,
        source: QuitSource,
        sparkle_authorized: bool,
    ) -> AppKitTerminateDecision {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        let (decision, cancel_sid) = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            Self::plan_ordinary_quit(&mut inner, source, sparkle_authorized, now, &mut effects)
        };
        self.run_effects(effects);
        match cancel_sid {
            Some(sid) => self.drive_quit_cancel(sid, source),
            None => decision,
        }
    }

    fn plan_ordinary_quit(
        inner: &mut Inner<G::Permit>,
        source: QuitSource,
        sparkle_authorized: bool,
        now: u64,
        effects: &mut Vec<Effect<G::Permit>>,
    ) -> (AppKitTerminateDecision, Option<u64>) {
        match inner.quit_state {
            QuitState::Completed => (AppKitTerminateDecision::TerminateNow, None),
            QuitState::Cancelling {
                ref mut tray_requested,
                ref mut appkit_waiting,
                ..
            } => {
                let decision = if source == QuitSource::AppKit {
                    *appkit_waiting = true;
                    AppKitTerminateDecision::TerminateLater
                } else {
                    *tray_requested = true;
                    AppKitTerminateDecision::TerminateCancel
                };
                (decision, None)
            }
            QuitState::Idle => {
                if PhaseKind::from_status(&inner.status) == PhaseKind::Installing {
                    if sparkle_authorized && inner.held_permit.is_some() {
                        inner.quit_state = QuitState::Completed;
                        effects.push(Effect::DisarmTimer);
                        effects.push(Effect::UnregisterObservers);
                        (AppKitTerminateDecision::TerminateNow, None)
                    } else {
                        (AppKitTerminateDecision::TerminateCancel, None)
                    }
                } else if let Some(sid) = inner.active_session_id {
                    inner.pending_retry = None;
                    inner.quit_state = QuitState::Cancelling {
                        session_id: sid,
                        tray_requested: source == QuitSource::Tray,
                        appkit_waiting: source == QuitSource::AppKit,
                        deadline_secs: now.saturating_add(QUIT_CANCEL_TIMEOUT_SECS),
                    };
                    effects.push(Effect::DisarmTimer);
                    (AppKitTerminateDecision::TerminateLater, Some(sid))
                } else {
                    inner.quit_state = QuitState::Completed;
                    effects.push(Effect::DisarmTimer);
                    effects.push(Effect::UnregisterObservers);
                    if source == QuitSource::Tray {
                        effects.push(Effect::SafeExit);
                    }
                    (AppKitTerminateDecision::TerminateNow, None)
                }
            }
        }
    }

    fn drive_quit_cancel(&self, sid: u64, source: QuitSource) -> AppKitTerminateDecision {
        match self.driver.cancel_for_ordinary_quit(sid) {
            QuitCancelStart::SafeNow => {
                let mut done_effects = Vec::new();
                {
                    let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                    if let QuitState::Cancelling {
                        session_id,
                        tray_requested,
                        appkit_waiting,
                        ..
                    } = inner.quit_state
                        && session_id == sid
                    {
                        inner.clear_session();
                        inner.quit_state = QuitState::Completed;
                        done_effects.push(Effect::DisarmQuitTimeout);
                        done_effects.push(Effect::UnregisterObservers);
                        if source == QuitSource::Tray {
                            if appkit_waiting {
                                done_effects.push(Effect::ReplyAppKitTerminate(true));
                            } else if tray_requested {
                                done_effects.push(Effect::SafeExit);
                            }
                        }
                    }
                }
                self.run_effects(done_effects);
                AppKitTerminateDecision::TerminateNow
            }
            QuitCancelStart::Pending => {
                let arm_timeout = {
                    let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                    matches!(
                        inner.quit_state,
                        QuitState::Cancelling { session_id, .. } if session_id == sid
                    )
                };
                if arm_timeout {
                    self.driver.arm_quit_timeout(sid, QUIT_CANCEL_TIMEOUT_SECS);
                }
                AppKitTerminateDecision::TerminateLater
            }
            QuitCancelStart::Failed => {
                let mut fail_effects = Vec::new();
                {
                    let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                    if let QuitState::Cancelling {
                        session_id,
                        appkit_waiting,
                        ..
                    } = inner.quit_state
                        && session_id == sid
                    {
                        inner.quit_state = QuitState::Idle;
                        fail_effects.push(Effect::DisarmQuitTimeout);
                        if source == QuitSource::Tray && appkit_waiting {
                            fail_effects.push(Effect::ReplyAppKitTerminate(false));
                        }
                        inner.queue_timer_reconcile(self.clock.now_secs(), &mut fail_effects);
                    }
                }
                self.run_effects(fail_effects);
                AppKitTerminateDecision::TerminateCancel
            }
        }
    }

    fn execute_install_gate(&self, session_id: u64) {
        let gate_result = self.gate.try_begin_update_install();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.install_gating_session == Some(session_id) {
                inner.install_gating_session = None;
            }
            let still_valid = inner.quit_state == QuitState::Idle
                && inner.active_session_id == Some(session_id)
                && inner.token == TokenState::InstallPending;
            if still_valid {
                let Some(config) = inner.config() else {
                    if let Ok(permit) = gate_result {
                        effects.push(Effect::CancelPermit(permit));
                    }
                    drop(inner);
                    self.run_effects(effects);
                    return;
                };
                let last_check = inner.policy.last_successful_check();
                match gate_result {
                    Ok(permit) => {
                        inner.held_permit = Some((session_id, permit));
                        inner.token = TokenState::InstallSent;
                        inner.status = UpdateStatus::Installing {
                            config,
                            last_successful_check: last_check,
                        };
                        inner.queue_emit_if_changed(&mut effects);
                        effects.push(Effect::ReplyInstall(session_id));
                    }
                    Err(UpdateInstallError::Busy(blockers)) => {
                        inner.status = UpdateStatus::Blocked {
                            config,
                            last_successful_check: last_check,
                            blockers,
                        };
                        inner.queue_emit_if_changed(&mut effects);
                    }
                    Err(UpdateInstallError::FlushFailed) => {
                        inner.status = UpdateStatus::Blocked {
                            config,
                            last_successful_check: last_check,
                            blockers: vec![UpdateBlocker::FlushFailed],
                        };
                        inner.queue_emit_if_changed(&mut effects);
                    }
                    Err(UpdateInstallError::AlreadyReserved | UpdateInstallError::ShutDown) => {}
                }
            } else if let Ok(permit) = gate_result {
                effects.push(Effect::CancelPermit(permit));
            }
        }
        self.run_effects(effects);
    }

    fn run_effects(&self, effects: Vec<Effect<G::Permit>>) {
        for effect in effects {
            match effect {
                Effect::Emit(snapshot) => (self.on_change)(*snapshot),
                Effect::ArmTimer(delay_secs) => self.driver.arm_timer(delay_secs),
                Effect::DisarmTimer => self.driver.disarm_timer(),
                Effect::RegisterObservers => self.driver.register_observers(),
                Effect::UnregisterObservers => self.driver.unregister_observers(),
                Effect::StartCheck(session_id) => {
                    if self.driver.start_check(session_id).is_err() {
                        self.handle_start_check_refusal(session_id);
                    }
                }
                Effect::ReplyOffer {
                    session_id,
                    download,
                } => {
                    if self.driver.reply_offer(session_id, download).is_err() && download {
                        self.handle_download_reply_failure(session_id);
                    }
                }
                Effect::ReplyInstall(session_id) => {
                    if self.driver.reply_install(session_id).is_err() {
                        self.handle_install_reply_failure(session_id);
                    }
                }
                Effect::CancelPermit(permit) => {
                    let _cancelled = self.gate.cancel_update_install(&permit);
                }
                Effect::DisarmQuitTimeout => self.driver.disarm_quit_timeout(),
                Effect::ReplyAppKitTerminate(allow) => self.driver.reply_appkit_terminate(allow),
                Effect::SafeExit => (self.on_safe_exit)(),
                Effect::BeginInstallGate(session_id) => self.execute_install_gate(session_id),
            }
        }
    }

    fn handle_start_check_refusal(&self, session_id: u64) {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.active_session_id != Some(session_id) {
                return;
            }
            inner.clear_session();
            inner.pending_retry = None;
            inner.offer = None;
            inner.status = inner.policy.record_check_failure(now, CheckFailure::Other);
            inner.queue_emit_if_changed(&mut effects);
            inner.queue_timer_reconcile(now, &mut effects);
        }
        self.run_effects(effects);
    }

    fn handle_download_reply_failure(&self, session_id: u64) {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.active_session_id != Some(session_id) {
                return;
            }
            inner.clear_session();
            inner.pending_retry = None;
            if let Some(config) = inner.config() {
                inner.status = UpdateStatus::error(
                    config,
                    inner.policy.last_successful_check(),
                    UpdateFailure::Download,
                );
                inner.queue_emit_if_changed(&mut effects);
                inner.queue_timer_reconcile(now, &mut effects);
            }
        }
        self.run_effects(effects);
    }

    fn handle_install_reply_failure(&self, session_id: u64) {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.active_session_id != Some(session_id) {
                return;
            }
            if let Some(permit) = inner.take_matching_permit(session_id) {
                effects.push(Effect::CancelPermit(permit));
            }
            inner.clear_session();
            inner.pending_retry = None;
            if let Some(config) = inner.config() {
                inner.status = UpdateStatus::error(
                    config,
                    inner.policy.last_successful_check(),
                    UpdateFailure::Swap,
                );
                inner.queue_emit_if_changed(&mut effects);
                inner.queue_timer_reconcile(now, &mut effects);
            }
        }
        self.run_effects(effects);
    }

    fn apply_accepted_offer(
        inner: &mut Inner<G::Permit>,
        session_id: u64,
        config: UpdateConfig,
        now: u64,
        offer: OfferedUpdate,
        effects: &mut Vec<Effect<G::Permit>>,
    ) {
        inner.status = inner.policy.record_available(now, offer.clone());
        let matches_retry = match inner.pending_retry.take() {
            Some(PendingRetry::Download(expected)) if expected.matches(&offer) => {
                Some(PendingRetry::Download(expected))
            }
            Some(PendingRetry::Install(expected)) if expected.matches(&offer) => {
                Some(PendingRetry::Install(expected))
            }
            Some(
                PendingRetry::Download(_)
                | PendingRetry::Install(_)
                | PendingRetry::InstallAfterDownload(_),
            )
            | None => None,
        };
        inner.offer = Some(offer);
        inner.token = TokenState::OfferPending;
        match matches_retry {
            Some(PendingRetry::Download(_)) => {
                inner.token = TokenState::None;
                inner.status = UpdateStatus::Downloading {
                    config,
                    last_successful_check: inner.policy.last_successful_check(),
                    bytes_downloaded: 0,
                    bytes_total: None,
                };
                inner.queue_emit_if_changed(effects);
                effects.push(Effect::ReplyOffer {
                    session_id,
                    download: true,
                });
            }
            Some(PendingRetry::Install(expected)) => {
                inner.token = TokenState::None;
                inner.pending_retry = Some(PendingRetry::InstallAfterDownload(expected));
                inner.status = UpdateStatus::Downloading {
                    config,
                    last_successful_check: inner.policy.last_successful_check(),
                    bytes_downloaded: 0,
                    bytes_total: None,
                };
                inner.queue_emit_if_changed(effects);
                effects.push(Effect::ReplyOffer {
                    session_id,
                    download: true,
                });
            }
            Some(PendingRetry::InstallAfterDownload(_)) | None => {
                inner.queue_emit_if_changed(effects);
            }
        }
        inner.queue_timer_reconcile(now, effects);
    }
}

impl<D: SparkleDriver + 'static, G: InstallGate + 'static, C: UpdaterClock + 'static>
    DriverCallbacks for Controller<D, G, C>
{
    fn on_trigger(&self, trigger: CheckTrigger) {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.policy.config().is_none() || inner.quit_state != QuitState::Idle {
                return;
            }
            if PhaseKind::from_status(&inner.status).blocks_background_auto_check() {
                return;
            }
            inner.try_start_auto_check(trigger, now, &mut effects);
        }
        self.run_effects(effects);
    }

    fn on_update_found(
        &self,
        session_id: u64,
        version: String,
        build: String,
        release_notes: Option<String>,
    ) {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let eligible = inner.quit_state == QuitState::Idle
                && inner.active_session_id == Some(session_id)
                && PhaseKind::from_status(&inner.status) == PhaseKind::Checking;
            let config = if eligible { inner.config() } else { None };
            if let Some(cfg) = config {
                match compare_positive_decimal_builds(&build, &cfg.installed_build) {
                    None => {
                        inner.clear_session();
                        inner.pending_retry = None;
                        inner.offer = None;
                        inner.status = inner.policy.record_check_failure(now, CheckFailure::Other);
                        effects.push(Effect::ReplyOffer {
                            session_id,
                            download: false,
                        });
                        inner.queue_emit_if_changed(&mut effects);
                        inner.queue_timer_reconcile(now, &mut effects);
                    }
                    Some(Ordering::Less | Ordering::Equal) => {
                        inner.clear_session();
                        inner.pending_retry = None;
                        inner.offer = None;
                        inner.status = inner.policy.record_up_to_date(now);
                        effects.push(Effect::ReplyOffer {
                            session_id,
                            download: false,
                        });
                        inner.queue_emit_if_changed(&mut effects);
                        inner.queue_timer_reconcile(now, &mut effects);
                    }
                    Some(Ordering::Greater) => {
                        let offer = OfferedUpdate {
                            version,
                            build,
                            release_notes: release_notes.filter(|s| !s.is_empty()),
                        };
                        Self::apply_accepted_offer(
                            &mut inner,
                            session_id,
                            cfg,
                            now,
                            offer,
                            &mut effects,
                        );
                    }
                }
            } else {
                effects.push(Effect::ReplyOffer {
                    session_id,
                    download: false,
                });
            }
        }
        self.run_effects(effects);
    }

    fn on_no_update(&self, session_id: u64) {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.quit_state != QuitState::Idle
                || inner.active_session_id != Some(session_id)
                || PhaseKind::from_status(&inner.status) != PhaseKind::Checking
            {
                return;
            }
            inner.clear_session();
            inner.pending_retry = None;
            inner.offer = None;
            inner.status = inner.policy.record_up_to_date(now);
            inner.queue_emit_if_changed(&mut effects);
            inner.queue_timer_reconcile(now, &mut effects);
        }
        self.run_effects(effects);
    }

    fn on_check_error(&self, session_id: u64, error: DriverCheckError) {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.quit_state != QuitState::Idle
                || inner.active_session_id != Some(session_id)
                || PhaseKind::from_status(&inner.status) != PhaseKind::Checking
            {
                return;
            }
            let failure = classify_check_error(inner.feed_is_private, error);
            inner.clear_session();
            inner.pending_retry = None;
            inner.offer = None;
            inner.status = inner.policy.record_check_failure(now, failure);
            inner.queue_emit_if_changed(&mut effects);
            inner.queue_timer_reconcile(now, &mut effects);
        }
        self.run_effects(effects);
    }

    fn on_download_progress(
        &self,
        session_id: u64,
        bytes_downloaded: u64,
        bytes_total: Option<u64>,
    ) {
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.quit_state != QuitState::Idle
                || inner.active_session_id != Some(session_id)
                || PhaseKind::from_status(&inner.status) != PhaseKind::Downloading
            {
                return;
            }
            let Some(config) = inner.config() else {
                return;
            };
            inner.status = UpdateStatus::Downloading {
                config,
                last_successful_check: inner.policy.last_successful_check(),
                bytes_downloaded: bytes_downloaded.min(MAX_SAFE_JS_INTEGER),
                bytes_total: bytes_total.map(|total| total.min(MAX_SAFE_JS_INTEGER)),
            };
            inner.queue_emit_if_changed(&mut effects);
        }
        self.run_effects(effects);
    }

    fn on_verifying(&self, session_id: u64) {
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.quit_state != QuitState::Idle
                || inner.active_session_id != Some(session_id)
                || PhaseKind::from_status(&inner.status) != PhaseKind::Downloading
            {
                return;
            }
            let Some(config) = inner.config() else {
                return;
            };
            inner.status = UpdateStatus::Verifying {
                config,
                last_successful_check: inner.policy.last_successful_check(),
            };
            inner.queue_emit_if_changed(&mut effects);
        }
        self.run_effects(effects);
    }

    fn on_ready_to_install(&self, session_id: u64) {
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let phase = PhaseKind::from_status(&inner.status);
            let valid_phase = matches!(phase, PhaseKind::Downloading | PhaseKind::Verifying);
            if inner.quit_state != QuitState::Idle
                || inner.active_session_id != Some(session_id)
                || !valid_phase
                || inner.token != TokenState::None
            {
                return;
            }
            let Some(config) = inner.config() else {
                return;
            };
            inner.token = TokenState::InstallPending;
            inner.status = UpdateStatus::ReadyToRestart {
                config,
                last_successful_check: inner.policy.last_successful_check(),
            };
            let retry_install = matches!(
                (&inner.pending_retry, &inner.offer),
                (Some(PendingRetry::InstallAfterDownload(expected)), Some(offer))
                    if expected.matches(offer)
            );
            inner.pending_retry = None;
            inner.queue_emit_if_changed(&mut effects);
            if retry_install && inner.install_gating_session.is_none() {
                inner.install_gating_session = Some(session_id);
                effects.push(Effect::BeginInstallGate(session_id));
            }
        }
        self.run_effects(effects);
    }

    fn on_install_auth_cancelled(&self, session_id: u64, can_retry_immediately: bool) {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let phase = PhaseKind::from_status(&inner.status);
            let valid = match phase {
                PhaseKind::Installing => true,
                PhaseKind::Verifying | PhaseKind::ReadyToRestart | PhaseKind::Blocked => {
                    !can_retry_immediately
                }
                PhaseKind::Unconfigured
                | PhaseKind::Idle
                | PhaseKind::Checking
                | PhaseKind::UpToDate
                | PhaseKind::Available
                | PhaseKind::Downloading
                | PhaseKind::Error(_) => false,
            };
            if inner.quit_state != QuitState::Idle
                || inner.active_session_id != Some(session_id)
                || !valid
            {
                return;
            }
            if let Some(permit) = inner.take_matching_permit(session_id) {
                effects.push(Effect::CancelPermit(permit));
            }
            let Some(config) = inner.config() else {
                drop(inner);
                self.run_effects(effects);
                return;
            };
            if can_retry_immediately {
                inner.token = TokenState::InstallPending;
                inner.status = UpdateStatus::ReadyToRestart {
                    config,
                    last_successful_check: inner.policy.last_successful_check(),
                };
            } else {
                inner.clear_session();
                if let Some(offer) = inner.offer.clone() {
                    inner.status = UpdateStatus::Available {
                        config,
                        last_successful_check: inner.policy.last_successful_check(),
                        version: offer.version,
                        build: offer.build,
                        release_notes: offer.release_notes,
                    };
                } else {
                    inner.status = UpdateStatus::Idle {
                        config,
                        last_successful_check: inner.policy.last_successful_check(),
                    };
                }
                inner.queue_timer_reconcile(now, &mut effects);
            }
            inner.queue_emit_if_changed(&mut effects);
        }
        self.run_effects(effects);
    }

    fn on_phase_error(&self, session_id: u64, failure: UpdateFailure) {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.quit_state != QuitState::Idle || inner.active_session_id != Some(session_id) {
                return;
            }
            let phase = PhaseKind::from_status(&inner.status);
            let valid = match failure {
                UpdateFailure::Download => matches!(phase, PhaseKind::Downloading),
                UpdateFailure::Verify => {
                    matches!(phase, PhaseKind::Downloading | PhaseKind::Verifying)
                }
                UpdateFailure::Swap | UpdateFailure::Relaunch => {
                    matches!(
                        phase,
                        PhaseKind::Installing | PhaseKind::ReadyToRestart | PhaseKind::Blocked
                    )
                }
                UpdateFailure::Check(_) => false,
            };
            if !valid {
                return;
            }
            if let Some(permit) = inner.take_matching_permit(session_id) {
                effects.push(Effect::CancelPermit(permit));
            }
            inner.clear_session();
            inner.pending_retry = None;
            if let Some(config) = inner.config() {
                inner.status =
                    UpdateStatus::error(config, inner.policy.last_successful_check(), failure);
                inner.queue_emit_if_changed(&mut effects);
                if !PhaseKind::from_status(&inner.status).blocks_background_auto_check() {
                    inner.queue_timer_reconcile(now, &mut effects);
                }
            }
        }
        self.run_effects(effects);
    }

    fn on_quit_cancel_confirmed(&self, session_id: u64) {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let QuitState::Cancelling {
                session_id: expected_sid,
                tray_requested,
                appkit_waiting,
                ..
            } = inner.quit_state
            {
                if expected_sid != session_id {
                    return;
                }
                inner.clear_session();
                inner.quit_state = QuitState::Completed;
                effects.push(Effect::DisarmQuitTimeout);
                effects.push(Effect::UnregisterObservers);
                if appkit_waiting {
                    effects.push(Effect::ReplyAppKitTerminate(true));
                } else if tray_requested {
                    effects.push(Effect::SafeExit);
                }
            } else {
                inner.recover_late_quit_cancel(session_id, now, &mut effects);
            }
        }
        self.run_effects(effects);
    }

    fn on_quit_cancel_failed(&self, session_id: u64) {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let QuitState::Cancelling {
                session_id: expected_sid,
                appkit_waiting,
                ..
            } = inner.quit_state
            else {
                return;
            };
            if expected_sid != session_id {
                return;
            }
            inner.quit_state = QuitState::Idle;
            effects.push(Effect::DisarmQuitTimeout);
            if appkit_waiting {
                effects.push(Effect::ReplyAppKitTerminate(false));
            }
            inner.queue_timer_reconcile(now, &mut effects);
        }
        self.run_effects(effects);
    }

    fn on_quit_cancel_timeout(&self, session_id: u64) {
        let now = self.clock.now_secs();
        let mut effects = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let QuitState::Cancelling {
                session_id: expected_sid,
                appkit_waiting,
                deadline_secs,
                ..
            } = inner.quit_state
            else {
                return;
            };
            if expected_sid != session_id || now < deadline_secs {
                return;
            }
            inner.quit_state = QuitState::Idle;
            effects.push(Effect::DisarmQuitTimeout);
            if appkit_waiting {
                effects.push(Effect::ReplyAppKitTerminate(false));
            }
            inner.queue_timer_reconcile(now, &mut effects);
        }
        self.run_effects(effects);
    }

    fn on_appkit_should_terminate(&self, sparkle_authorized: bool) -> AppKitTerminateDecision {
        self.begin_ordinary_quit(QuitSource::AppKit, sparkle_authorized)
    }
}

#[cfg(target_os = "macos")]
type PlatformDriver = macos::MacosDriver;

#[cfg(not(target_os = "macos"))]
type PlatformDriver = InertDriver;

/// App-lifetime updater handle managed by `apps/desktop/src-tauri`.
#[derive(Clone)]
pub struct Updater {
    engine: Engine,
    controller: Arc<Controller<PlatformDriver, Engine, SystemClock>>,
    save_seq: Arc<AtomicU64>,
    settings_sync_lock: Arc<Mutex<()>>,
}

impl Updater {
    /// Starts the platform updater controller bound to `engine`.
    ///
    /// On macOS, probes `Info.plist` and dynamically loads the validated
    /// embedded `Sparkle.framework`, connecting both native scheduling and
    /// `AppKit` `applicationShouldTerminate:` to the ordinary quit flow. On
    /// non-macOS targets, installs the inert adapter reporting `Unconfigured`.
    #[must_use]
    pub fn start(
        engine: Engine,
        on_change: Arc<dyn Fn(UpdaterSnapshot) + Send + Sync>,
        on_safe_exit: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let initial_auto_check = engine.settings().auto_check_updates;
        #[cfg(target_os = "macos")]
        let driver = Arc::new(macos::MacosDriver::new());
        #[cfg(not(target_os = "macos"))]
        let driver = Arc::new(InertDriver);
        let controller = Controller::start(
            driver,
            Arc::new(engine.clone()),
            Arc::new(SystemClock),
            initial_auto_check,
            on_change,
            on_safe_exit,
        );
        Self {
            engine,
            controller,
            save_seq: Arc::new(AtomicU64::new(0)),
            settings_sync_lock: Arc::new(Mutex::new(())),
        }
    }

    /// Returns the current updater envelope (`status` and retained `offer`).
    #[must_use]
    pub fn snapshot(&self) -> UpdaterSnapshot {
        self.controller.snapshot()
    }

    /// Applies an explicit user [`UpdaterAction`] and returns the resulting envelope.
    #[must_use]
    pub fn act(&self, action: UpdaterAction) -> UpdaterSnapshot {
        self.controller.act(action)
    }

    /// Reconciles `auto_check_updates` from the latest committed engine
    /// settings after `settings_set` succeeds.
    pub fn on_settings_saved(&self) {
        let _guard = self
            .settings_sync_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let enabled = self.engine.settings().auto_check_updates;
        let seq = self
            .save_seq
            .fetch_add(1, AtomicOrdering::SeqCst)
            .saturating_add(1);
        self.controller.sync_auto_check_updates(seq, enabled);
    }

    /// Routes an ordinary tray Quit through the updater's fail-closed
    /// cancellation state machine before invoking `on_safe_exit`.
    pub fn request_ordinary_quit(&self) {
        self.controller.request_ordinary_quit();
    }

    /// Tears down timers, observers, and native updater resources on exit.
    pub fn shutdown(&self) {
        self.controller.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering as AtomicOrdering};
    use std::sync::{Arc, Mutex, PoisonError};

    use scriber_core::cleanup;
    use scriber_core::updater::{
        AUTO_CHECK_INTERVAL_SECS, CheckDecision, CheckDeferReason, CheckFailure, CheckTrigger,
        INITIAL_RETRY_DELAY_SECS, OfferedUpdate, UpdateBlocker, UpdateChannel, UpdateConfig,
        UpdateErrorKind, UpdateFailure, UpdateStatus, UpdaterAction, UpdaterSnapshot,
    };
    use scriber_engine::{
        Action, Adapters, Cleaner, Clock, Downloader, Encoder, Engine, EngineConfig, EngineError,
        LocalTime, Phrase, PortError, SpeechModel, StreamRecorder, Summarizer, TranscribeHint,
        Transcriber, Transcription, UpdateInstallError, Warmer,
    };

    use super::{
        AppKitTerminateDecision, Controller, DriverCallbacks, DriverCheckError, DriverConfig,
        DriverError, InertDriver, InstallGate, PhaseKind, QUIT_CANCEL_TIMEOUT_SECS,
        QuitCancelStart, SparkleDriver, SystemClock, TokenState, Updater, UpdaterClock,
        classify_check_error, compare_positive_decimal_builds, is_positive_decimal_build,
        is_private_network_host,
    };

    struct FakeClock(AtomicU64);

    impl FakeClock {
        fn new(now: u64) -> Self {
            Self(AtomicU64::new(now))
        }

        fn advance(&self, secs: u64) {
            let next = self.now_secs().saturating_add(secs);
            self.0.store(next, AtomicOrdering::SeqCst);
        }
    }

    impl UpdaterClock for FakeClock {
        fn now_secs(&self) -> u64 {
            self.0.load(AtomicOrdering::SeqCst)
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum EffectLog {
        Start,
        ArmTimer(u64),
        DisarmTimer,
        RegisterObservers,
        UnregisterObservers,
        StartCheck(u64),
        ReplyOffer(u64, bool),
        ReplyInstall(u64),
        CancelForQuit(u64),
        ArmQuitTimeout(u64, u64),
        DisarmQuitTimeout,
        ReplyAppKitTerminate(bool),
        Shutdown,
        GateTryBegin,
        GateCancel(u64, bool),
        SafeExit,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FakePermit(u64);

    struct FakeGateState {
        next_id: u64,
        held: Option<u64>,
        next_error: Option<UpdateInstallError>,
    }

    struct FakeGate {
        state: Mutex<FakeGateState>,
        log: Arc<Mutex<Vec<EffectLog>>>,
    }

    impl FakeGate {
        fn new(log: Arc<Mutex<Vec<EffectLog>>>) -> Self {
            Self {
                state: Mutex::new(FakeGateState {
                    next_id: 0,
                    held: None,
                    next_error: None,
                }),
                log,
            }
        }

        fn set_error(&self, err: Option<UpdateInstallError>) {
            self.state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .next_error = err;
        }

        fn held_id(&self) -> Option<u64> {
            self.state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .held
        }
    }

    impl InstallGate for FakeGate {
        type Permit = FakePermit;

        fn try_begin_update_install(&self) -> Result<Self::Permit, UpdateInstallError> {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::GateTryBegin);
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(err) = st.next_error.clone() {
                return Err(err);
            }
            if st.held.is_some() {
                return Err(UpdateInstallError::AlreadyReserved);
            }
            st.next_id = st.next_id.saturating_add(1);
            st.held = Some(st.next_id);
            Ok(FakePermit(st.next_id))
        }

        fn cancel_update_install(&self, permit: &Self::Permit) -> bool {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let ok = st.held == Some(permit.0);
            if ok {
                st.held = None;
            }
            drop(st);
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::GateCancel(permit.0, ok));
            ok
        }
    }

    struct FakeDriver {
        config: Option<DriverConfig>,
        refuse_start: AtomicBool,
        refuse_start_check: AtomicBool,
        refuse_reply_offer: AtomicBool,
        refuse_reply_install: AtomicBool,
        quit_cancel_start: Mutex<QuitCancelStart>,
        log: Arc<Mutex<Vec<EffectLog>>>,
    }

    impl FakeDriver {
        fn new(config: Option<DriverConfig>, log: Arc<Mutex<Vec<EffectLog>>>) -> Self {
            Self {
                config,
                refuse_start: AtomicBool::new(false),
                refuse_start_check: AtomicBool::new(false),
                refuse_reply_offer: AtomicBool::new(false),
                refuse_reply_install: AtomicBool::new(false),
                quit_cancel_start: Mutex::new(QuitCancelStart::Pending),
                log,
            }
        }

        fn set_quit_cancel(&self, start: QuitCancelStart) {
            *self
                .quit_cancel_start
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = start;
        }
    }

    impl SparkleDriver for FakeDriver {
        fn probe_config(&self) -> Option<DriverConfig> {
            self.config.clone()
        }

        fn start(&self, _callbacks: Arc<dyn DriverCallbacks>) -> Result<(), DriverError> {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::Start);
            if self.refuse_start.load(AtomicOrdering::SeqCst) {
                return Err(DriverError);
            }
            Ok(())
        }

        fn arm_timer(&self, delay_secs: u64) {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::ArmTimer(delay_secs));
        }

        fn disarm_timer(&self) {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::DisarmTimer);
        }

        fn register_observers(&self) {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::RegisterObservers);
        }

        fn unregister_observers(&self) {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::UnregisterObservers);
        }

        fn start_check(&self, session_id: u64) -> Result<(), DriverError> {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::StartCheck(session_id));
            if self.refuse_start_check.load(AtomicOrdering::SeqCst) {
                Err(DriverError)
            } else {
                Ok(())
            }
        }

        fn reply_offer(&self, session_id: u64, download: bool) -> Result<(), DriverError> {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::ReplyOffer(session_id, download));
            if self.refuse_reply_offer.load(AtomicOrdering::SeqCst) {
                Err(DriverError)
            } else {
                Ok(())
            }
        }

        fn reply_install(&self, session_id: u64) -> Result<(), DriverError> {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::ReplyInstall(session_id));
            if self.refuse_reply_install.load(AtomicOrdering::SeqCst) {
                Err(DriverError)
            } else {
                Ok(())
            }
        }

        fn cancel_for_ordinary_quit(&self, session_id: u64) -> QuitCancelStart {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::CancelForQuit(session_id));
            *self
                .quit_cancel_start
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        }

        fn arm_quit_timeout(&self, session_id: u64, delay_secs: u64) {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::ArmQuitTimeout(session_id, delay_secs));
        }

        fn disarm_quit_timeout(&self) {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::DisarmQuitTimeout);
        }

        fn reply_appkit_terminate(&self, allow: bool) {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::ReplyAppKitTerminate(allow));
        }

        fn shutdown(&self) {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EffectLog::Shutdown);
        }
    }

    fn stable_cfg(feed_is_private: bool) -> DriverConfig {
        DriverConfig {
            config: UpdateConfig {
                channel: UpdateChannel::Stable,
                installed_version: "0.21.0".to_string(),
                installed_build: "30".to_string(),
            },
            feed_is_private,
        }
    }

    struct Harness {
        controller: Arc<Controller<FakeDriver, FakeGate, FakeClock>>,
        driver: Arc<FakeDriver>,
        gate: Arc<FakeGate>,
        clock: Arc<FakeClock>,
        log: Arc<Mutex<Vec<EffectLog>>>,
        events: Arc<Mutex<Vec<UpdaterSnapshot>>>,
        safe_exits: Arc<AtomicUsize>,
    }

    impl Harness {
        fn new(config: Option<DriverConfig>, auto_check: bool, now: u64) -> Self {
            Self::build(config, auto_check, now, false)
        }

        fn build(
            config: Option<DriverConfig>,
            auto_check: bool,
            now: u64,
            refuse_start: bool,
        ) -> Self {
            let log = Arc::new(Mutex::new(Vec::new()));
            let driver = Arc::new(FakeDriver::new(config, Arc::clone(&log)));
            driver
                .refuse_start
                .store(refuse_start, AtomicOrdering::SeqCst);
            let gate = Arc::new(FakeGate::new(Arc::clone(&log)));
            let clock = Arc::new(FakeClock::new(now));
            let events = Arc::new(Mutex::new(Vec::new()));
            let safe_exits = Arc::new(AtomicUsize::new(0));

            let ev_sink = Arc::clone(&events);
            let exit_count = Arc::clone(&safe_exits);
            let exit_log = Arc::clone(&log);
            let controller = Controller::start(
                Arc::clone(&driver),
                Arc::clone(&gate),
                Arc::clone(&clock),
                auto_check,
                Arc::new(move |snap| {
                    ev_sink
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(snap);
                }),
                Arc::new(move || {
                    let _prev = exit_count.fetch_add(1, AtomicOrdering::SeqCst);
                    exit_log
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(EffectLog::SafeExit);
                }),
            );
            Self {
                controller,
                driver,
                gate,
                clock,
                log,
                events,
                safe_exits,
            }
        }

        fn take_log(&self) -> Vec<EffectLog> {
            std::mem::take(&mut *self.log.lock().unwrap_or_else(PoisonError::into_inner))
        }

        fn clear_log(&self) {
            let _cleared = self.take_log();
        }

        fn take_events(&self) -> Vec<UpdaterSnapshot> {
            std::mem::take(&mut *self.events.lock().unwrap_or_else(PoisonError::into_inner))
        }

        fn clear_events(&self) {
            let _cleared = self.take_events();
        }

        fn act_ignored(&self, action: UpdaterAction) {
            let _snap = self.controller.act(action);
        }

        fn drive_ready(&self, sid: u64, version: &str, build: &str) {
            self.act_ignored(UpdaterAction::Check);
            self.controller
                .on_update_found(sid, version.to_string(), build.to_string(), None);
            self.act_ignored(UpdaterAction::Download);
            self.controller.on_verifying(sid);
            self.controller.on_ready_to_install(sid);
        }
    }

    // ---- Inert non-Mac adapter & source inspection tests -------------------

    #[test]
    fn inert_driver_and_unconfigured_controller_stay_unconfigured() {
        assert!(
            SystemClock.now_secs() > 0,
            "SystemClock returns positive Unix seconds"
        );
        let inert = InertDriver;
        assert_eq!(inert.probe_config(), None, "inert driver has no config");
        assert_eq!(
            inert.cancel_for_ordinary_quit(1),
            QuitCancelStart::SafeNow,
            "inert quit cancel is immediately safe"
        );
        assert!(inert.start_check(1).is_err(), "inert start_check fails");
        assert!(
            inert.reply_offer(1, true).is_err(),
            "inert reply_offer fails"
        );
        assert!(inert.reply_install(1).is_err(), "inert reply_install fails");
        inert.arm_timer(10);
        inert.disarm_timer();
        inert.register_observers();
        inert.unregister_observers();
        inert.arm_quit_timeout(1, 5);
        inert.disarm_quit_timeout();
        inert.reply_appkit_terminate(true);
        inert.shutdown();

        let h = Harness::new(None, true, 1_776_000_000);
        assert_eq!(
            h.controller.snapshot(),
            UpdaterSnapshot {
                status: UpdateStatus::Unconfigured,
                offer: None,
            },
            "unconfigured controller reports Unconfigured with null offer"
        );
        assert!(
            h.take_log().is_empty(),
            "unconfigured startup performs zero driver calls"
        );
        for action in [
            UpdaterAction::Check,
            UpdaterAction::Download,
            UpdaterAction::Install,
        ] {
            assert_eq!(
                h.controller.act(action),
                UpdaterSnapshot {
                    status: UpdateStatus::Unconfigured,
                    offer: None,
                },
                "unconfigured action {action:?} is inert"
            );
        }
        h.controller.sync_auto_check_updates(1, true);
        assert!(
            h.take_events().is_empty(),
            "inert actions emit zero redundant events"
        );
        h.controller.request_ordinary_quit();
        h.controller.request_ordinary_quit();
        assert_eq!(
            h.safe_exits.load(AtomicOrdering::SeqCst),
            1,
            "ordinary quit on unconfigured completes once immediately"
        );
    }

    #[test]
    fn macos_build_inputs_link_sdk_only_and_load_sparkle_at_runtime() {
        let build_rs = include_str!("../build.rs");
        let bridge_m = include_str!("../objc/sparkle_bridge.m");
        let macos_rs = include_str!("macos.rs");

        assert!(
            !build_rs.contains("framework=Sparkle") && !build_rs.contains("Sparkle.framework\");"),
            "build.rs must never link Sparkle.framework at build time"
        );
        assert!(
            build_rs.contains("framework=Foundation")
                && build_rs.contains("framework=AppKit")
                && build_rs.contains("framework=Security"),
            "build.rs links Apple SDK frameworks only"
        );
        assert!(
            !bridge_m.contains("<Sparkle/") && !bridge_m.contains("\"Sparkle.h\""),
            "objc/sparkle_bridge.m must not import Sparkle headers"
        );
        assert!(
            bridge_m.contains("Contents/Frameworks")
                && bridge_m.contains("Sparkle.framework")
                && bridge_m.contains("loadAndReturnError:")
                && bridge_m.contains("SecStaticCodeCheckValidity")
                && bridge_m.contains("NSWorkspaceDidWakeNotification")
                && bridge_m.contains("NSApplicationDidBecomeActiveNotification")
                && bridge_m.contains("applicationShouldTerminate:")
                && bridge_m.contains("SCRIBER_SAFE_EXIT_ALLOW"),
            "objc/sparkle_bridge.m validates and loads embedded Sparkle at runtime and hooks wake, foreground, and AppKit termination"
        );
        assert!(
            bridge_m.contains("reply(ScriberSparkleChoiceSkip);")
                && bridge_m.contains("SCRIBER_PHASE_ERR_RELAUNCH")
                && bridge_m.contains("if (!relaunched && self.callbacks.on_phase_error != NULL)")
                && bridge_m.contains("bridge.insideCancelForQuit = YES;")
                && bridge_m.contains("if (bridge.currentPhase == 2)")
                && bridge_m.contains("strongSelf.waitingForQuitCancel = NO;"),
            "objc/sparkle_bridge.m uses Skip for ready-to-install cancel, reports relaunched==NO, waits during Verifying, clears waitingForQuitCancel on timeout, and guards sync cancel callbacks"
        );
        assert_sparkle_error_codes(bridge_m);
        assert_sparkle_check_setup(bridge_m);
        assert_sparkle_phase_routing(bridge_m);
        assert!(
            macos_rs.contains("fn running_handle(&self) -> Option<Arc<NativeHandle>>")
                && macos_rs.contains("scriber_sparkle_teardown"),
            "src/macos.rs clones Arc<NativeHandle> outside the mutex before FFI calls and separates teardown from destroy"
        );
    }

    fn bridge_section<'a>(bridge: &'a str, start: &str, end: &str) -> &'a str {
        bridge
            .split_once(start)
            .unwrap()
            .1
            .split_once(end)
            .unwrap()
            .0
    }

    fn assert_sparkle_error_codes(bridge_m: &str) {
        let errors = bridge_section(bridge_m, "static NSString *const kSparkleErrorDomain", "};");
        for constant in [
            "kSUNoPublicDSAFoundError = 1,",
            "kSUInsufficientSigningError = 2,",
            "kSUInsecureFeedURLError = 3,",
            "kSUInvalidFeedURLError = 4,",
            "kSUAppcastParseError = 1000,",
            "kSUNoUpdateError = 1001,",
            "kSUAppcastError = 1002,",
            "kSURunningFromDiskImageError = 1003,",
            "kSUResumeAppcastError = 1004,",
            "kSURunningTranslocated = 1005,",
            "kSUTemporaryDirectoryError = 2000,",
            "kSUDownloadError = 2001,",
            "kSUUnarchivingError = 3000,",
            "kSUSignatureError = 3001,",
            "kSUValidationError = 3002,",
            "kSUFileCopyFailure = 4000,",
            "kSUAuthenticationFailure = 4001,",
            "kSUMissingUpdateError = 4002,",
            "kSUMissingInstallerToolError = 4003,",
            "kSURelaunchError = 4004,",
            "kSUInstallationError = 4005,",
            "kSUDowngradeError = 4006,",
            "kSUInstallationCanceledError = 4007,",
            "kSUInstallationAuthorizeLaterError = 4008,",
            "kSUNotValidUpdateError = 4009,",
            "kSUAgentInvalidationError = 4010,",
            "kSUInstallationWriteNoPermissionError = 4012,",
        ] {
            assert!(
                errors.lines().any(|line| line.trim() == constant),
                "{constant}"
            );
        }
        assert!(!bridge_m.contains("kSUInstallationRootInteractiveError"));
    }

    fn assert_sparkle_check_setup(bridge_m: &str) {
        let probe = bridge_section(
            bridge_m,
            "ScriberSparkleProbeResult scriber_sparkle_probe(void)",
            "void scriber_sparkle_probe_free",
        );
        assert!(probe.contains("@autoreleasepool"));
        assert!(probe.contains("validate_embedded_sparkle_bundle(mainBundle)"));
        assert!(!probe.contains("run_on_main_sync") && !probe.contains("dispatch_sync"));

        assert!(!bridge_m.contains("updaterShouldPromptForPermissionOnLaunch:"));
        for selector in [
            "updaterShouldPromptForPermissionToCheckForUpdates:",
            "shouldDownloadReleaseNotesForUpdate:",
        ] {
            assert!(bridge_section(bridge_m, selector, "\n}").contains("return NO;"));
        }
        let classification = bridge_section(
            bridge_m,
            "static uint32_t classify_ns_check_error(",
            "if ([domain isEqualToString:NSURLErrorDomain])",
        );
        for code in [
            "kSUNoPublicDSAFoundError",
            "kSUInsufficientSigningError",
            "kSUInsecureFeedURLError",
            "kSUInvalidFeedURLError",
            "kSUAppcastParseError",
            "kSUAppcastError",
            "kSUResumeAppcastError",
            "kSUSignatureError",
            "kSUValidationError",
            "kSUNotValidUpdateError",
        ] {
            assert!(classification.contains(&format!("case {code}:")), "{code}");
        }
        assert!(classification.contains("return SCRIBER_CHECK_ERR_FEED_OR_SIG;"));
        let permission = bridge_section(bridge_m, "mayPerformUpdateCheck:", "\n}");
        assert!(permission.contains("!self.tornDown && self.allowSparkleCheck"));
        assert!(
            permission.contains("if (error != NULL)") && permission.contains("*error = [NSError")
        );

        let startup = bridge_section(
            bridge_m,
            "void *scriber_sparkle_create_and_start(",
            "void scriber_sparkle_arm_timer(",
        );
        let before_start = startup.split_once("[updater startUpdater:").unwrap().0;
        for setting in [
            "clearFeedURLFromUserDefaults",
            "setSendsSystemProfile:NO",
            "setAutomaticallyChecksForUpdates:NO",
            "setAutomaticallyDownloadsUpdates:NO",
        ] {
            assert!(before_start.contains(setting), "{setting}");
        }
        let check = bridge_section(
            bridge_m,
            "bool scriber_sparkle_start_check(",
            "bool scriber_sparkle_reply_offer(",
        );
        let before_check = check
            .split_once("[bridge.updater canCheckForUpdates]")
            .unwrap()
            .0;
        assert!(before_check.contains("run_on_main_sync"));
        assert!(before_check.contains("if (gSwizzledDelegateClass == Nil)"));
        assert!(before_check.contains("[bridge installAppKitTerminationHook];"));
        assert!(before_check.contains("bridge.allowSparkleCheck = YES;"));

        let offer = bridge_section(
            bridge_m,
            "showUpdateFoundWithAppcastItem:",
            "showUpdateReleaseNotesWithDownloadData:",
        );
        let before_retention = offer
            .split_once("self.pendingOfferReply = reply;")
            .unwrap()
            .0;
        for rejection in [
            "[appcastItem signingValidationStatus] != 1",
            "[appcastItem isInformationOnlyUpdate]",
            "self.currentPhase = 0;",
            "reply(ScriberSparkleChoiceDismiss);",
            "sid, SCRIBER_CHECK_ERR_FEED_OR_SIG",
        ] {
            assert!(before_retention.contains(rejection), "{rejection}");
        }
        assert!(!before_retention.contains("on_update_found"));
    }

    fn assert_sparkle_phase_routing(bridge_m: &str) {
        let error = bridge_section(
            bridge_m,
            "showUpdaterError:",
            "showDownloadInitiatedWithCancellation:",
        );
        let before_reset = error.split_once("self.currentPhase = 0;").unwrap().0;
        assert!(before_reset.contains("phase = self.currentPhase;"));
        let (check_error, phase_error) = error.split_once("BOOL sparkleError").unwrap();
        assert!(check_error.contains("if (phase == 0)"));
        assert!(check_error.contains("sid, classify_ns_check_error(error)"));
        assert!(phase_error.contains("phase == 2 || phase == 3 || phase == 4"));
        assert!(phase_error.contains(
            "kSUInstallationCanceledError || code == kSUInstallationAuthorizeLaterError"
        ));
        assert!(phase_error.contains("on_install_auth_cancelled(self.callbacks.ctx, sid, false)"));
        let download = phase_error
            .split_once("case 1:")
            .unwrap()
            .1
            .split_once("case 2:")
            .unwrap()
            .0;
        for code in [
            "kSUUnarchivingError",
            "kSUSignatureError",
            "kSUValidationError",
        ] {
            assert!(download.contains(code), "{code}");
        }
        assert!(download.contains("SCRIBER_PHASE_ERR_VERIFY : SCRIBER_PHASE_ERR_DOWNLOAD"));
        assert!(
            phase_error.contains("case 2:\n            phaseError = SCRIBER_PHASE_ERR_VERIFY;")
        );
        assert!(phase_error.contains("case 3:\n        case 4:"));
        assert!(phase_error.contains("sparkleError && code == kSURelaunchError"));
        assert!(phase_error.contains("SCRIBER_PHASE_ERR_RELAUNCH : SCRIBER_PHASE_ERR_SWAP"));
        assert!(phase_error.contains("on_phase_error(self.callbacks.ctx, sid, phaseError)"));
        let abort = bridge_section(
            bridge_m,
            "didAbortWithError:",
            "// ---- Silent SPUUserDriver",
        );
        assert!(abort.contains("phase == 2 || phase == 4"));
        assert!(abort.contains("self.currentPhase = 0;"));
        assert!(abort.contains("on_install_auth_cancelled(self.callbacks.ctx, sid, false)"));
    }

    // ---- AC 3: Scheduling, start refusal, reordered preference saves -------

    #[test]
    fn driver_start_refusal_and_reordered_preference_saves() {
        let refused = Harness::build(Some(stable_cfg(false)), true, 1_000, true);
        assert_eq!(
            refused.controller.snapshot(),
            UpdaterSnapshot {
                status: UpdateStatus::Unconfigured,
                offer: None,
            },
            "driver start refusal fails closed to Unconfigured"
        );
        assert_eq!(
            refused.take_log(),
            vec![EffectLog::Start],
            "start refusal registers no observers and arms no timers"
        );

        let h = Harness::new(Some(stable_cfg(false)), false, 10_000);
        assert_eq!(
            h.take_log(),
            vec![
                EffectLog::Start,
                EffectLog::RegisterObservers,
                EffectLog::DisarmTimer,
            ],
            "opt-out startup registers observers and disarms timer"
        );
        h.controller.on_trigger(CheckTrigger::Wake);
        h.controller.on_trigger(CheckTrigger::Foreground);
        h.controller.on_trigger(CheckTrigger::Timer);
        assert!(
            h.take_log().is_empty(),
            "disabled auto-check defers all automatic triggers"
        );

        // Reordered saves: seq 2 (false) then stale seq 1 (true) keeps false.
        h.controller.sync_auto_check_updates(2, false);
        h.controller.sync_auto_check_updates(1, true);
        assert!(
            h.take_log().is_empty(),
            "stale lower-sequence save is ignored"
        );

        // Enabling when due starts check 1; wake & foreground coalesce.
        h.controller.sync_auto_check_updates(3, true);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::StartCheck(1)],
            "enabling when due starts check 1"
        );
        h.controller.on_trigger(CheckTrigger::Wake);
        h.controller.on_trigger(CheckTrigger::Foreground);
        assert!(
            h.take_log().is_empty(),
            "wake and foreground coalesce onto in-flight check 1"
        );
        h.controller.on_no_update(1);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::ArmTimer(AUTO_CHECK_INTERVAL_SECS)],
            "upToDate arms 24h daily timer"
        );
    }

    #[test]
    fn scheduling_deadlines_start_check_refusal_and_session_races() {
        let h = Harness::new(Some(stable_cfg(false)), true, 10_000);
        assert_eq!(
            h.take_log(),
            vec![
                EffectLog::Start,
                EffectLog::RegisterObservers,
                EffectLog::StartCheck(1),
            ],
            "opt-in startup runs initial launch check"
        );
        h.controller.on_no_update(1);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::ArmTimer(AUTO_CHECK_INTERVAL_SECS)],
            "arms 24h timer"
        );

        // Before 24h deadline, wake defers and reconciles remaining delay.
        h.clock.advance(3_600);
        h.controller.on_trigger(CheckTrigger::Wake);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::ArmTimer(AUTO_CHECK_INTERVAL_SECS - 3_600)],
            "wake before deadline re-arms remaining delay"
        );

        // Toggle off then on before deadline: disarms then re-arms remaining delay.
        h.controller.sync_auto_check_updates(1, false);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::DisarmTimer],
            "disable disarms"
        );
        h.controller.sync_auto_check_updates(2, true);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::ArmTimer(AUTO_CHECK_INTERVAL_SECS - 3_600)],
            "re-enable before deadline re-arms remaining delay"
        );

        // Synchronous start_check refusal unlocks policy and schedules retry backoff.
        h.clock.advance(AUTO_CHECK_INTERVAL_SECS - 3_600);
        h.driver
            .refuse_start_check
            .store(true, AtomicOrdering::SeqCst);
        h.controller.on_trigger(CheckTrigger::Wake);
        assert_eq!(
            h.take_log(),
            vec![
                EffectLog::StartCheck(2),
                EffectLog::ArmTimer(INITIAL_RETRY_DELAY_SECS),
            ],
            "start_check refusal schedules retry backoff"
        );
        assert!(
            matches!(
                h.controller.snapshot().status,
                UpdateStatus::Error {
                    kind: UpdateErrorKind::Check,
                    local_network_hint_eligible: false,
                    last_successful_check: Some(10_000),
                    ..
                }
            ),
            "start_check refusal yields Error(Check) preserving last_successful_check"
        );

        // Disabling during in-flight manual check keeps timer disarmed on completion; stale session ignored.
        h.driver
            .refuse_start_check
            .store(false, AtomicOrdering::SeqCst);
        h.act_ignored(UpdaterAction::Check);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::StartCheck(3)],
            "manual check 3"
        );
        h.controller.sync_auto_check_updates(3, false);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::DisarmTimer],
            "disable disarms retry timer"
        );
        h.controller.on_no_update(2);
        assert!(
            matches!(
                h.controller.snapshot().status,
                UpdateStatus::Checking { .. }
            ),
            "stale session 2 callback ignored"
        );
        h.controller.on_no_update(3);
        assert!(
            h.take_log().is_empty(),
            "completing manual check with auto-check off keeps timer disarmed"
        );
        assert!(
            h.controller
                .check_history()
                .iter()
                .any(|e| e.decision == CheckDecision::Defer(CheckDeferReason::DailyDeadline)),
            "policy history records daily deadline deferrals"
        );
    }

    // ---- AC 5: Check classification table (build order, no-update, hint) ---

    #[test]
    fn private_network_host_and_build_comparison_helpers() {
        for private in [
            "10.0.0.5",
            "172.16.4.1",
            "192.168.1.50",
            "169.254.10.2",
            "fd12:3456:789a::1",
            "[fe80::1]",
            "::ffff:192.168.1.10",
            "nas",
            "updates.local",
            "updates.home.arpa",
            "updates.lan",
            "updates.home",
            "updates.internal",
            "updates.localdomain",
            "UPDATES.LOCAL.",
        ] {
            assert!(
                is_private_network_host(private),
                "{private} must classify as private network"
            );
        }
        for non_private in [
            "",
            "localhost",
            "sub.localhost",
            "127.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "1.1.1.1",
            "203.0.113.10",
            "2606:4700:4700::1111",
            "updates.example.com",
            "github.com",
        ] {
            assert!(
                !is_private_network_host(non_private),
                "{non_private} must NOT classify as private network"
            );
        }

        assert!(is_positive_decimal_build("1"), "1 valid");
        assert!(is_positive_decimal_build("100"), "100 valid");
        for bad in ["", "0", "01", "31a"] {
            assert!(!is_positive_decimal_build(bad), "{bad} invalid");
        }
        assert_eq!(
            compare_positive_decimal_builds("10", "9"),
            Some(std::cmp::Ordering::Greater),
            "numeric 10 > 9"
        );
        assert_eq!(
            compare_positive_decimal_builds("30", "30"),
            Some(std::cmp::Ordering::Equal),
            "30 == 30"
        );
        assert_eq!(
            compare_positive_decimal_builds("01", "1"),
            None,
            "invalid build rejected"
        );
        assert_eq!(
            classify_check_error(true, DriverCheckError::UnreachableNetwork),
            CheckFailure::UnreachablePrivateFeed,
            "private unreachable -> hint eligible"
        );
        for (private, err) in [
            (false, DriverCheckError::UnreachableNetwork),
            (false, DriverCheckError::Tls),
            (true, DriverCheckError::Tls),
            (true, DriverCheckError::HttpStatus),
            (true, DriverCheckError::FeedOrSignature),
            (true, DriverCheckError::Cancelled),
            (true, DriverCheckError::Other),
        ] {
            assert_eq!(
                classify_check_error(private, err),
                CheckFailure::Other,
                "private={private} err={err:?} must NOT set private hint"
            );
        }
    }

    #[test]
    fn check_classification_build_ordering_no_update_and_private_hint_flow() {
        let h = Harness::new(Some(stable_cfg(true)), false, 5_000);
        h.clear_log();

        // Unreachable private feed -> Error(Check) with hint=true, NEVER UpToDate.
        h.act_ignored(UpdaterAction::Check);
        h.controller
            .on_check_error(1, DriverCheckError::UnreachableNetwork);
        assert_eq!(
            h.controller.snapshot(),
            UpdaterSnapshot {
                status: UpdateStatus::Error {
                    config: stable_cfg(true).config,
                    last_successful_check: None,
                    kind: UpdateErrorKind::Check,
                    local_network_hint_eligible: true,
                },
                offer: None,
            },
            "unreachable private feed sets localNetworkHintEligible=true"
        );

        // Private feed + TLS error -> hint=false.
        h.clock.advance(10);
        h.act_ignored(UpdaterAction::Check);
        h.controller.on_check_error(2, DriverCheckError::Tls);
        assert!(
            matches!(
                h.controller.snapshot().status,
                UpdateStatus::Error {
                    kind: UpdateErrorKind::Check,
                    local_network_hint_eligible: false,
                    ..
                }
            ),
            "TLS error on private feed keeps hint=false"
        );

        // Same build with higher display version ("0.99.0" b30) -> dismissed & UpToDate.
        h.clear_log();
        h.clock.advance(10);
        h.act_ignored(UpdaterAction::Check);
        h.controller
            .on_update_found(3, "0.99.0".to_string(), "30".to_string(), None);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::StartCheck(3), EffectLog::ReplyOffer(3, false)],
            "same build dismissed"
        );
        assert!(
            matches!(
                h.controller.snapshot().status,
                UpdateStatus::UpToDate { .. }
            ),
            "same build classifies as UpToDate"
        );

        // Older build with higher display version ("1.0.0" b29) -> dismissed & UpToDate.
        h.clear_log();
        h.clock.advance(10);
        h.act_ignored(UpdaterAction::Check);
        h.controller
            .on_update_found(4, "1.0.0".to_string(), "29".to_string(), None);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::StartCheck(4), EffectLog::ReplyOffer(4, false)],
            "older build dismissed"
        );
        assert!(
            matches!(
                h.controller.snapshot().status,
                UpdateStatus::UpToDate { .. }
            ),
            "older build never downgrades"
        );
    }

    #[test]
    fn check_classification_invalid_build_higher_build_and_public_feed_hint() {
        let h = Harness::new(Some(stable_cfg(true)), false, 5_000);
        h.clear_log();

        // Invalid build ("031") -> dismissed & Error(Check), hint=false.
        h.act_ignored(UpdaterAction::Check);
        h.controller
            .on_update_found(1, "0.21.1".to_string(), "031".to_string(), None);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::StartCheck(1), EffectLog::ReplyOffer(1, false)],
            "invalid build dismissed"
        );
        assert!(
            matches!(
                h.controller.snapshot().status,
                UpdateStatus::Error {
                    kind: UpdateErrorKind::Check,
                    local_network_hint_eligible: false,
                    ..
                }
            ),
            "invalid build yields Error(Check)"
        );

        // Higher build with LOWER display version ("0.20.9" b31) -> Available.
        h.clock.advance(10);
        h.act_ignored(UpdaterAction::Check);
        h.controller.on_update_found(
            2,
            "0.20.9".to_string(),
            "31".to_string(),
            Some("Hotfix build 31.".to_string()),
        );
        assert_eq!(
            h.controller.snapshot().offer,
            Some(OfferedUpdate {
                version: "0.20.9".to_string(),
                build: "31".to_string(),
                release_notes: Some("Hotfix build 31.".to_string()),
            }),
            "build ordering supersedes display version"
        );

        // Public feed unreachable -> hint=false.
        let pub_h = Harness::new(Some(stable_cfg(false)), false, 5_000);
        pub_h.act_ignored(UpdaterAction::Check);
        pub_h
            .controller
            .on_check_error(1, DriverCheckError::UnreachableNetwork);
        assert!(
            matches!(
                pub_h.controller.snapshot().status,
                UpdateStatus::Error {
                    kind: UpdateErrorKind::Check,
                    local_network_hint_eligible: false,
                    ..
                }
            ),
            "public feed unreachable never sets private-network hint"
        );
    }

    // ---- AC 4: UpdaterAction matrix, offer identity, phase recovery --------

    #[test]
    fn updater_action_matrix_no_ops_and_offer_retention() {
        let h = Harness::new(Some(stable_cfg(true)), false, 1_776_000_000);
        h.clear_log();
        h.clear_events();

        // Idle: Download and Install are no-ops with zero events/effects.
        let idle = h.controller.snapshot();
        assert_eq!(
            h.controller.act(UpdaterAction::Download),
            idle,
            "Idle Download"
        );
        assert_eq!(
            h.controller.act(UpdaterAction::Install),
            idle,
            "Idle Install"
        );
        assert!(h.take_log().is_empty(), "Idle no-ops emit zero effects");
        assert!(h.take_events().is_empty(), "Idle no-ops emit zero events");

        // Check -> Checking; duplicate Check coalesces; Download/Install no-op.
        let checking = h.controller.act(UpdaterAction::Check);
        assert!(
            matches!(checking.status, UpdateStatus::Checking { .. }),
            "Checking"
        );
        assert_eq!(
            h.take_log(),
            vec![EffectLog::StartCheck(1)],
            "started check 1"
        );
        h.clear_events();
        assert_eq!(
            h.controller.act(UpdaterAction::Check),
            checking,
            "Check coalesces"
        );
        assert_eq!(
            h.controller.act(UpdaterAction::Download),
            checking,
            "Checking Download"
        );
        assert_eq!(
            h.controller.act(UpdaterAction::Install),
            checking,
            "Checking Install"
        );
        assert!(
            h.take_log().is_empty(),
            "coalesced/no-ops emit zero effects"
        );
        assert!(
            h.take_events().is_empty(),
            "coalesced/no-ops emit zero events"
        );

        // Offer arrives -> Available; Install no-op; Download accepts and retains offer.
        h.controller.on_update_found(
            1,
            "0.21.1".to_string(),
            "31".to_string(),
            Some("Plain notes.".to_string()),
        );
        let offer = OfferedUpdate {
            version: "0.21.1".to_string(),
            build: "31".to_string(),
            release_notes: Some("Plain notes.".to_string()),
        };
        assert_eq!(
            h.controller.snapshot().offer,
            Some(offer.clone()),
            "Available offer"
        );
        h.clear_events();
        h.act_ignored(UpdaterAction::Install);
        assert!(h.take_events().is_empty(), "Install in Available is no-op");

        let dl = h.controller.act(UpdaterAction::Download);
        assert!(
            matches!(dl.status, UpdateStatus::Downloading { .. }),
            "Downloading"
        );
        assert_eq!(dl.offer, Some(offer), "offer retained in Downloading");
        assert_eq!(
            h.take_log(),
            vec![EffectLog::ReplyOffer(1, true)],
            "accepted download"
        );
        for noop in [
            UpdaterAction::Check,
            UpdaterAction::Download,
            UpdaterAction::Install,
        ] {
            h.act_ignored(noop);
        }
        assert!(
            h.take_log().is_empty(),
            "all actions no-op while Downloading"
        );
    }

    #[test]
    fn updater_phase_specific_recovery_and_offer_identity() {
        let h = Harness::new(Some(stable_cfg(true)), false, 1_776_000_000);
        h.act_ignored(UpdaterAction::Check);
        h.controller.on_update_found(
            1,
            "0.21.1".to_string(),
            "31".to_string(),
            Some("Plain notes.".to_string()),
        );
        h.act_ignored(UpdaterAction::Download);
        h.clear_log();

        let offer_31 = OfferedUpdate {
            version: "0.21.1".to_string(),
            build: "31".to_string(),
            release_notes: Some("Plain notes.".to_string()),
        };
        // Download failure -> hint=false even on private feed, offer retained.
        h.controller.on_phase_error(1, UpdateFailure::Download);
        assert_eq!(
            h.controller.snapshot().offer,
            Some(offer_31.clone()),
            "Download error retains offer"
        );
        assert!(
            matches!(
                h.controller.snapshot().status,
                UpdateStatus::Error {
                    kind: UpdateErrorKind::Download,
                    local_network_hint_eligible: false,
                    ..
                }
            ),
            "Download error has hint=false"
        );

        // Retry Download: SAME offer identity auto-downloads; Verify fails -> offer retained.
        h.act_ignored(UpdaterAction::Download);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::StartCheck(2)],
            "retry starts check 2"
        );
        h.controller.on_update_found(
            2,
            "0.21.1".to_string(),
            "31".to_string(),
            Some("Plain notes.".to_string()),
        );
        assert_eq!(
            h.take_log(),
            vec![EffectLog::ReplyOffer(2, true)],
            "same offer identity auto-resumes download"
        );
        h.controller.on_download_progress(2, 1024, Some(4096));
        h.controller.on_verifying(2);
        h.controller.on_phase_error(2, UpdateFailure::Verify);
        assert_eq!(
            h.controller.snapshot().offer,
            Some(offer_31),
            "Verify error retains offer"
        );

        // Retry Download with CHANGED offer identity (0.21.2 b32): stops at Available!
        h.clear_log();
        h.act_ignored(UpdaterAction::Download);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::StartCheck(3)],
            "retry starts check 3"
        );
        h.controller.on_update_found(
            3,
            "0.21.2".to_string(),
            "32".to_string(),
            Some("Newer release.".to_string()),
        );
        assert!(
            h.take_log().is_empty(),
            "changed offer identity must NOT auto-reply download"
        );
        let offer_32 = OfferedUpdate {
            version: "0.21.2".to_string(),
            build: "32".to_string(),
            release_notes: Some("Newer release.".to_string()),
        };
        assert_eq!(h.controller.snapshot().offer, Some(offer_32), "new offer");
        assert!(
            matches!(
                h.controller.snapshot().status,
                UpdateStatus::Available { .. }
            ),
            "changed identity stops at Available"
        );
    }

    #[test]
    fn updater_relaunch_error_retains_offer_and_only_allows_check() {
        let h = Harness::new(Some(stable_cfg(true)), false, 1_776_000_000);
        h.drive_ready(1, "0.21.2", "32");
        let offer_32 = OfferedUpdate {
            version: "0.21.2".to_string(),
            build: "32".to_string(),
            release_notes: None,
        };
        h.act_ignored(UpdaterAction::Install);
        h.controller.on_phase_error(1, UpdateFailure::Relaunch);
        assert_eq!(h.gate.held_id(), None, "permit released on Relaunch error");
        assert_eq!(
            h.controller.snapshot().offer,
            Some(offer_32),
            "Relaunch error retains offer"
        );

        h.clear_log();
        h.act_ignored(UpdaterAction::Download);
        h.act_ignored(UpdaterAction::Install);
        assert!(
            h.take_log().is_empty(),
            "Download and Install no-op in Error(Relaunch)"
        );
        let fresh = h.controller.act(UpdaterAction::Check);
        assert_eq!(fresh.offer, None, "Check from Error(Relaunch) clears offer");
        assert_eq!(
            h.take_log(),
            vec![EffectLog::StartCheck(2)],
            "starts check 2"
        );
    }

    // ---- AC 6: Explicit consent, matching live Engine permit, invalid seqs -

    #[test]
    fn install_gate_refusals_single_reply_and_matching_permit_release() {
        let h = Harness::new(Some(stable_cfg(false)), false, 1_776_000_000);
        h.act_ignored(UpdaterAction::Check);
        h.controller
            .on_update_found(1, "0.21.1".to_string(), "31".to_string(), None);
        h.act_ignored(UpdaterAction::Download);
        h.controller.on_verifying(1);
        h.clear_log();

        // Reaching ReadyToRestart MUST NOT call gate or reply_install automatically.
        h.controller.on_ready_to_install(1);
        assert!(
            h.take_log().is_empty(),
            "ReadyToRestart waits for explicit consent"
        );
        // Invalid/duplicate callbacks ignored.
        h.controller.on_ready_to_install(1);
        h.controller.on_download_progress(1, 999, None);
        h.controller.on_install_auth_cancelled(1, true);
        assert!(
            matches!(
                h.controller.snapshot().status,
                UpdateStatus::ReadyToRestart { .. }
            ),
            "invalid callbacks ignored"
        );

        // Busy, FlushFailed, AlreadyReserved, ShutDown all refuse without reply_install.
        h.gate.set_error(Some(UpdateInstallError::Busy(vec![
            UpdateBlocker::ActiveRecording,
            UpdateBlocker::LibraryAudioEncode,
        ])));
        let blocked = h.controller.act(UpdaterAction::Install);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::GateTryBegin],
            "Busy never replies Install"
        );
        assert!(
            matches!(
                blocked.status,
                UpdateStatus::Blocked { ref blockers, .. }
                    if blockers == &[UpdateBlocker::ActiveRecording, UpdateBlocker::LibraryAudioEncode]
            ),
            "Blocked carries exact blockers"
        );
        h.gate.set_error(Some(UpdateInstallError::FlushFailed));
        let flush_blocked = h.controller.act(UpdaterAction::Install);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::GateTryBegin],
            "FlushFailed never replies Install"
        );
        assert!(
            matches!(
                flush_blocked.status,
                UpdateStatus::Blocked { ref blockers, .. } if blockers == &[UpdateBlocker::FlushFailed]
            ),
            "FlushFailed maps to FlushFailed blocker"
        );
        for err in [
            UpdateInstallError::AlreadyReserved,
            UpdateInstallError::ShutDown,
        ] {
            h.gate.set_error(Some(err));
            h.act_ignored(UpdaterAction::Install);
            assert_eq!(
                h.take_log(),
                vec![EffectLog::GateTryBegin],
                "refusal never replies Install"
            );
        }

        // Clear gate -> explicit Install acquires permit 1 and sends EXACTLY ONE ReplyInstall.
        h.gate.set_error(None);
        assert!(
            matches!(
                h.controller.act(UpdaterAction::Install).status,
                UpdateStatus::Installing { .. }
            ),
            "Installing"
        );
        assert_eq!(
            h.take_log(),
            vec![EffectLog::GateTryBegin, EffectLog::ReplyInstall(1)],
            "gate before single ReplyInstall"
        );
        h.act_ignored(UpdaterAction::Install);
        assert!(
            h.take_log().is_empty(),
            "duplicate Install while Installing does nothing"
        );

        // Stale session callbacks MUST NOT release live permit 1.
        h.controller.on_install_auth_cancelled(99, true);
        h.controller.on_phase_error(99, UpdateFailure::Swap);
        assert_eq!(
            h.gate.held_id(),
            Some(1),
            "stale session cannot release permit 1"
        );

        // Matching auth cancel releases permit 1 and returns to ReadyToRestart.
        h.controller.on_install_auth_cancelled(1, true);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::GateCancel(1, true)],
            "permit 1 released"
        );
        assert_eq!(h.gate.held_id(), None, "gate unlocked");
    }

    #[test]
    fn install_reply_failure_releases_permit_and_swap_retry_checks_offer_identity() {
        let h = Harness::new(Some(stable_cfg(false)), false, 1_776_000_000);
        h.drive_ready(1, "0.21.1", "31");
        h.clear_log();

        h.driver
            .refuse_reply_install
            .store(true, AtomicOrdering::SeqCst);
        h.act_ignored(UpdaterAction::Install);
        assert_eq!(
            h.take_log(),
            vec![
                EffectLog::GateTryBegin,
                EffectLog::ReplyInstall(1),
                EffectLog::GateCancel(1, true),
            ],
            "reply_install failure immediately releases permit 1"
        );
        assert!(
            matches!(
                h.controller.snapshot().status,
                UpdateStatus::Error {
                    kind: UpdateErrorKind::Swap,
                    ..
                }
            ),
            "reply_install failure yields Error(Swap)"
        );

        // Retry Install from Error(Swap) with SAME offer identity: re-downloads, verifies, gates, replies Install once.
        h.driver
            .refuse_reply_install
            .store(false, AtomicOrdering::SeqCst);
        h.act_ignored(UpdaterAction::Install);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::StartCheck(2)],
            "Swap retry starts check 2"
        );
        h.controller
            .on_update_found(2, "0.21.1".to_string(), "31".to_string(), None);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::ReplyOffer(2, true)],
            "same offer downloads"
        );
        h.controller.on_verifying(2);
        h.controller.on_ready_to_install(2);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::GateTryBegin, EffectLog::ReplyInstall(2)],
            "verified matching swap retry acquires permit 2 and sends Install once"
        );
        assert_eq!(h.gate.held_id(), Some(2), "permit 2 held");
    }

    // ---- AC 6 (real Engine integration): active recording blocks, cancel unlocks --

    struct StubTranscriber;
    impl Transcriber for StubTranscriber {
        fn active_model(&self) -> SpeechModel {
            SpeechModel::WhisperLargeV3Turbo
        }
        fn missing_model(&self) -> Option<String> {
            None
        }
        fn is_loaded(&self) -> bool {
            false
        }
        fn warm(&self) -> Result<(), PortError> {
            Ok(())
        }
        fn transcribe(
            &self,
            samples: &[f32],
            _hint: &TranscribeHint,
        ) -> Result<Transcription, PortError> {
            Ok(Transcription::Timed(vec![Phrase {
                text: "hello".to_string(),
                start: 0,
                end: samples.len(),
            }]))
        }
        fn transcribe_loaded(
            &self,
            samples: &[f32],
            hint: &TranscribeHint,
        ) -> Result<Transcription, PortError> {
            self.transcribe(samples, hint)
        }
        fn release(&self) -> bool {
            false
        }
        fn unload(&self) -> bool {
            false
        }
    }
    struct StubDownloader;
    impl Downloader for StubDownloader {
        fn open(&self, _url: &str) -> Result<Box<dyn Read>, PortError> {
            Ok(Box::new(Cursor::new(Vec::new())))
        }
    }
    struct StubClock;
    impl Clock for StubClock {
        fn now(&self) -> LocalTime {
            LocalTime {
                year: 2026,
                month: 12,
                day: 14,
                hour: 0,
                minute: 0,
                second: 0,
            }
        }
    }
    struct StubEncoder;
    impl Encoder for StubEncoder {
        fn to_m4a(&self, _wav: &str, _m4a: &str) -> Result<(), PortError> {
            Ok(())
        }
    }
    struct StubSummarizer;
    impl Summarizer for StubSummarizer {
        fn summarize(&self, _model: &str, _transcript: &str) -> Result<String, PortError> {
            Ok("Summary.".to_string())
        }
    }
    struct StubCleaner;
    impl Cleaner for StubCleaner {
        fn clean(
            &self,
            _model: &str,
            _system: &str,
            _request: &str,
        ) -> Result<cleanup::Reply, PortError> {
            Ok(cleanup::Reply::new(String::new()))
        }
    }
    struct StubWarmer;
    impl Warmer for StubWarmer {
        fn warm(&self, _model: &str) -> Result<(), PortError> {
            Ok(())
        }
        fn release(&self, _model: &str) -> Result<(), PortError> {
            Ok(())
        }
    }

    fn test_engine(name: &str) -> (Engine, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "scriber-updater-{name}-{}-{}",
            std::process::id(),
            SystemClock.now_secs()
        ));
        let _created: Result<(), std::io::Error> = std::fs::create_dir_all(&dir);
        let engine = Engine::with_adapters(
            EngineConfig::new(dir.clone()),
            |_level| Adapters {
                recorder: Box::new(StreamRecorder::new()),
                transcriber: Box::new(StubTranscriber),
                downloader: Box::new(StubDownloader),
                clock: Box::new(StubClock),
                encoder: Box::new(StubEncoder),
                summarizer: Box::new(StubSummarizer),
                cleaner: Box::new(StubCleaner),
                warmer: Arc::new(StubWarmer),
            },
            Arc::new(|_event| {}),
        );
        (engine, dir)
    }

    #[test]
    fn real_engine_permit_blocks_on_recording_and_reopens_after_auth_cancel() {
        let (engine, dir) = test_engine("permit");
        let log = Arc::new(Mutex::new(Vec::new()));
        let driver = Arc::new(FakeDriver::new(Some(stable_cfg(false)), Arc::clone(&log)));
        let clock = Arc::new(FakeClock::new(1_776_000_000));
        let controller = Controller::start(
            driver,
            Arc::new(engine.clone()),
            clock,
            false,
            Arc::new(|_| {}),
            Arc::new(|| {}),
        );

        let _checking = controller.act(UpdaterAction::Check);
        controller.on_update_found(1, "0.21.1".to_string(), "31".to_string(), None);
        let _dl = controller.act(UpdaterAction::Download);
        controller.on_verifying(1);
        controller.on_ready_to_install(1);

        assert!(engine.act(Action::New, "").is_ok(), "New succeeds");
        assert!(engine.act(Action::Record, "").is_ok(), "Record succeeds");
        let blocked = controller.act(UpdaterAction::Install);
        assert!(
            matches!(
                blocked.status,
                UpdateStatus::Blocked { ref blockers, .. }
                    if blockers.contains(&UpdateBlocker::ActiveRecording)
            ),
            "real Engine recording blocks install"
        );

        assert!(engine.act(Action::Discard, "").is_ok(), "Discard succeeds");
        let mut installing = controller.act(UpdaterAction::Install);
        for _ in 0..50 {
            if matches!(installing.status, UpdateStatus::Installing { .. }) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            installing = controller.act(UpdaterAction::Install);
        }
        assert!(
            matches!(installing.status, UpdateStatus::Installing { .. }),
            "Install succeeds once recording is discarded, got {:?}",
            installing.status
        );
        assert_eq!(
            engine.act(Action::Record, "").err(),
            Some(EngineError::UpdateInstallReserved),
            "Engine rejects new work while permit is held"
        );

        controller.on_install_auth_cancelled(1, false);
        assert!(
            engine.act(Action::Record, "").is_ok(),
            "Engine reopens after matching permit release"
        );
        let _discarded: Result<_, _> = engine.act(Action::Discard, "");
        let _report = engine.shutdown();
        let _removed: Result<(), std::io::Error> = std::fs::remove_dir_all(&dir);
    }

    // ---- AC 7: Ordinary Quit completes exactly once only on a safe path ----

    #[test]
    fn ordinary_quit_tray_cancellation_and_late_callbacks() {
        let h = Harness::new(Some(stable_cfg(false)), false, 1_000);
        h.drive_ready(1, "0.21.1", "31");
        h.clear_log();

        h.driver.set_quit_cancel(QuitCancelStart::Pending);
        h.controller.request_ordinary_quit();
        h.controller.request_ordinary_quit();
        assert_eq!(
            h.take_log(),
            vec![
                EffectLog::DisarmTimer,
                EffectLog::CancelForQuit(1),
                EffectLog::ArmQuitTimeout(1, QUIT_CANCEL_TIMEOUT_SECS),
            ],
            "ordinary quit cancels staged session and arms timeout once"
        );
        assert_eq!(
            h.safe_exits.load(AtomicOrdering::SeqCst),
            0,
            "waiting for confirm"
        );

        // Wrong session confirmation ignored.
        h.controller.on_quit_cancel_confirmed(99);
        assert_eq!(
            h.safe_exits.load(AtomicOrdering::SeqCst),
            0,
            "wrong sid ignored"
        );

        // Matching confirmation completes quit EXACTLY ONCE.
        h.controller.on_quit_cancel_confirmed(1);
        assert_eq!(h.safe_exits.load(AtomicOrdering::SeqCst), 1, "exits once");
        assert_eq!(
            h.take_log(),
            vec![
                EffectLog::DisarmQuitTimeout,
                EffectLog::UnregisterObservers,
                EffectLog::SafeExit,
            ],
            "ordered safe-exit teardown"
        );

        // Late duplicate confirmation, late timeout, or another quit NEVER exits twice.
        h.clock.advance(QUIT_CANCEL_TIMEOUT_SECS + 1);
        h.controller.on_quit_cancel_confirmed(1);
        h.controller.on_quit_cancel_timeout(1);
        h.controller.request_ordinary_quit();
        assert_eq!(
            h.safe_exits.load(AtomicOrdering::SeqCst),
            1,
            "late callbacks after completion never exit twice"
        );
    }

    #[test]
    fn ordinary_quit_timeout_abandonment_late_confirm_and_appkit_paths() {
        // Timeout fails closed AND a late confirmation after timeout MUST NOT exit!
        let t = Harness::new(Some(stable_cfg(false)), true, 2_000);
        t.controller
            .on_update_found(1, "0.21.1".to_string(), "31".to_string(), None);
        t.act_ignored(UpdaterAction::Download);
        t.controller.on_verifying(1);
        t.controller.on_ready_to_install(1);
        t.clear_log();

        t.driver.set_quit_cancel(QuitCancelStart::Pending);
        assert_eq!(
            t.controller.on_appkit_should_terminate(false),
            AppKitTerminateDecision::TerminateLater,
            "AppKit Cmd-Q returns TerminateLater while cancelling"
        );
        t.controller.on_quit_cancel_timeout(1);
        assert_eq!(
            t.safe_exits.load(AtomicOrdering::SeqCst),
            0,
            "premature timeout ignored"
        );

        t.clock.advance(QUIT_CANCEL_TIMEOUT_SECS);
        t.clear_log();
        t.controller.on_quit_cancel_timeout(1);
        assert!(
            t.take_log()
                .contains(&EffectLog::ReplyAppKitTerminate(false)),
            "timeout fails closed with ReplyAppKitTerminate(false)"
        );
        t.controller.on_quit_cancel_confirmed(1);
        assert!(
            t.take_log().is_empty(),
            "late confirmation after timeout emits zero exit or AppKit calls"
        );
        assert_eq!(
            t.safe_exits.load(AtomicOrdering::SeqCst),
            0,
            "never exits late"
        );
        assert_eq!(
            t.controller.on_appkit_should_terminate(false),
            AppKitTerminateDecision::TerminateNow,
            "subsequent Cmd-Q after cleared session returns TerminateNow"
        );

        // Sync and async cancel failure fail closed; SafeNow exits immediately once.
        let f = Harness::new(Some(stable_cfg(false)), false, 3_000);
        f.act_ignored(UpdaterAction::Check);
        f.driver.set_quit_cancel(QuitCancelStart::Failed);
        assert_eq!(
            f.controller.on_appkit_should_terminate(false),
            AppKitTerminateDecision::TerminateCancel,
            "sync cancel failure returns TerminateCancel"
        );
        f.driver.set_quit_cancel(QuitCancelStart::Pending);
        assert_eq!(
            f.controller.on_appkit_should_terminate(false),
            AppKitTerminateDecision::TerminateLater,
            "pending cancel returns TerminateLater"
        );
        f.clear_log();
        f.controller.on_quit_cancel_failed(1);
        assert!(
            f.take_log()
                .contains(&EffectLog::ReplyAppKitTerminate(false)),
            "async cancel failure replies NO to AppKit"
        );
        f.driver.set_quit_cancel(QuitCancelStart::SafeNow);
        f.controller.request_ordinary_quit();
        assert_eq!(
            f.safe_exits.load(AtomicOrdering::SeqCst),
            1,
            "SafeNow completes tray quit once"
        );
    }

    #[test]
    fn installing_termination_authorization_and_public_linux_updater_handle() {
        let ins = Harness::new(Some(stable_cfg(false)), false, 4_000);
        ins.drive_ready(1, "0.21.1", "31");
        ins.act_ignored(UpdaterAction::Install);
        assert_eq!(
            ins.controller.on_appkit_should_terminate(false),
            AppKitTerminateDecision::TerminateCancel,
            "ordinary Cmd-Q does not interrupt live Installing handoff"
        );
        assert_eq!(
            ins.controller.on_appkit_should_terminate(true),
            AppKitTerminateDecision::TerminateNow,
            "Sparkle-authorized termination during Installing returns TerminateNow"
        );
        ins.controller.shutdown();
        assert!(
            ins.take_log().contains(&EffectLog::Shutdown),
            "shutdown tears down driver"
        );

        let (engine, dir) = test_engine("inert");
        let exited = Arc::new(AtomicUsize::new(0));
        let exited_clone = Arc::clone(&exited);
        let updater = Updater::start(
            engine.clone(),
            Arc::new(|_| {}),
            Arc::new(move || {
                let _prev = exited_clone.fetch_add(1, AtomicOrdering::SeqCst);
            }),
        );
        assert_eq!(
            updater.snapshot(),
            UpdaterSnapshot {
                status: UpdateStatus::Unconfigured,
                offer: None,
            },
            "Linux Updater reports Unconfigured"
        );
        assert_eq!(
            updater.act(UpdaterAction::Check),
            UpdaterSnapshot {
                status: UpdateStatus::Unconfigured,
                offer: None,
            },
            "Linux Updater act is inert"
        );
        updater.on_settings_saved();
        updater.request_ordinary_quit();
        assert_eq!(
            exited.load(AtomicOrdering::SeqCst),
            1,
            "Linux Updater ordinary quit completes safely once"
        );
        updater.shutdown();
        let _report = engine.shutdown();
        let _removed: Result<(), std::io::Error> = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_auto_check_while_available_dismisses_offer_and_clears_stale_offer() {
        let h = Harness::new(Some(stable_cfg(false)), false, 10_000);
        h.act_ignored(UpdaterAction::Check);
        h.controller.on_update_found(
            1,
            "0.21.1".to_string(),
            "31".to_string(),
            Some("Notes 31.".to_string()),
        );
        assert!(
            matches!(
                h.controller.snapshot().status,
                UpdateStatus::Available { .. }
            ) && h.controller.snapshot().offer.is_some(),
            "session 1 holds Available offer"
        );
        h.clear_log();
        h.clear_events();

        // Advance past the 24h deadline, then enable auto_check_updates: must dismiss
        // session 1's OfferPending reply, clear stale offer, and start check 2.
        h.clock.advance(AUTO_CHECK_INTERVAL_SECS);
        h.controller.sync_auto_check_updates(1, true);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::ReplyOffer(1, false), EffectLog::StartCheck(2)],
            "enabling due auto-check while Available dismisses prior offer before starting check 2"
        );
        let snap = h.controller.snapshot();
        assert!(
            matches!(snap.status, UpdateStatus::Checking { .. }) && snap.offer.is_none(),
            "Checking snapshot clears stale offer"
        );

        // When NOT yet due, re-enabling preserves the active Available offer and arms remaining delay.
        h.controller
            .on_update_found(2, "0.21.2".to_string(), "32".to_string(), None);
        h.clear_log();
        h.controller.sync_auto_check_updates(2, false);
        h.clock.advance(60);
        h.clear_log();
        h.controller.sync_auto_check_updates(3, true);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::ArmTimer(AUTO_CHECK_INTERVAL_SECS - 60)],
            "not-yet-due re-enable keeps offer and arms remaining timer"
        );
        assert!(
            matches!(
                h.controller.snapshot().status,
                UpdateStatus::Available { .. }
            ) && h
                .controller
                .snapshot()
                .offer
                .as_ref()
                .is_some_and(|o| o.build == "32"),
            "offer 32 remains intact while deferred"
        );
    }

    #[test]
    fn ordinary_quit_tray_then_appkit_and_late_checking_confirm_never_wedge() {
        // Tray Quit enters Cancelling, then AppKit Cmd-Q arrives before confirm ->
        // AppKit receives ReplyAppKitTerminate(true) and zero duplicate SafeExit.
        let confirmed = Harness::new(Some(stable_cfg(false)), false, 5_000);
        confirmed.drive_ready(1, "0.21.1", "31");
        confirmed.driver.set_quit_cancel(QuitCancelStart::Pending);
        confirmed.clear_log();
        confirmed.controller.request_ordinary_quit();
        assert_eq!(
            confirmed.controller.on_appkit_should_terminate(false),
            AppKitTerminateDecision::TerminateLater,
            "Cmd-Q joining Tray Cancelling returns TerminateLater"
        );
        confirmed.clear_log();
        let staged = confirmed.controller.snapshot();
        confirmed.controller.on_install_auth_cancelled(1, false);
        assert_eq!(confirmed.controller.snapshot(), staged);
        assert_eq!(confirmed.take_log(), []);
        confirmed.controller.on_quit_cancel_confirmed(1);
        assert_eq!(
            confirmed.take_log(),
            vec![
                EffectLog::DisarmQuitTimeout,
                EffectLog::UnregisterObservers,
                EffectLog::ReplyAppKitTerminate(true),
            ],
            "confirm replies YES to AppKit without duplicate SafeExit"
        );
        assert_eq!(
            confirmed.safe_exits.load(AtomicOrdering::SeqCst),
            0,
            "AppKit handles exit directly"
        );

        // Tray Quit enters Cancelling, then AppKit Cmd-Q arrives before timeout ->
        // timeout replies ReplyAppKitTerminate(false) so AppKit never wedges.
        let timed_out = Harness::new(Some(stable_cfg(false)), false, 6_000);
        timed_out.drive_ready(1, "0.21.1", "31");
        timed_out.driver.set_quit_cancel(QuitCancelStart::Pending);
        timed_out.controller.request_ordinary_quit();
        assert_eq!(
            timed_out.controller.on_appkit_should_terminate(false),
            AppKitTerminateDecision::TerminateLater,
            "Cmd-Q joins Tray Cancelling"
        );
        timed_out.clock.advance(QUIT_CANCEL_TIMEOUT_SECS);
        timed_out.clear_log();
        timed_out.controller.on_quit_cancel_timeout(1);
        assert_eq!(
            timed_out.take_log(),
            vec![
                EffectLog::DisarmQuitTimeout,
                EffectLog::ReplyAppKitTerminate(false),
            ],
            "timeout replies NO to awaiting AppKit"
        );

        // Late on_quit_cancel_confirmed after a Checking quit-cancel timeout clears
        // policy.check_in_flight and status so future checks are never wedged.
        let checking = Harness::new(Some(stable_cfg(false)), false, 7_000);
        checking.act_ignored(UpdaterAction::Check);
        checking.driver.set_quit_cancel(QuitCancelStart::Pending);
        assert_eq!(
            checking.controller.on_appkit_should_terminate(false),
            AppKitTerminateDecision::TerminateLater,
            "Cmd-Q during Checking enters Cancelling"
        );
        checking.clock.advance(QUIT_CANCEL_TIMEOUT_SECS);
        checking.controller.on_quit_cancel_timeout(1);
        checking.clear_log();
        checking.controller.on_quit_cancel_confirmed(1);
        assert!(
            checking.take_log().is_empty(),
            "late confirm after Checking timeout emits zero exit or AppKit calls"
        );
        assert!(
            matches!(
                checking.controller.snapshot().status,
                UpdateStatus::Error {
                    kind: UpdateErrorKind::Check,
                    ..
                }
            ),
            "late confirm unwedges Checking into Error(Check)"
        );
        let next = checking.controller.act(UpdaterAction::Check);
        assert!(
            matches!(next.status, UpdateStatus::Checking { .. }),
            "subsequent manual Check succeeds after late Checking confirm"
        );
        assert_eq!(
            checking.take_log(),
            vec![EffectLog::StartCheck(2)],
            "starts check 2 cleanly"
        );
    }

    #[test]
    fn verification_auth_cancel_retains_offer_and_rearms_timer() {
        let h = Harness::new(Some(stable_cfg(false)), false, 20_000);
        h.act_ignored(UpdaterAction::Check);
        h.controller
            .on_update_found(1, "0.21.1".into(), "31".into(), Some("Notes".into()));
        let available = h.controller.snapshot();
        h.act_ignored(UpdaterAction::Download);
        h.controller.on_verifying(1);
        h.controller.sync_auto_check_updates(1, true);
        let verifying = h.controller.snapshot();
        h.clear_log();
        h.clear_events();

        h.controller.on_install_auth_cancelled(99, false);
        h.controller.on_install_auth_cancelled(1, true);
        assert_eq!(h.controller.snapshot(), verifying);
        assert_eq!(h.take_log(), []);
        assert_eq!(h.take_events(), []);
        assert_eq!(
            h.controller.inner.lock().unwrap().active_session_id,
            Some(1)
        );

        h.controller.on_install_auth_cancelled(1, false);
        assert_eq!(h.controller.snapshot(), available);
        assert_eq!(h.take_events(), vec![available]);
        assert_eq!(
            h.take_log(),
            vec![EffectLog::ArmTimer(AUTO_CHECK_INTERVAL_SECS)]
        );
        assert_eq!(h.controller.inner.lock().unwrap().active_session_id, None);
        h.controller.on_ready_to_install(1);
        assert_eq!(h.take_events(), []);
    }

    #[test]
    fn staged_failures_retire_the_install_reply() {
        for blocked in [false, true] {
            for failure in [
                None,
                Some(UpdateFailure::Swap),
                Some(UpdateFailure::Relaunch),
            ] {
                let h = Harness::new(Some(stable_cfg(false)), false, 20_000);
                h.drive_ready(1, "0.21.1", "31");
                if blocked {
                    h.gate.set_error(Some(UpdateInstallError::FlushFailed));
                    h.act_ignored(UpdaterAction::Install);
                    assert!(matches!(
                        h.controller.snapshot().status,
                        UpdateStatus::Blocked { .. }
                    ));
                } else {
                    assert!(matches!(
                        h.controller.snapshot().status,
                        UpdateStatus::ReadyToRestart { .. }
                    ));
                }
                let offer = h.controller.snapshot().offer;
                h.clear_log();

                let expected = if let Some(failure) = failure {
                    h.controller.on_phase_error(1, failure);
                    PhaseKind::Error(if failure == UpdateFailure::Swap {
                        UpdateErrorKind::Swap
                    } else {
                        UpdateErrorKind::Relaunch
                    })
                } else {
                    h.controller.on_install_auth_cancelled(1, false);
                    PhaseKind::Available
                };
                let snapshot = h.controller.snapshot();
                assert_eq!(PhaseKind::from_status(&snapshot.status), expected);
                assert_eq!(snapshot.offer, offer);
                let inner = h.controller.inner.lock().unwrap();
                assert_eq!(inner.active_session_id, None);
                assert_eq!(inner.token, TokenState::None);
                assert_eq!(h.take_log(), []);
            }
        }
    }

    #[test]
    fn timer_rearms_after_phase_error_and_auth_cancel_when_enabled_while_busy() {
        let dl = Harness::new(Some(stable_cfg(false)), false, 10_000);
        dl.act_ignored(UpdaterAction::Check);
        dl.controller
            .on_update_found(1, "0.21.1".to_string(), "31".to_string(), None);
        dl.act_ignored(UpdaterAction::Download);
        dl.clear_log();
        dl.controller.sync_auto_check_updates(1, true);
        assert!(
            dl.take_log().is_empty(),
            "enabling auto-check while Downloading does not interrupt download"
        );
        dl.controller.on_phase_error(1, UpdateFailure::Download);
        assert_eq!(
            dl.take_log(),
            vec![EffectLog::ArmTimer(AUTO_CHECK_INTERVAL_SECS)],
            "Download phase error re-arms daily timer when auto-check was enabled while busy"
        );

        let auth = Harness::new(Some(stable_cfg(false)), false, 20_000);
        auth.drive_ready(1, "0.21.1", "31");
        auth.act_ignored(UpdaterAction::Install);
        auth.clear_log();
        auth.controller.sync_auto_check_updates(1, true);
        assert!(
            auth.take_log().is_empty(),
            "enabling auto-check while Installing does not interrupt install"
        );
        auth.controller.on_install_auth_cancelled(1, false);
        assert_eq!(
            auth.take_log(),
            vec![
                EffectLog::GateCancel(1, true),
                EffectLog::ArmTimer(AUTO_CHECK_INTERVAL_SECS),
            ],
            "non-retryable install auth cancel releases permit and re-arms daily timer"
        );
    }
}
