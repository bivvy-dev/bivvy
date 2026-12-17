//! Machine-wide weighted run slots and pre-run disk/load resource guards.
//!
//! Coordinates concurrent `bivvy` processes across repositories using OS file
//! locks stored under `~/.bivvy/slots/`. Because slot ownership is tied to open
//! OS file locks, killed or crashed processes release their slots automatically
//! without manual cleanup.

mod locks;
pub mod resources;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;

use crate::config::{
    parse_wait_timeout, ByteSize, ResourceLimitAction, RunSlotsSettings, SlotWeight, TimeoutValue,
};
use crate::error::{BivvyError, Result};

pub use locks::{inspect_active_slots, SlotGuard, SlotHolderInfo};
pub use resources::{free_disk_bytes, system_load_average, ResourceProbe, SystemResourceProbe};

use locks::{generate_unique_id, try_claim_slots, TryClaimOutcome, WaiterTicket};

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(50);
const WAIT_REPORT_HEARTBEAT: Duration = Duration::from_secs(10);

/// Resolved pre-run free disk space floor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDiskFloor {
    /// Minimum required free bytes.
    pub min_free_bytes: u64,
    /// Directory or mount path to inspect.
    pub path: PathBuf,
    /// Whether to refuse immediately or delay until space is available.
    pub action: ResourceLimitAction,
}

/// Resolved pre-run 1-minute system load limit.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedLoadLimit {
    /// Maximum allowed 1-minute load average.
    pub max: f64,
    /// Whether to refuse immediately or delay until load drops below `max`.
    pub action: ResourceLimitAction,
}

/// Resolved machine-wide run-slot budget and pre-run resource policy.
#[derive(Debug, Clone)]
pub struct RunSlotsPolicy {
    /// Directory where OS file locks and metadata live (defaults to `~/.bivvy/slots`).
    pub slots_dir: PathBuf,
    /// Optional machine-wide slot budget (`>= 1` when set).
    pub budget: Option<u32>,
    /// Optional wait deadline (`Some(Duration::ZERO)` = do not wait; `None` = wait until free or cancelled).
    pub wait_timeout: Option<Duration>,
    /// Optional pre-run disk floor check.
    pub disk: Option<ResolvedDiskFloor>,
    /// Optional pre-run system load check.
    pub load: Option<ResolvedLoadLimit>,
    /// Default slot weight for steps that do not declare one.
    pub default_weight: SlotWeight,
    /// Poll interval while waiting for slots or delayed resource checks.
    pub poll_interval: Duration,
}

impl RunSlotsPolicy {
    /// Build a resolved policy from YAML configuration settings.
    ///
    /// Returns `Ok(None)` when neither a slot budget nor any disk/load check is configured.
    /// Returns `Err(BivvyError::ConfigValidationError)` when any setting is invalid.
    pub fn from_settings(
        settings: &RunSlotsSettings,
        default_weight: Option<SlotWeight>,
        project_root: &Path,
    ) -> Result<Option<Self>> {
        let validation_errors = settings.validation_errors();
        if !validation_errors.is_empty() {
            return Err(BivvyError::ConfigValidationError {
                message: validation_errors.join("; "),
            });
        }

        if !settings.is_active() {
            return Ok(None);
        }

        let wait_timeout = match settings.wait_timeout.as_ref() {
            Some(tv) => parse_wait_timeout(tv)
                .map_err(|message| BivvyError::ConfigValidationError { message })?,
            None => None,
        };

        let disk = match settings.disk.as_ref() {
            Some(cfg) => {
                let min_free_bytes = cfg
                    .min_free
                    .parse_bytes()
                    .map_err(|message| BivvyError::ConfigValidationError { message })?;
                let path = match cfg.path.as_ref() {
                    Some(p) if p.is_absolute() => p.clone(),
                    Some(p) => project_root.join(p),
                    None => project_root.to_path_buf(),
                };
                Some(ResolvedDiskFloor {
                    min_free_bytes,
                    path,
                    action: cfg.action,
                })
            }
            None => None,
        };

        let load = settings.load.as_ref().map(|cfg| ResolvedLoadLimit {
            max: cfg.max,
            action: cfg.action,
        });

        let slots_dir = default_slots_dir()?;

        Ok(Some(Self {
            slots_dir,
            budget: settings.budget,
            wait_timeout,
            disk,
            load,
            default_weight: default_weight.unwrap_or_default(),
            poll_interval: DEFAULT_POLL_INTERVAL,
        }))
    }

