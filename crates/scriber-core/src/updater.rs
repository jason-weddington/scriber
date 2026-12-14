//! Pure macOS updater state, scheduling policy, failure classification, and
//! install-readiness blocker rules.
//!
//! This module has no I/O, Tauri, `AppKit`, Sparkle, or async-runtime
//! dependencies: callers supply explicit timestamps, triggers, outcomes, and
//! runtime readiness facts. Feed URLs, verifier keys, and transport stay
//! outside this contract in the host layer.

use serde::{Deserialize, Serialize};

use crate::model::{Phase, Snapshot};

/// Automatic update check interval after a successful check: 24 hours.
pub const AUTO_CHECK_INTERVAL_SECS: u64 = 86_400;

/// Initial retry delay after a failed update check: 5 minutes.
pub const INITIAL_RETRY_DELAY_SECS: u64 = 300;

/// Maximum retry delay after consecutive failed update checks: 1 hour.
pub const MAX_RETRY_DELAY_SECS: u64 = 3_600;

/// Maximum number of safe check-decision entries retained in memory.
pub const MAX_CHECK_HISTORY: usize = 200;

/// Largest integer represented losslessly by JavaScript `number` (`2^53 - 1`).
pub const MAX_SAFE_JS_INTEGER: u64 = (1_u64 << 53) - 1;

fn deserialize_positive_decimal_build<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if !value.is_empty() && !value.starts_with('0') && value.bytes().all(|b| b.is_ascii_digit()) {
        Ok(value)
    } else {
        Err(serde::de::Error::custom(
            "expected positive decimal build string",
        ))
    }
}

fn deserialize_safe_u64<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = u64::deserialize(deserializer)?;
    if value <= MAX_SAFE_JS_INTEGER {
        Ok(value)
    } else {
        Err(serde::de::Error::custom(
            "integer exceeds JS safe integer range",
        ))
    }
}

fn deserialize_opt_safe_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Option::<u64>::deserialize(deserializer)? {
        None => Ok(None),
        Some(value) if value <= MAX_SAFE_JS_INTEGER => Ok(Some(value)),
        Some(_) => Err(serde::de::Error::custom(
            "integer exceeds JS safe integer range",
        )),
    }
}

fn deserialize_required_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

/// Release channel embedded into a configured Mac app build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateChannel {
    /// Stable release channel.
    Stable,
    /// Preview release channel.
    Preview,
}

/// Embedded release metadata for a configured Mac build.
///
/// Config absence is represented as `Option<UpdateConfig>` outside this struct
/// and yields [`UpdateStatus::Unconfigured`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateConfig {
    /// Embedded update channel (`"stable"` or `"preview"`).
    pub channel: UpdateChannel,
    /// Installed display version string (for example `"0.21.0"`).
    pub installed_version: String,
    /// Installed positive decimal build string (for example `"30"`).
    #[serde(deserialize_with = "deserialize_positive_decimal_build")]
    pub installed_build: String,
}

/// Update phase where an error occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateErrorKind {
    /// Checking the update feed failed.
    Check,
    /// Downloading the offered release archive failed.
    Download,
    /// Verifying the release signature or publisher identity failed.
    Verify,
    /// Replacing the installed app bundle failed.
    Swap,
    /// Relaunching the updated app failed after replacement.
    Relaunch,
}

/// Safe, explicit classification of an update check failure.
///
/// Carries no raw transport or OS error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckFailure {
    /// An unreachable private/local-network update feed, eligible for a Local
    /// Network permission hint.
    UnreachablePrivateFeed,
    /// Any other update check failure (public network error, DNS/TLS error,
    /// invalid feed, timeout, etc.).
    Other,
}

/// Safe, explicit classification of an update failure across all phases.
///
/// Carries no raw transport or OS error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpdateFailure {
    /// Feed check failed with an explicit classification.
    Check(CheckFailure),
    /// Release archive download failed.
    Download,
    /// Release signature or identity verification failed.
    Verify,
    /// App bundle replacement failed.
    Swap,
    /// Post-update relaunch failed.
    Relaunch,
}

impl UpdateFailure {
    /// The wire [`UpdateErrorKind`] for this failure.
    #[must_use]
    pub const fn kind(self) -> UpdateErrorKind {
        match self {
            Self::Check(_) => UpdateErrorKind::Check,
            Self::Download => UpdateErrorKind::Download,
            Self::Verify => UpdateErrorKind::Verify,
            Self::Swap => UpdateErrorKind::Swap,
            Self::Relaunch => UpdateErrorKind::Relaunch,
        }
    }

    /// Whether Settings may show a Local Network permission hint for this
    /// failure.
    ///
    /// True only for an unreachable private feed during [`UpdateErrorKind::Check`];
    /// false for all other check failures and every other phase.
    #[must_use]
    pub const fn local_network_hint_eligible(self) -> bool {
        match self {
            Self::Check(CheckFailure::UnreachablePrivateFeed) => true,
            Self::Check(CheckFailure::Other)
            | Self::Download
            | Self::Verify
            | Self::Swap
            | Self::Relaunch => false,
        }
    }
}

/// Reasons installing a verified update is currently blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateBlocker {
    /// An active microphone recording (`Phase::Recording`).
    ActiveRecording,
    /// A paused unfinalized dictation session (`Phase::Paused`).
    PausedSession,
    /// In-flight transcription or local-AI post-processing.
    Transcription,
    /// An in-flight speech-model download.
    SpeechModelDownload,
    /// An in-flight recording-library audio encode job.
    LibraryAudioEncode,
    /// An in-flight recording-library title summary job.
    LibraryTitleSummary,
    /// An active speech-model load, unload, or switch.
    SpeechModelLifecycle,
    /// Flushing pending settings or library writes failed.
    FlushFailed,
}

/// Explicit runtime facts used to evaluate whether installing an update is
/// blocked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "explicit independent readiness facts for install-blocker evaluation"
)]
pub struct InstallFacts {
    /// Current dictation session phase.
    pub phase: Phase,
    /// Number of recorded segments still awaiting transcription.
    pub pending_transcriptions: u32,
    /// Whether local-AI post-processing is currently running.
    pub post_processing: bool,
    /// Whether a speech-model download is in flight.
    pub speech_model_download: bool,
    /// Number of in-flight recording-library audio encode jobs.
    pub library_audio_encodes: usize,
    /// Number of in-flight recording-library title summary jobs.
    pub library_title_summaries: usize,
    /// Whether a speech-model load or warm-up is active.
    pub speech_model_loading: bool,
    /// Whether a speech-model unload/release is active.
    pub speech_model_unloading: bool,
    /// Whether a speech-model switch is active.
    pub speech_model_switching: bool,
    /// Whether flushing pending settings or library writes failed.
    pub flush_failed: bool,
}

impl InstallFacts {
    /// Seeds session-derived facts from a dictation [`Snapshot`], leaving
    /// engine-only lifecycle, library-job, and flush facts clear.
    #[must_use]
    pub const fn from_snapshot(snapshot: &Snapshot) -> Self {
        Self {
            phase: snapshot.phase,
            pending_transcriptions: snapshot.pending,
            post_processing: snapshot.post_processing,
            speech_model_download: snapshot.download.is_some(),
            library_audio_encodes: 0,
            library_title_summaries: 0,
            speech_model_loading: false,
            speech_model_unloading: false,
            speech_model_switching: false,
            flush_failed: false,
        }
    }
}