    /// Return the effective slot weight a step requires under this policy.
    pub fn effective_weight(&self, step_weight: Option<SlotWeight>) -> u32 {
        match self.budget {
            Some(budget) => step_weight
                .unwrap_or(self.default_weight)
                .resolve_for_budget(budget),
            None => 0,
        }
    }
}

/// Request identifying the step acquiring run slots and passing pre-run guards.
#[derive(Debug, Clone)]
pub struct SlotRequest {
    /// Step name.
    pub step: String,
    /// Workflow name.
    pub workflow: String,
    /// Project root or worktree path.
    pub worktree: PathBuf,
    /// Optional resolved step weight override.
    pub weight: Option<SlotWeight>,
}

/// Specific condition a step is currently waiting for.
#[derive(Debug, Clone, PartialEq)]
pub enum WaitReason {
    /// Waiting for machine-wide run slots held by other processes or earlier waiters.
    Slots {
        /// Slots required by this step.
        needed: u32,
        /// Slots currently free.
        available: u32,
        /// Configured machine-wide slot budget.
        budget: u32,
        /// Live holders currently occupying slots.
        holders: Vec<SlotHolderInfo>,
        /// Number of live waiters strictly ahead in FIFO order.
        queued_ahead: usize,
    },
    /// Waiting for available free disk space to reach the configured floor.
    DiskFloor {
        /// Filesystem path being monitored.
        path: PathBuf,
        /// Measured available bytes.
        available_bytes: u64,
        /// Configured minimum free bytes.
        required_bytes: u64,
    },
    /// Waiting for 1-minute system load average to fall to or below the limit.
    LoadLimit {
        /// Measured 1-minute load average.
        current_load: f64,
        /// Configured maximum load average.
        max_load: f64,
    },
}

impl WaitReason {
    /// Stable short category identifier for structured event logs.
    pub fn category(&self) -> &'static str {
        match self {
            Self::Slots { .. } => "slots",
            Self::DiskFloor { .. } => "disk_floor",
            Self::LoadLimit { .. } => "load_limit",
        }
    }

    /// Human-readable description of what the step is waiting for.
    pub fn description(&self) -> String {
        match self {
            Self::Slots {
                needed,
                available,
                budget,
                holders,
                queued_ahead,
            } => {
                let in_use = budget.saturating_sub(*available);
                let slot_noun = if *needed == 1 { "slot" } else { "slots" };
                let mut parts = Vec::new();
                if !holders.is_empty() {
                    let holder_list = format_holders(holders);
                    parts.push(format!("{in_use}/{budget} in use by {holder_list}"));
                } else if in_use > 0 {
                    parts.push(format!("{in_use}/{budget} in use"));
                }
                if *queued_ahead > 0 {
                    let waiter_noun = if *queued_ahead == 1 {
                        "waiter"
                    } else {
                        "waiters"
                    };
                    parts.push(format!("{queued_ahead} {waiter_noun} ahead in queue"));
                }
                if parts.is_empty() {
                    format!("{needed}/{budget} run {slot_noun}")
                } else {
                    format!("{needed}/{budget} run {slot_noun} ({})", parts.join("; "))
                }
            }
            Self::DiskFloor {
                path,
                available_bytes,
                required_bytes,
            } => format!(
                "free disk space on {} ({} available, requires at least {})",
                path.display(),
                ByteSize::format_bytes(*available_bytes),
                ByteSize::format_bytes(*required_bytes)
            ),
            Self::LoadLimit {
                current_load,
                max_load,
            } => format!("system load to drop (current {current_load:.2}, limit {max_load:.2})"),
        }
    }
}