/// Evaluates all applicable [`UpdateBlocker`]s from explicit runtime `facts`,
/// deduplicated in the canonical bridge order.
#[must_use]
pub fn evaluate_blockers(facts: &InstallFacts) -> Vec<UpdateBlocker> {
    let mut blockers = Vec::new();
    let transcribing_phase = match facts.phase {
        Phase::Recording => {
            blockers.push(UpdateBlocker::ActiveRecording);
            false
        }
        Phase::Paused => {
            blockers.push(UpdateBlocker::PausedSession);
            false
        }
        Phase::Transcribing => true,
        Phase::Idle | Phase::Ready | Phase::Finished | Phase::Failed => false,
    };
    if transcribing_phase || facts.pending_transcriptions > 0 || facts.post_processing {
        blockers.push(UpdateBlocker::Transcription);
    }
    if facts.speech_model_download {
        blockers.push(UpdateBlocker::SpeechModelDownload);
    }
    if facts.library_audio_encodes > 0 {
        blockers.push(UpdateBlocker::LibraryAudioEncode);
    }
    if facts.library_title_summaries > 0 {
        blockers.push(UpdateBlocker::LibraryTitleSummary);
    }
    if facts.speech_model_loading || facts.speech_model_unloading || facts.speech_model_switching {
        blockers.push(UpdateBlocker::SpeechModelLifecycle);
    }
    if facts.flush_failed {
        blockers.push(UpdateBlocker::FlushFailed);
    }
    blockers
}

/// Metadata for a newer compatible release offered by an update check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OfferedUpdate {
    /// Offered display version string.
    pub version: String,
    /// Offered positive decimal build string.
    #[serde(deserialize_with = "deserialize_positive_decimal_build")]
    pub build: String,
    /// Optional plain-text release notes (`null` on the wire when absent).
    #[serde(deserialize_with = "deserialize_required_option")]
    pub release_notes: Option<String>,
}

/// Alias preserving the [`UpdatePolicy::record_available`] offer parameter type.
pub type UpdateOffer = OfferedUpdate;

/// Bridge snapshot pairing the tagged [`UpdateStatus`] with retained
/// [`OfferedUpdate`] metadata so version, build, and plain release notes stay
/// available across download, verification, ready, blocked, installing, and
/// post-offer error states even when Settings is closed and reopened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdaterSnapshot {
    /// Current tagged updater status.
    pub status: UpdateStatus,
    /// Retained metadata for the offered release, or `null` when no offer applies.
    #[serde(deserialize_with = "deserialize_required_option")]
    pub offer: Option<OfferedUpdate>,
}

/// Explicit user actions accepted by `updater_act`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdaterAction {
    /// Manually check the update feed (`Check for updates now`).
    Check,
    /// Download and verify the offered release (`Update now`).
    Download,
    /// Run the safe-to-quit gate and install the verified release (`Restart and update`).
    Install,
}