/// Snapshot emitted whenever a step reports that it is waiting.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotWaitStatus {
    /// Step name.
    pub step: String,
    /// Specific condition blocking start right now.
    pub reason: WaitReason,
    /// Time elapsed waiting so far.
    pub elapsed: Duration,
    /// Configured wait limit, if any.
    pub wait_timeout: Option<Duration>,
}

impl SlotWaitStatus {
    /// Format a clear user-facing waiting line.
    pub fn message(&self) -> String {
        let base = format!("Waiting for {}", self.reason.description());
        match self.wait_timeout {
            Some(limit) if !limit.is_zero() => {
                format!(
                    "{base} (wait limit {})",
                    TimeoutValue::format_duration(limit)
                )
            }
            _ => base,
        }
    }
}

/// Events emitted during pre-run resource checks and slot acquisition.
#[derive(Debug, Clone)]
pub enum SlotWaitEvent {
    /// The step is waiting for a slot or delayed resource check.
    Waiting(SlotWaitStatus),
    /// All pre-run checks passed and required slots were acquired.
    Ready {
        /// Step name.
        step: String,
        /// Total duration spent waiting before starting.
        waited: Duration,
    },
}

/// Thread-safe callback notified of wait status transitions.
pub type WaitStatusCallback = Arc<dyn Fn(&SlotWaitEvent) + Send + Sync>;

/// Outcome of acquiring pre-run guards and machine-wide slots for a step.
pub enum SlotAcquireOutcome {
    /// Ready to run, holding an optional [`SlotGuard`] for the step's lifetime.
    Acquired(Option<SlotGuard>),
    /// Interrupted or cancelled while waiting.
    Cancelled,
}

/// Return the default machine-wide slot lock directory (`~/.bivvy/slots`).
pub fn default_slots_dir() -> Result<PathBuf> {
    let home = crate::sys::home_dir().ok_or_else(|| {
        BivvyError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "could not determine home directory for ~/.bivvy/slots",
        ))
    })?;
    Ok(home.join(".bivvy").join("slots"))
}

/// Evaluate pre-run disk/load checks and acquire machine-wide run slots using live OS probes.
pub fn acquire_for_step(
    policy: &RunSlotsPolicy,
    request: &SlotRequest,
    is_cancelled: &dyn Fn() -> bool,
    on_event: Option<&WaitStatusCallback>,
) -> Result<SlotAcquireOutcome> {
    acquire_for_step_with_probe(
        policy,
        request,
        &SystemResourceProbe,
        is_cancelled,
        on_event,
    )
}

/// Evaluate pre-run disk/load checks and acquire machine-wide run slots using a custom [`ResourceProbe`].
pub fn acquire_for_step_with_probe<P: ResourceProbe>(
    policy: &RunSlotsPolicy,
    request: &SlotRequest,
    probe: &P,
    is_cancelled: &dyn Fn() -> bool,
    on_event: Option<&WaitStatusCallback>,
) -> Result<SlotAcquireOutcome> {
    let wait_started = Instant::now();
    let deadline = policy
        .wait_timeout
        .and_then(|limit| wait_started.checked_add(limit));
    let effective_weight = policy.effective_weight(request.weight);
    let register_waiter_if_busy = policy.wait_timeout != Some(Duration::ZERO);

    let worktree = request
        .worktree
        .canonicalize()
        .unwrap_or_else(|_| request.worktree.clone());
    let holder_id = generate_unique_id();

    let mut waiter_ticket: Option<WaiterTicket> = None;
    let mut last_reported_key: Option<String> = None;
    let mut last_reported_at: Option<Instant> = None;
    let mut warned_unsupported_load = false;

    loop {
        if is_cancelled() {
            return Ok(SlotAcquireOutcome::Cancelled);
        }

        if let Some(ref disk) = policy.disk {
            let available_bytes =
                probe
                    .free_disk_bytes(&disk.path)
                    .map_err(|err| BivvyError::SlotUnavailable {
                        message: format!(
                            "Step '{}' refused: could not check free disk space on {}: {err}",
                            request.step,
                            disk.path.display()
                        ),
                    })?;
            if available_bytes < disk.min_free_bytes {
                let reason = WaitReason::DiskFloor {
                    path: disk.path.clone(),
                    available_bytes,
                    required_bytes: disk.min_free_bytes,
                };
                match disk.action {
                    ResourceLimitAction::Refuse => {
                        return Err(BivvyError::SlotUnavailable {
                            message: format!(
                                "Step '{}' refused: free disk space on {} is {} (requires at least {})",
                                request.step,
                                disk.path.display(),
                                ByteSize::format_bytes(available_bytes),
                                ByteSize::format_bytes(disk.min_free_bytes)
                            ),
                        });
                    }
                    ResourceLimitAction::Delay => {
                        waiter_ticket.take();
                        if let Some(err) = check_wait_deadline(
                            &request.step,
                            &reason,
                            deadline,
                            policy.wait_timeout,
                            wait_started,
                        ) {
                            return Err(err);
                        }
                        emit_wait_status(
                            &request.step,
                            reason,
                            wait_started.elapsed(),
                            policy.wait_timeout,
                            on_event,
                            &mut last_reported_key,
                            &mut last_reported_at,
                        );
                        sleep_until_poll(policy.poll_interval, deadline);
                        continue;
                    }
                }
            }
        }

        if let Some(ref load) = policy.load {
            let current_load = match probe.load_average_1m() {
                Ok(val) => Some(val),
                Err(err) if err.kind() == std::io::ErrorKind::Unsupported => {
                    if !warned_unsupported_load {
                        tracing::warn!(
                            "Skipping system load check for step '{}': {err}",
                            request.step
                        );
                        warned_unsupported_load = true;
                    }
                    None
                }
                Err(err) => {
                    return Err(BivvyError::SlotUnavailable {
                        message: format!(
                            "Step '{}' refused: could not check system load average: {err}",
                            request.step
                        ),
                    });
                }
            };
            if let Some(current_load) = current_load {
                if current_load > load.max {
                    let reason = WaitReason::LoadLimit {
                        current_load,
                        max_load: load.max,
                    };
                    match load.action {
                        ResourceLimitAction::Refuse => {
                            return Err(BivvyError::SlotUnavailable {
                                message: format!(
                                    "Step '{}' refused: system load average is {current_load:.2} (limit {:.2})",
                                    request.step, load.max
                                ),
                            });
                        }
                        ResourceLimitAction::Delay => {
                            waiter_ticket.take();
                            if let Some(err) = check_wait_deadline(
                                &request.step,
                                &reason,
                                deadline,
                                policy.wait_timeout,
                                wait_started,
                            ) {
                                return Err(err);
                            }
                            emit_wait_status(
                                &request.step,
                                reason,
                                wait_started.elapsed(),
                                policy.wait_timeout,
                                on_event,
                                &mut last_reported_key,
                                &mut last_reported_at,
                            );
                            sleep_until_poll(policy.poll_interval, deadline);
                            continue;
                        }
                    }
                }
            }
        }

        if let Some(budget) = policy.budget {
            if effective_weight > 0 {
                let holder = SlotHolderInfo {
                    holder_id: holder_id.clone(),
                    pid: std::process::id(),
                    workflow: request.workflow.clone(),
                    step: request.step.clone(),
                    weight: effective_weight,
                    started_at: Utc::now(),
                    worktree: worktree.clone(),
                };

                match try_claim_slots(
                    &policy.slots_dir,
                    budget,
                    effective_weight,
                    &holder,
                    &mut waiter_ticket,
                    register_waiter_if_busy,
                )? {
                    TryClaimOutcome::Acquired(guard) => {
                        if let Some(cb) = on_event {
                            cb(&SlotWaitEvent::Ready {
                                step: request.step.clone(),
                                waited: wait_started.elapsed(),
                            });
                        }
                        return Ok(SlotAcquireOutcome::Acquired(Some(guard)));
                    }
                    TryClaimOutcome::Busy {
                        available,
                        holders,
                        queued_ahead,
                    } => {
                        let reason = WaitReason::Slots {
                            needed: effective_weight,
                            available,
                            budget,
                            holders,
                            queued_ahead,
                        };
                        if let Some(err) = check_wait_deadline(
                            &request.step,
                            &reason,
                            deadline,
                            policy.wait_timeout,
                            wait_started,
                        ) {
                            return Err(err);
                        }
                        emit_wait_status(
                            &request.step,
                            reason,
                            wait_started.elapsed(),
                            policy.wait_timeout,
                            on_event,
                            &mut last_reported_key,
                            &mut last_reported_at,
                        );
                        sleep_until_poll(policy.poll_interval, deadline);
                        continue;
                    }
                }
            }
        }

        if let Some(cb) = on_event {
            cb(&SlotWaitEvent::Ready {
                step: request.step.clone(),
                waited: wait_started.elapsed(),
            });
        }
        return Ok(SlotAcquireOutcome::Acquired(None));
    }
}