/// Tagged updater status crossing the bridge (`status` discriminator).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    from = "UpdateStatusWire"
)]
pub enum UpdateStatus {
    /// Build lacks embedded update metadata (local or open-source build).
    Unconfigured,
    /// Configured build before any check result is displayed.
    Idle {
        /// Embedded release metadata.
        config: UpdateConfig,
        /// Last successful check timestamp (Unix seconds), or `None`.
        last_successful_check: Option<u64>,
    },
    /// An update feed check is currently in flight.
    Checking {
        /// Embedded release metadata.
        config: UpdateConfig,
        /// Last successful check timestamp (Unix seconds), or `None`.
        last_successful_check: Option<u64>,
    },
    /// The installed build is up to date for its channel.
    UpToDate {
        /// Embedded release metadata.
        config: UpdateConfig,
        /// Last successful check timestamp (Unix seconds), or `None`.
        last_successful_check: Option<u64>,
    },
    /// A newer compatible release is available on this channel.
    Available {
        /// Embedded release metadata.
        config: UpdateConfig,
        /// Last successful check timestamp (Unix seconds), or `None`.
        last_successful_check: Option<u64>,
        /// Offered display version string.
        version: String,
        /// Offered positive decimal build string.
        build: String,
        /// Optional plain-text release notes.
        release_notes: Option<String>,
    },
    /// The offered release archive is downloading.
    Downloading {
        /// Embedded release metadata.
        config: UpdateConfig,
        /// Last successful check timestamp (Unix seconds), or `None`.
        last_successful_check: Option<u64>,
        /// Nonnegative byte count downloaded so far.
        bytes_downloaded: u64,
        /// Expected total byte count when known, else `None`.
        bytes_total: Option<u64>,
    },
    /// The downloaded release is being verified.
    Verifying {
        /// Embedded release metadata.
        config: UpdateConfig,
        /// Last successful check timestamp (Unix seconds), or `None`.
        last_successful_check: Option<u64>,
    },
    /// A verified release is ready for explicit user restart and installation.
    ReadyToRestart {
        /// Embedded release metadata.
        config: UpdateConfig,
        /// Last successful check timestamp (Unix seconds), or `None`.
        last_successful_check: Option<u64>,
    },
    /// Explicit install was refused because active work or flush failure blocks
    /// quitting safely.
    Blocked {
        /// Embedded release metadata.
        config: UpdateConfig,
        /// Last successful check timestamp (Unix seconds), or `None`.
        last_successful_check: Option<u64>,
        /// Applicable blockers in canonical order.
        blockers: Vec<UpdateBlocker>,
    },
    /// Safe-to-quit gate passed and installation handoff is underway.
    Installing {
        /// Embedded release metadata.
        config: UpdateConfig,
        /// Last successful check timestamp (Unix seconds), or `None`.
        last_successful_check: Option<u64>,
    },
    /// An update operation failed in a specific phase.
    Error {
        /// Embedded release metadata.
        config: UpdateConfig,
        /// Last successful check timestamp (Unix seconds), or `None`.
        last_successful_check: Option<u64>,
        /// Phase where the failure occurred.
        kind: UpdateErrorKind,
        /// Whether Settings may show a Local Network permission hint.
        local_network_hint_eligible: bool,
    },
}

/// Wire-only mirror of [`UpdateStatus`] whose empty `Unconfigured {}` struct
/// variant ensures `deny_unknown_fields` rejects extra keys on
/// `{"status":"unconfigured"}` as well as on every configured variant.
#[derive(Deserialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum UpdateStatusWire {
    Unconfigured {},
    Idle {
        config: UpdateConfig,
        #[serde(default, deserialize_with = "deserialize_opt_safe_u64")]
        last_successful_check: Option<u64>,
    },
    Checking {
        config: UpdateConfig,
        #[serde(default, deserialize_with = "deserialize_opt_safe_u64")]
        last_successful_check: Option<u64>,
    },
    UpToDate {
        config: UpdateConfig,
        #[serde(default, deserialize_with = "deserialize_opt_safe_u64")]
        last_successful_check: Option<u64>,
    },
    Available {
        config: UpdateConfig,
        #[serde(default, deserialize_with = "deserialize_opt_safe_u64")]
        last_successful_check: Option<u64>,
        version: String,
        #[serde(deserialize_with = "deserialize_positive_decimal_build")]
        build: String,
        release_notes: Option<String>,
    },
    Downloading {
        config: UpdateConfig,
        #[serde(default, deserialize_with = "deserialize_opt_safe_u64")]
        last_successful_check: Option<u64>,
        #[serde(deserialize_with = "deserialize_safe_u64")]
        bytes_downloaded: u64,
        #[serde(default, deserialize_with = "deserialize_opt_safe_u64")]
        bytes_total: Option<u64>,
    },
    Verifying {
        config: UpdateConfig,
        #[serde(default, deserialize_with = "deserialize_opt_safe_u64")]
        last_successful_check: Option<u64>,
    },
    ReadyToRestart {
        config: UpdateConfig,
        #[serde(default, deserialize_with = "deserialize_opt_safe_u64")]
        last_successful_check: Option<u64>,
    },
    Blocked {
        config: UpdateConfig,
        #[serde(default, deserialize_with = "deserialize_opt_safe_u64")]
        last_successful_check: Option<u64>,
        blockers: Vec<UpdateBlocker>,
    },
    Installing {
        config: UpdateConfig,
        #[serde(default, deserialize_with = "deserialize_opt_safe_u64")]
        last_successful_check: Option<u64>,
    },
    Error {
        config: UpdateConfig,
        #[serde(default, deserialize_with = "deserialize_opt_safe_u64")]
        last_successful_check: Option<u64>,
        kind: UpdateErrorKind,
        local_network_hint_eligible: bool,
    },
}

impl From<UpdateStatusWire> for UpdateStatus {
    fn from(wire: UpdateStatusWire) -> Self {
        match wire {
            UpdateStatusWire::Unconfigured {} => Self::Unconfigured,
            UpdateStatusWire::Idle {
                config,
                last_successful_check,
            } => Self::Idle {
                config,
                last_successful_check,
            },
            UpdateStatusWire::Checking {
                config,
                last_successful_check,
            } => Self::Checking {
                config,
                last_successful_check,
            },
            UpdateStatusWire::UpToDate {
                config,
                last_successful_check,
            } => Self::UpToDate {
                config,
                last_successful_check,
            },
            UpdateStatusWire::Available {
                config,
                last_successful_check,
                version,
                build,
                release_notes,
            } => Self::Available {
                config,
                last_successful_check,
                version,
                build,
                release_notes,
            },
            UpdateStatusWire::Downloading {
                config,
                last_successful_check,
                bytes_downloaded,
                bytes_total,
            } => Self::Downloading {
                config,
                last_successful_check,
                bytes_downloaded,
                bytes_total,
            },
            UpdateStatusWire::Verifying {
                config,
                last_successful_check,
            } => Self::Verifying {
                config,
                last_successful_check,
            },
            UpdateStatusWire::ReadyToRestart {
                config,
                last_successful_check,
            } => Self::ReadyToRestart {
                config,
                last_successful_check,
            },
            UpdateStatusWire::Blocked {
                config,
                last_successful_check,
                blockers,
            } => Self::Blocked {
                config,
                last_successful_check,
                blockers,
            },
            UpdateStatusWire::Installing {
                config,
                last_successful_check,
            } => Self::Installing {
                config,
                last_successful_check,
            },
            UpdateStatusWire::Error {
                config,
                last_successful_check,
                kind,
                local_network_hint_eligible,
            } => Self::Error {
                config,
                last_successful_check,
                kind,
                local_network_hint_eligible,
            },
        }
    }
}

impl UpdateStatus {
    /// Builds [`UpdateStatus::Error`] from a safe [`UpdateFailure`]
    /// classification.
    #[must_use]
    pub const fn error(
        config: UpdateConfig,
        last_successful_check: Option<u64>,
        failure: UpdateFailure,
    ) -> Self {
        Self::Error {
            config,
            last_successful_check,
            kind: failure.kind(),
            local_network_hint_eligible: failure.local_network_hint_eligible(),
        }
    }
}

/// What triggered an update-check eligibility evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckTrigger {
    /// Periodic native 24-hour timer.
    Timer,
    /// App launch catch-up.
    Launch,
    /// System wake catch-up (`NSWorkspaceDidWakeNotification`).
    Wake,
    /// App foreground catch-up (`NSApplicationDidBecomeActiveNotification`).
    Foreground,
    /// Explicit user "Check for updates now" action.
    Manual,
}

impl CheckTrigger {
    const fn is_manual(self) -> bool {
        match self {
            Self::Manual => true,
            Self::Timer | Self::Launch | Self::Wake | Self::Foreground => false,
        }
    }
}

/// Why an update-check trigger was deferred without starting a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckDeferReason {
    /// The build has no embedded update configuration.
    Unconfigured,
    /// Automatic update checks are opted out (`auto_check_updates == false`).
    AutoCheckDisabled,
    /// The 24-hour deadline since the last successful check has not been reached.
    DailyDeadline,
    /// The retry backoff deadline after a failed check has not been reached.
    RetryDeadline,
}

/// Scheduling outcome for one update-check trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckDecision {
    /// Start a new update check request now.
    Start,
    /// Join the already in-flight update check request.
    Coalesce,
    /// Do not start a check right now, for a fixed reason.
    Defer(CheckDeferReason),
}