fn check_wait_deadline(
    step: &str,
    reason: &WaitReason,
    deadline: Option<Instant>,
    wait_timeout: Option<Duration>,
    wait_started: Instant,
) -> Option<BivvyError> {
    let deadline = deadline?;
    if Instant::now() < deadline {
        return None;
    }

    let desc = reason.description();
    let message = match wait_timeout {
        Some(limit) if limit.is_zero() => {
            format!("Step '{step}' could not start: {desc} unavailable (wait_timeout is 0)")
        }
        Some(limit) => format!(
            "Step '{step}' timed out after {} waiting for {desc}",
            TimeoutValue::format_duration(limit)
        ),
        None => format!(
            "Step '{step}' timed out after {} waiting for {desc}",
            TimeoutValue::format_duration(wait_started.elapsed())
        ),
    };
    Some(BivvyError::SlotUnavailable { message })
}

fn emit_wait_status(
    step: &str,
    reason: WaitReason,
    elapsed: Duration,
    wait_timeout: Option<Duration>,
    on_event: Option<&WaitStatusCallback>,
    last_key: &mut Option<String>,
    last_at: &mut Option<Instant>,
) {
    let Some(cb) = on_event else {
        return;
    };
    let key = wait_report_key(&reason);
    let now = Instant::now();
    let changed = last_key.as_deref() != Some(key.as_str());
    let heartbeat_due =
        last_at.is_none_or(|prev| now.duration_since(prev) >= WAIT_REPORT_HEARTBEAT);
    if !changed && !heartbeat_due {
        return;
    }

    *last_key = Some(key);
    *last_at = Some(now);
    cb(&SlotWaitEvent::Waiting(SlotWaitStatus {
        step: step.to_string(),
        reason,
        elapsed,
        wait_timeout,
    }));
}

fn wait_report_key(reason: &WaitReason) -> String {
    match reason {
        WaitReason::Slots {
            needed,
            available,
            budget,
            holders,
            queued_ahead,
        } => {
            let ids: Vec<&str> = holders.iter().map(|h| h.holder_id.as_str()).collect();
            format!(
                "slots:{needed}:{available}:{budget}:{queued_ahead}:{}",
                ids.join(",")
            )
        }
        WaitReason::DiskFloor { path, .. } => format!("disk:{}", path.display()),
        WaitReason::LoadLimit { .. } => "load".to_string(),
    }
}

fn sleep_until_poll(poll_interval: Duration, deadline: Option<Instant>) {
    let sleep_for = match deadline {
        Some(d) => {
            let remaining = d.saturating_duration_since(Instant::now());
            poll_interval.min(remaining)
        }
        None => poll_interval,
    };
    if !sleep_for.is_zero() {
        std::thread::sleep(sleep_for);
    }
}

fn format_holders(holders: &[SlotHolderInfo]) -> String {
    holders
        .iter()
        .map(|h| {
            if h.weight > 1 {
                format!("'{}' [pid {}, weight {}]", h.step, h.pid, h.weight)
            } else {
                format!("'{}' [pid {}]", h.step, h.pid)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}