/// Safe, in-memory record of one check-scheduling decision for future host
/// logging.
///
/// Contains only typed decision and timing facts; never holds URLs, keys, or
/// raw error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckHistoryEntry {
    /// What triggered the decision.
    pub trigger: CheckTrigger,
    /// Supplied Unix timestamp in whole seconds when the decision was made.
    pub at_secs: u64,
    /// Whether automatic update checks were enabled for this evaluation.
    pub auto_check_updates: bool,
    /// Resulting decision (`Start`, `Coalesce`, or `Defer`).
    pub decision: CheckDecision,
    /// Last successful check timestamp known when the decision was made.
    pub last_successful_check: Option<u64>,
    /// Automatic check deadline known when the decision was made (`None` when
    /// initially due or unconfigured).
    pub next_auto_check_at: Option<u64>,
    /// Consecutive check failures prior to this decision.
    pub consecutive_failures: u32,
}

/// Computes the bounded geometric retry delay in seconds for the
/// `consecutive_failures`-th consecutive failed check (1-based: 300, 600, 1200,
/// 2400, 3600, ...). Returns `0` when `consecutive_failures` is `0`.
#[must_use]
pub fn retry_delay_secs(consecutive_failures: u32) -> u64 {
    if consecutive_failures == 0 {
        return 0;
    }
    let exp = consecutive_failures.saturating_sub(1);
    let mult = 1_u64.checked_shl(exp).unwrap_or(u64::MAX);
    INITIAL_RETRY_DELAY_SECS
        .saturating_mul(mult)
        .min(MAX_RETRY_DELAY_SECS)
}

/// Pure in-memory update check scheduler and status policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdatePolicy {
    config: Option<UpdateConfig>,
    status: UpdateStatus,
    check_in_flight: bool,
    last_successful_check: Option<u64>,
    next_auto_check_at: Option<u64>,
    consecutive_failures: u32,
    history: Vec<CheckHistoryEntry>,
}

impl UpdatePolicy {
    /// Creates a new policy for a configured (`Some`) or unconfigured (`None`)
    /// build.
    #[must_use]
    pub fn new(config: Option<UpdateConfig>) -> Self {
        let status = match &config {
            Some(cfg) => UpdateStatus::Idle {
                config: cfg.clone(),
                last_successful_check: None,
            },
            None => UpdateStatus::Unconfigured,
        };
        Self {
            config,
            status,
            check_in_flight: false,
            last_successful_check: None,
            next_auto_check_at: None,
            consecutive_failures: 0,
            history: Vec::new(),
        }
    }

    /// Current updater status.
    #[must_use]
    pub const fn status(&self) -> &UpdateStatus {
        &self.status
    }

    /// Embedded update config, if this build is configured.
    #[must_use]
    pub const fn config(&self) -> Option<&UpdateConfig> {
        self.config.as_ref()
    }

    /// Whether an update check is currently in flight.
    #[must_use]
    pub const fn check_in_flight(&self) -> bool {
        self.check_in_flight
    }

    /// Timestamp of the last successful check (Unix seconds), if any.
    #[must_use]
    pub const fn last_successful_check(&self) -> Option<u64> {
        self.last_successful_check
    }

    /// Scheduled automatic check deadline (Unix seconds), or `None` when
    /// initially due or unconfigured.
    #[must_use]
    pub const fn next_auto_check_at(&self) -> Option<u64> {
        self.next_auto_check_at
    }

    /// Number of consecutive failed checks since the last success.
    #[must_use]
    pub const fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    /// Safe in-memory history of check scheduling decisions, oldest first.
    #[must_use]
    pub fn check_history(&self) -> &[CheckHistoryEntry] {
        &self.history
    }

    /// Evaluates an update-check trigger at `now_secs` with the current
    /// `auto_check_updates` opt-in setting, updating in-flight state, status,
    /// and in-memory decision history.
    pub fn request_check(
        &mut self,
        trigger: CheckTrigger,
        now_secs: u64,
        auto_check_updates: bool,
    ) -> CheckDecision {
        let decision = self.decide_check(trigger, now_secs, auto_check_updates);
        let entry = CheckHistoryEntry {
            trigger,
            at_secs: now_secs,
            auto_check_updates,
            decision,
            last_successful_check: self.last_successful_check,
            next_auto_check_at: self.next_auto_check_at,
            consecutive_failures: self.consecutive_failures,
        };
        if self.history.len() == MAX_CHECK_HISTORY {
            let _dropped = self.history.remove(0);
        }
        self.history.push(entry);

        if decision == CheckDecision::Start
            && let Some(config) = self.config.clone()
        {
            self.check_in_flight = true;
            self.status = UpdateStatus::Checking {
                config,
                last_successful_check: self.last_successful_check,
            };
        }
        decision
    }

    fn decide_check(
        &self,
        trigger: CheckTrigger,
        now_secs: u64,
        auto_check_updates: bool,
    ) -> CheckDecision {
        if self.config.is_none() {
            return CheckDecision::Defer(CheckDeferReason::Unconfigured);
        }
        let is_manual = trigger.is_manual();
        if !is_manual && !auto_check_updates {
            return CheckDecision::Defer(CheckDeferReason::AutoCheckDisabled);
        }
        if self.check_in_flight {
            return CheckDecision::Coalesce;
        }
        if is_manual {
            return CheckDecision::Start;
        }
        if let Some(due_at) = self.next_auto_check_at
            && now_secs < due_at
        {
            let reason = if self.consecutive_failures > 0 {
                CheckDeferReason::RetryDeadline
            } else {
                CheckDeferReason::DailyDeadline
            };
            return CheckDecision::Defer(reason);
        }
        CheckDecision::Start
    }

    /// Records a successful check that found the installed build up to date,
    /// resetting any retry streak and scheduling the next daily check.
    pub fn record_up_to_date(&mut self, now_secs: u64) -> UpdateStatus {
        let Some(config) = self.config.clone() else {
            return UpdateStatus::Unconfigured;
        };
        self.check_in_flight = false;
        self.last_successful_check = Some(now_secs);
        self.consecutive_failures = 0;
        self.next_auto_check_at = Some(now_secs.saturating_add(AUTO_CHECK_INTERVAL_SECS));
        self.status = UpdateStatus::UpToDate {
            config,
            last_successful_check: self.last_successful_check,
        };
        self.status.clone()
    }

    /// Records a successful check that found a newer compatible release,
    /// resetting any retry streak and scheduling the next daily check.
    pub fn record_available(&mut self, now_secs: u64, offer: UpdateOffer) -> UpdateStatus {
        let Some(config) = self.config.clone() else {
            return UpdateStatus::Unconfigured;
        };
        self.check_in_flight = false;
        self.last_successful_check = Some(now_secs);
        self.consecutive_failures = 0;
        self.next_auto_check_at = Some(now_secs.saturating_add(AUTO_CHECK_INTERVAL_SECS));
        self.status = UpdateStatus::Available {
            config,
            last_successful_check: self.last_successful_check,
            version: offer.version,
            build: offer.build,
            release_notes: offer.release_notes,
        };
        self.status.clone()
    }

    /// Records a failed update check, preserving `last_successful_check`,
    /// advancing the bounded geometric retry deadline, and returning an error
    /// status (never `UpToDate`).
    pub fn record_check_failure(&mut self, now_secs: u64, failure: CheckFailure) -> UpdateStatus {
        let Some(config) = self.config.clone() else {
            return UpdateStatus::Unconfigured;
        };
        self.check_in_flight = false;
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let delay = retry_delay_secs(self.consecutive_failures);
        self.next_auto_check_at = Some(now_secs.saturating_add(delay));
        self.status = UpdateStatus::error(
            config,
            self.last_successful_check,
            UpdateFailure::Check(failure),
        );
        self.status.clone()
    }
}
