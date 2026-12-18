//! Worktree-scoped run lock, active-run inspection, and cancellation.
//!
//! A step with `run_lock: true` holds a lock file in its worktree naming the
//! active process, workflow, step, and starting git tree. The lock is always
//! removed when the step ends, stale locks left by crashed processes are
//! detected and ignored, and `bivvy cancel` stops the active run's entire
//! process tree immediately while recording the run as cancelled.

mod fallback;
mod git_tree;
pub mod process;

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{BivvyError, Result};
use crate::sys::{random_bytes, write_atomic};

pub use git_tree::capture_starting_tree;
pub use process::{
    is_process_alive, kill_process_group, kill_process_immediate, kill_process_tree,
    signal_process_term, terminate_child_process_tree, CancelSignalGuard,
};

use fallback::record_cancelled_fallback;
use git_tree::resolve_git_dir;
use process::{is_signal_cancelled, set_active_child_pgid};

pub(super) const LOCK_ACQUIRE_ATTEMPTS: usize = 16;
const LOCK_READ_RETRIES: usize = 20;
const LOCK_READ_RETRY_DELAY: Duration = Duration::from_millis(10);
const CANCEL_GRACE_PERIOD: Duration = Duration::from_millis(500);
const CANCEL_CLEANUP_ALLOWANCE: Duration = Duration::from_secs(5);
const CANCEL_FORCE_WAIT: Duration = Duration::from_millis(250);
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Metadata stored inside a worktree's run lock file while a gated step runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunLockInfo {
    /// Process ID of the running `bivvy` process.
    pub pid: u32,
    /// Workflow name being executed.
    pub workflow: String,
    /// Step name currently executing under this lock.
    pub step: String,
    /// Git tree ID captured before the step started, if in a git repository.
    pub tree: Option<String>,
    /// UTC timestamp when the locked step started.
    pub started_at: DateTime<Utc>,
    /// Canonical path of the worktree / project root.
    pub worktree: PathBuf,
    /// Process ID of the active child shell command, if spawned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_pid: Option<u32>,
    /// Process group / session ID of the active child shell command on Unix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_pgid: Option<u32>,
    /// Path to the active session's JSONL event log, if enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<PathBuf>,
    /// Unique identifier for this lock acquisition.
    pub lock_id: String,
    /// True once a cancelled run has stopped its main command and is executing
    /// post-cancel `after` hooks while still holding the worktree lock.
    #[serde(default, skip_serializing_if = "is_false")]
    pub tearing_down: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// RAII guard that owns a worktree run lock for the duration of a gated step.
///
/// Dropping the guard removes the lock metadata and sidecar OS lock file and
/// releases the OS lock, ensuring cleanup regardless of success, failure,
/// cancellation, error, or panic unwinding.
pub struct RunLockGuard {
    os_file: Option<File>,
    os_path: PathBuf,
    path: PathBuf,
    info: RunLockInfo,
    signal_guard: Option<CancelSignalGuard>,
}

impl RunLockGuard {
    /// Acquire the worktree run lock for `step` in `workflow`.
    ///
    /// Ignores and replaces stale locks left behind by crashed processes.
    /// Returns [`BivvyError::RunLocked`] if another live process currently holds
    /// the lock for this worktree.
    pub fn acquire(
        project_root: &Path,
        workflow: &str,
        step: &str,
        log_path: Option<PathBuf>,
    ) -> Result<Self> {
        let path = run_lock_path(project_root);
        let os_path = os_lock_path(&path);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let worktree = project_root
            .canonicalize()
            .unwrap_or_else(|_| project_root.to_path_buf());
        let lock_id = generate_lock_id();

        for attempt in 0..LOCK_ACQUIRE_ATTEMPTS {
            let os_file = match OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&os_path)
            {
                Ok(f) => f,
                Err(err)
                    if cfg!(not(unix))
                        && err.kind() == std::io::ErrorKind::PermissionDenied
                        && attempt + 1 < LOCK_ACQUIRE_ATTEMPTS =>
                {
                    std::thread::sleep(LOCK_READ_RETRY_DELAY);
                    continue;
                }
                Err(err) => return Err(BivvyError::Io(err)),
            };

            match os_file.try_lock() {
                Ok(()) => {
                    if !same_inode(&os_file, &os_path) {
                        unlock_file_logged(&os_file, &os_path);
                        continue;
                    }

                    let tree = capture_starting_tree(project_root);
                    let info = RunLockInfo {
                        pid: std::process::id(),
                        workflow: workflow.to_string(),
                        step: step.to_string(),
                        tree,
                        started_at: Utc::now(),
                        worktree,
                        child_pid: None,
                        child_pgid: None,
                        log_path,
                        lock_id,
                        tearing_down: false,
                    };

                    let signal_guard = CancelSignalGuard::install();
                    if let Err(err) = write_lock_info_atomic(&path, &info) {
                        unlock_file_logged(&os_file, &os_path);
                        return Err(err);
                    }
                    return Ok(Self {
                        os_file: Some(os_file),
                        os_path,
                        path,
                        info,
                        signal_guard: Some(signal_guard),
                    });
                }
                Err(TryLockError::WouldBlock) => {
                    if !same_inode(&os_file, &os_path) {
                        continue;
                    }
                    let holder = read_lock_info_from_path_with_retry(&path);
                    if holder.is_none() && (!same_inode(&os_file, &os_path) || !os_path.exists()) {
                        continue;
                    }
                    let (step_name, workflow_name, pid) = holder
                        .map(|h| (h.step, h.workflow, h.pid))
                        .unwrap_or_else(|| ("unknown".to_string(), "unknown".to_string(), 0));
                    return Err(BivvyError::RunLocked {
                        step: step_name,
                        workflow: workflow_name,
                        pid,
                    });
                }
                Err(TryLockError::Error(err)) => return Err(BivvyError::Io(err)),
            }
        }

        Err(BivvyError::Io(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            format!("failed to acquire run lock at {}", path.display()),
        )))
    }

    /// Return the metadata written into the lock file.
    pub fn info(&self) -> &RunLockInfo {
        &self.info
    }

    /// Return the path to the lock file on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Return the unique identifier for this lock acquisition.
    pub fn lock_id(&self) -> &str {
        &self.info.lock_id
    }

    /// Record the spawned child shell PID and Unix process group ID in the lock.
    pub fn register_child(&mut self, pid: u32, pgid: Option<u32>) -> Result<()> {
        self.info.child_pid = Some(pid);
        self.info.child_pgid = pgid;
        set_active_child_pgid(pgid);
        write_lock_info_atomic(&self.path, &self.info)
    }

    /// Clear the active child tracking after a command finishes.
    pub fn clear_child(&mut self) {
        set_active_child_pgid(None);
        if self.info.child_pid.is_some() || self.info.child_pgid.is_some() {
            self.info.child_pid = None;
            self.info.child_pgid = None;
            if !self.is_cancelled() {
                if let Err(err) = write_lock_info_atomic(&self.path, &self.info) {
                    tracing::warn!(
                        "Failed to clear child PID in run lock {}: {err}",
                        self.path.display()
                    );
                }
            }
        }
    }

    /// Transition this lock into post-cancel teardown mode while keeping the
    /// worktree lock held until `after` hooks finish.
    pub fn enter_teardown(&mut self) -> Result<()> {
        self.info.tearing_down = true;
        self.info.child_pid = None;
        self.info.child_pgid = None;
        set_active_child_pgid(None);
        write_lock_info_atomic(&self.path, &self.info)
    }

    /// Record the spawned post-cancel teardown hook PID and Unix process group ID.
    pub fn register_teardown_child(&mut self, pid: u32, pgid: Option<u32>) -> Result<()> {
        self.info.child_pid = Some(pid);
        self.info.child_pgid = pgid;
        set_active_child_pgid(pgid);
        write_lock_info_atomic(&self.path, &self.info)
    }

    /// Clear the active post-cancel teardown child tracking after a hook finishes.
    pub fn clear_teardown_child(&mut self) {
        set_active_child_pgid(None);
        if self.info.child_pid.is_some() || self.info.child_pgid.is_some() {
            self.info.child_pid = None;
            self.info.child_pgid = None;
            if let Err(err) = write_lock_info_atomic(&self.path, &self.info) {
                tracing::warn!(
                    "Failed to clear teardown child PID in run lock {}: {err}",
                    self.path.display()
                );
            }
        }
    }

    /// Return whether cancellation has been requested for this locked run.
    pub fn is_cancelled(&self) -> bool {
        is_signal_cancelled() || cancel_marker_path(&self.path, &self.info.lock_id).exists()
    }

    /// Return whether post-cancel teardown has been force-stopped by a second
    /// `bivvy cancel` or an interrupt signal.
    pub fn is_teardown_cancelled(&self) -> bool {
        is_signal_cancelled() || teardown_stop_marker_path(&self.path, &self.info.lock_id).exists()
    }

    /// Transfer ownership of the cancellation signal guard out of this lock guard
    /// so signal deferral can persist while a cancelled step flushes state and logs.
    pub fn take_signal_guard(&mut self) -> Option<CancelSignalGuard> {
        self.signal_guard.take()
    }
}

impl Drop for RunLockGuard {
    fn drop(&mut self) {
        set_active_child_pgid(None);
        if read_lock_info_from_path(&self.path)
            .is_some_and(|existing| existing.lock_id == self.info.lock_id)
        {
            remove_file_logged(&self.path, "run lock");
        }
        if let Some(os_file) = self.os_file.take() {
            release_and_remove_sidecar(os_file, &self.os_path, "run lock sidecar");
        }
    }
}

/// Outcome of calling [`cancel_active_run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelOutcome {
    /// An active locked run was stopped, recorded as cancelled, and unlocked.
    Cancelled(RunLockInfo),
    /// No active run was holding a lock in this worktree (or only a stale lock existed).
    NoActiveRun,
    /// An active run exists, but its workflow did not match the requested filter.
    WorkflowMismatch {
        /// The active run that was left untouched.
        active: RunLockInfo,
    },
    /// An active run exists, but its step did not match the requested filter.
    StepMismatch {
        /// The active run that was left untouched.
        active: RunLockInfo,
    },
}

/// Compute the worktree-scoped lock file path for `project_root`.
///
/// Inside a git checkout or linked worktree, places the lock under
/// `<git-dir>/bivvy/run.lock` so each worktree has an isolated lock that never
/// dirties `git status`. Outside git repositories, uses `<project_root>/.bivvy/run.lock`.
pub fn run_lock_path(project_root: &Path) -> PathBuf {
    if let Some(git_dir) = resolve_git_dir(project_root) {
        return git_dir.join("bivvy").join("run.lock");
    }
    project_root.join(".bivvy").join("run.lock")
}

/// Inspect the worktree's run lock and return the active run if one is live.
///
/// Stale locks left by crashed processes are ignored and return `Ok(None)`.
pub fn inspect_active_run(project_root: &Path) -> Result<Option<RunLockInfo>> {
    let path = run_lock_path(project_root);
    match inspect_lock_file(&path)? {
        LockInspection::Active(info) => Ok(Some(info)),
        LockInspection::Absent | LockInspection::Stale => Ok(None),
    }
}

/// Remove the cancellation markers after the running process has recorded the
/// cancelled outcome into persistent state and the event log.
pub fn acknowledge_cancellation(project_root: &Path, lock_id: &str) {
    let path = run_lock_path(project_root);
    let marker = cancel_marker_path(&path, lock_id);
    let teardown_marker = teardown_stop_marker_path(&path, lock_id);
    remove_file_logged(&marker, "cancel marker");
    remove_file_logged(&teardown_marker, "teardown stop marker");
}

/// Cancel the active locked run in `project_root`, optionally filtered by
/// `workflow_filter` and `step_filter`.
///
/// Stops the active run's entire process tree immediately, guarantees the step
/// and run are recorded as cancelled (never passed or failed), and removes the
/// lock file.
pub fn cancel_active_run(
    project_root: &Path,
    workflow_filter: Option<&str>,
    step_filter: Option<&str>,
) -> Result<CancelOutcome> {
    let path = run_lock_path(project_root);
    let info = match inspect_lock_file(&path)? {
        LockInspection::Active(info) => info,
        LockInspection::Stale => {
            remove_stale_lock(&path);
            return Ok(CancelOutcome::NoActiveRun);
        }
        LockInspection::Absent => return Ok(CancelOutcome::NoActiveRun),
    };

    if let Some(expected_wf) = workflow_filter {
        if info.workflow != expected_wf {
            return Ok(CancelOutcome::WorkflowMismatch { active: info });
        }
    }

    if let Some(expected_step) = step_filter {
        if info.step != expected_step {
            return Ok(CancelOutcome::StepMismatch { active: info });
        }
    }

    let force_stop_teardown = info.tearing_down;
    let marker_path = cancel_marker_path(&path, &info.lock_id);
    let teardown_marker_path = teardown_stop_marker_path(&path, &info.lock_id);
    if !create_cancel_marker_if_lock_matches(&path, &marker_path, &info)? {
        return Ok(CancelOutcome::NoActiveRun);
    }
    if force_stop_teardown
        && !create_cancel_marker_if_lock_matches(&path, &teardown_marker_path, &info)?
    {
        remove_file_logged(&teardown_marker_path, "teardown stop marker");
        return Ok(CancelOutcome::NoActiveRun);
    }

    if force_stop_teardown {
        if info.pid != std::process::id() {
            signal_process_term(info.pid)?;
        }
        kill_process_tree(info.pid, info.child_pid, info.child_pgid);
    } else {
        kill_process_tree(info.pid, info.child_pid, info.child_pgid);
        if info.pid != std::process::id() {
            signal_process_term(info.pid)?;
        }
    }

    let mut latest = info.clone();
    let response = wait_for_cancel_response(
        &path,
        &mut latest,
        CANCEL_GRACE_PERIOD,
        !force_stop_teardown,
    );
    match response {
        CancelWaitState::TearingDown => {
            wait_for_teardown_completion(&path, &latest);
            if latest.pid != std::process::id() && is_process_alive(latest.pid) {
                wait_for_cleanup_completion(&path, &latest, CANCEL_CLEANUP_ALLOWANCE);
            }
        }
        CancelWaitState::LockReleased => {
            wait_for_cleanup_completion(&path, &latest, CANCEL_CLEANUP_ALLOWANCE);
        }
        CancelWaitState::Finished | CancelWaitState::StillLocked => {}
    }

    let needs_force_kill = response == CancelWaitState::StillLocked
        || (marker_path.exists()
            && latest.pid != std::process::id()
            && is_process_alive(latest.pid));

    if needs_force_kill && latest.pid != std::process::id() && is_process_alive(latest.pid) {
        kill_process_tree(latest.pid, latest.child_pid, latest.child_pgid);
        kill_process_immediate(latest.pid);
        wait_for_cleanup_completion(&path, &latest, CANCEL_FORCE_WAIT);
    }

    match fs::remove_file(&marker_path) {
        Ok(()) => {
            remove_file_logged(&teardown_marker_path, "teardown stop marker");
            record_cancelled_fallback(project_root, &latest)?;
            remove_lock_matching_id(&path, &latest.lock_id);
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            remove_file_logged(&teardown_marker_path, "teardown stop marker");
        }
        Err(err) => {
            tracing::warn!(
                "Failed to remove cancel marker {}: {err}",
                marker_path.display()
            );
            return Err(BivvyError::Io(err));
        }
    }

    Ok(CancelOutcome::Cancelled(latest))
}

enum LockInspection {
    Absent,
    Stale,
    Active(RunLockInfo),
}

fn os_lock_path(meta_path: &Path) -> PathBuf {
    let mut name = meta_path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("run.lock"));
    name.push(".os");
    meta_path.with_file_name(name)
}

fn inspect_lock_file(path: &Path) -> Result<LockInspection> {
    let os_path = os_lock_path(path);
    for attempt in 0..LOCK_ACQUIRE_ATTEMPTS {
        match File::open(&os_path) {
            Ok(os_file) => match os_file.try_lock_shared() {
                Ok(()) => {
                    if !same_inode(&os_file, &os_path) {
                        unlock_file_logged(&os_file, &os_path);
                        continue;
                    }
                    let stale = path.exists();
                    unlock_file_logged(&os_file, &os_path);
                    drop(os_file);
                    return Ok(if stale {
                        LockInspection::Stale
                    } else {
                        LockInspection::Absent
                    });
                }
                Err(TryLockError::WouldBlock) => {
                    if !same_inode(&os_file, &os_path) {
                        continue;
                    }
                    if let Some(info) = read_lock_info_from_path_with_retry(path) {
                        return Ok(LockInspection::Active(info));
                    }
                    if !same_inode(&os_file, &os_path) || !path.exists() {
                        continue;
                    }
                    return Err(BivvyError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!(
                            "run lock at {} is held by an active process but its metadata could not be read",
                            path.display()
                        ),
                    )));
                }
                Err(TryLockError::Error(err)) => return Err(BivvyError::Io(err)),
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(if path.exists() {
                    LockInspection::Stale
                } else {
                    LockInspection::Absent
                });
            }
            Err(err)
                if cfg!(not(unix))
                    && err.kind() == std::io::ErrorKind::PermissionDenied
                    && attempt + 1 < LOCK_ACQUIRE_ATTEMPTS =>
            {
                std::thread::sleep(LOCK_READ_RETRY_DELAY);
                continue;
            }
            Err(err) => return Err(BivvyError::Io(err)),
        }
    }

    Ok(LockInspection::Absent)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CancelWaitState {
    Finished,
    TearingDown,
    LockReleased,
    StillLocked,
}

fn wait_for_cancel_response(
    lock_path: &Path,
    latest: &mut RunLockInfo,
    timeout: Duration,
    allow_teardown: bool,
) -> CancelWaitState {
    let deadline = Instant::now() + timeout;
    let marker_path = cancel_marker_path(lock_path, &latest.lock_id);

    loop {
        if let Some(updated) = read_lock_info_from_path(lock_path) {
            if updated.lock_id == latest.lock_id {
                if allow_teardown && updated.tearing_down {
                    *latest = updated;
                    return CancelWaitState::TearingDown;
                }
                if updated.child_pid != latest.child_pid || updated.child_pgid != latest.child_pgid
                {
                    latest.child_pid = updated.child_pid;
                    latest.child_pgid = updated.child_pgid;
                    kill_process_tree(latest.pid, latest.child_pid, latest.child_pgid);
                }
            }
        }

        let lock_still_held = matches!(
            read_lock_info_from_path(lock_path),
            Some(ref current) if current.lock_id == latest.lock_id
        );
        let marker_gone = !marker_path.exists();
        let process_exited = latest.pid == std::process::id() || !is_process_alive(latest.pid);

        if process_exited || (marker_gone && !lock_still_held) {
            return CancelWaitState::Finished;
        }
        if !lock_still_held {
            return CancelWaitState::LockReleased;
        }
        if Instant::now() >= deadline {
            return CancelWaitState::StillLocked;
        }
        std::thread::sleep(CANCEL_POLL_INTERVAL);
    }
}

fn wait_for_teardown_completion(lock_path: &Path, latest: &RunLockInfo) {
    loop {
        let still_tearing_down = read_lock_info_from_path(lock_path)
            .is_some_and(|current| current.lock_id == latest.lock_id && current.tearing_down);
        let process_alive = latest.pid != std::process::id() && is_process_alive(latest.pid);
        if !still_tearing_down || !process_alive {
            return;
        }
        std::thread::sleep(CANCEL_POLL_INTERVAL);
    }
}

fn wait_for_cleanup_completion(lock_path: &Path, latest: &RunLockInfo, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let marker_path = cancel_marker_path(lock_path, &latest.lock_id);

    while Instant::now() < deadline {
        let marker_gone = !marker_path.exists();
        let process_exited = latest.pid == std::process::id() || !is_process_alive(latest.pid);
        if marker_gone || process_exited {
            return;
        }
        std::thread::sleep(CANCEL_POLL_INTERVAL);
    }
}

fn cancel_marker_path(lock_path: &Path, lock_id: &str) -> PathBuf {
    let parent = lock_path.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!("cancel.{lock_id}"))
}

fn teardown_stop_marker_path(lock_path: &Path, lock_id: &str) -> PathBuf {
    let parent = lock_path.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!("teardown-stop.{lock_id}"))
}

fn create_cancel_marker_if_lock_matches(
    lock_path: &Path,
    marker_path: &Path,
    info: &RunLockInfo,
) -> Result<bool> {
    let still_matches =
        read_lock_info_from_path(lock_path).is_some_and(|current| current.lock_id == info.lock_id);
    if !still_matches {
        return Ok(false);
    }

    let payload = serde_json::json!({
        "lock_id": info.lock_id,
        "pid": info.pid,
        "workflow": info.workflow,
        "step": info.step,
        "tree": info.tree,
        "cancelled_at": Utc::now(),
    });
    let bytes = serde_json::to_vec_pretty(&payload)
        .map_err(|e| anyhow::anyhow!("failed to serialize cancel marker: {e}"))?;

    match OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(marker_path)
    {
        Ok(mut f) => {
            f.write_all(&bytes)?;
            f.sync_data()?;
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(true),
        Err(err) => Err(BivvyError::Io(err)),
    }
}

pub(super) fn remove_file_logged(path: &Path, label: &str) {
    if let Err(err) = fs::remove_file(path) {
        if err.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!("Failed to remove {label} at {}: {err}", path.display());
        }
    }
}

fn unlock_file_logged(file: &File, path: &Path) {
    if let Err(err) = file.unlock() {
        tracing::debug!("Failed to unlock {}: {err}", path.display());
    }
}

fn release_and_remove_sidecar(os_file: File, os_path: &Path, label: &str) {
    #[cfg(unix)]
    {
        if same_inode(&os_file, os_path) {
            remove_file_logged(os_path, label);
        }
        unlock_file_logged(&os_file, os_path);
        drop(os_file);
    }
    #[cfg(not(unix))]
    {
        unlock_file_logged(&os_file, os_path);
        drop(os_file);
        remove_file_logged(os_path, label);
    }
}

fn remove_stale_lock(path: &Path) {
    let os_path = os_lock_path(path);
    match OpenOptions::new().read(true).write(true).open(&os_path) {
        Ok(os_file) => {
            if os_file.try_lock().is_ok() {
                remove_file_logged(path, "stale run lock");
                release_and_remove_sidecar(os_file, &os_path, "stale run lock sidecar");
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            remove_file_logged(path, "stale run lock");
        }
        Err(err) => {
            tracing::debug!(
                "Failed to open stale run lock sidecar {}: {err}",
                os_path.display()
            );
        }
    }
}

fn remove_lock_matching_id(path: &Path, lock_id: &str) {
    let os_path = os_lock_path(path);
    match OpenOptions::new().read(true).write(true).open(&os_path) {
        Ok(os_file) => {
            if os_file.try_lock().is_ok() {
                let matches_id = read_lock_info_from_path(path)
                    .is_some_and(|existing| existing.lock_id == lock_id);
                if matches_id {
                    remove_file_logged(path, "run lock");
                    release_and_remove_sidecar(os_file, &os_path, "run lock sidecar");
                } else {
                    unlock_file_logged(&os_file, &os_path);
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if read_lock_info_from_path(path).is_some_and(|existing| existing.lock_id == lock_id) {
                remove_file_logged(path, "run lock");
            }
        }
        Err(err) => {
            tracing::debug!(
                "Failed to open run lock sidecar {} for removal: {err}",
                os_path.display()
            );
        }
    }
}

fn write_lock_info_atomic(path: &Path, info: &RunLockInfo) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(info)
        .map_err(|e| anyhow::anyhow!("failed to serialize run lock: {e}"))?;
    for attempt in 0..LOCK_READ_RETRIES {
        match write_atomic(path, &bytes) {
            Ok(()) => return Ok(()),
            Err(err)
                if cfg!(not(unix))
                    && err.kind() == std::io::ErrorKind::PermissionDenied
                    && attempt + 1 < LOCK_READ_RETRIES =>
            {
                std::thread::sleep(LOCK_READ_RETRY_DELAY);
            }
            Err(err) => return Err(BivvyError::Io(err)),
        }
    }
    Ok(())
}

fn read_lock_info_from_path_with_retry(path: &Path) -> Option<RunLockInfo> {
    for attempt in 0..LOCK_READ_RETRIES {
        if let Some(info) = read_lock_info_from_path(path) {
            return Some(info);
        }
        if attempt + 1 < LOCK_READ_RETRIES {
            std::thread::sleep(LOCK_READ_RETRY_DELAY);
        }
    }
    None
}

fn read_lock_info_from_path(path: &Path) -> Option<RunLockInfo> {
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

pub(super) fn generate_lock_id() -> String {
    let mut buf = [0u8; 8];
    if random_bytes(&mut buf).is_ok() {
        hex::encode(buf)
    } else {
        format!(
            "{:x}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        )
    }
}

#[cfg(unix)]
fn same_inode(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (file.metadata(), fs::metadata(path)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_inode(_file: &File, path: &Path) -> bool {
    path.exists()
}

#[cfg(test)]
mod tests {
    use super::git_tree::run_git_trimmed;
    use super::*;
    use std::process::{Command, Stdio};
    use tempfile::TempDir;

    fn init_git_repo(dir: &Path) {
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "git {:?} failed", args);
        };
        run(&["init", "--initial-branch=main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "commit.gpgsign", "false"]);
        fs::write(dir.join("hello.txt"), "hello\n").unwrap();
        run(&["add", "hello.txt"]);
        run(&["commit", "-m", "Initial commit"]);
    }

    #[test]
    fn lock_lifecycle_creates_and_removes_lock_in_non_git_dir() {
        let temp = TempDir::new().unwrap();
        let expected_path = temp.path().join(".bivvy").join("run.lock");
        assert_eq!(run_lock_path(temp.path()), expected_path);
        assert!(inspect_active_run(temp.path()).unwrap().is_none());

        {
            let guard = RunLockGuard::acquire(temp.path(), "commit-check", "test", None).unwrap();
            assert!(expected_path.exists());
            assert_eq!(guard.info().pid, std::process::id());
            assert_eq!(guard.info().workflow, "commit-check");
            assert_eq!(guard.info().step, "test");
            assert!(guard.info().tree.is_none());

            let active = inspect_active_run(temp.path()).unwrap().unwrap();
            assert_eq!(active.pid, std::process::id());
            assert_eq!(active.workflow, "commit-check");
            assert_eq!(active.step, "test");
            assert_eq!(active.lock_id, guard.lock_id());
        }

        assert!(!expected_path.exists());
        assert!(inspect_active_run(temp.path()).unwrap().is_none());
    }

    #[test]
    fn lock_in_git_repo_records_tree_and_keeps_working_tree_clean() {
        let temp = TempDir::new().unwrap();
        init_git_repo(temp.path());

        let expected_tree = run_git_trimmed(temp.path(), &["write-tree"]).unwrap();
        let lock_file = run_lock_path(temp.path());
        assert!(lock_file.starts_with(temp.path().join(".git")));

        {
            let guard = RunLockGuard::acquire(temp.path(), "gate", "cargo-test", None).unwrap();
            assert_eq!(guard.info().tree.as_deref(), Some(expected_tree.as_str()));
            assert!(lock_file.exists());

            let status = run_git_trimmed(temp.path(), &["status", "--porcelain"]);
            assert!(
                status.is_none(),
                "working tree should stay clean while locked"
            );
        }

        assert!(!lock_file.exists());
    }

    #[test]
    fn concurrent_acquire_returns_run_locked_error() {
        let temp = TempDir::new().unwrap();
        let _guard =
            RunLockGuard::acquire(temp.path(), "commit-check", "test-suite", None).unwrap();

        let err = RunLockGuard::acquire(temp.path(), "commit-check", "lint", None)
            .err()
            .expect("second acquire should fail");
        match err {
            BivvyError::RunLocked {
                step,
                workflow,
                pid,
            } => {
                assert_eq!(step, "test-suite");
                assert_eq!(workflow, "commit-check");
                assert_eq!(pid, std::process::id());
            }
            other => panic!("expected RunLocked, got {other:?}"),
        }
    }

    #[test]
    fn stale_lock_with_dropped_os_lock_is_ignored_and_replaced() {
        let temp = TempDir::new().unwrap();
        let path = run_lock_path(temp.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        let stale = RunLockInfo {
            pid: std::process::id(),
            workflow: "commit-check".to_string(),
            step: "crashed".to_string(),
            tree: Some("abc123".to_string()),
            started_at: Utc::now(),
            worktree: temp.path().to_path_buf(),
            child_pid: None,
            child_pgid: None,
            log_path: None,
            lock_id: "stale001".to_string(),
            tearing_down: false,
        };
        fs::write(&path, serde_json::to_vec_pretty(&stale).unwrap()).unwrap();

        assert!(inspect_active_run(temp.path()).unwrap().is_none());

        let guard = RunLockGuard::acquire(temp.path(), "commit-check", "fresh", None).unwrap();
        assert_eq!(guard.info().step, "fresh");
        assert_ne!(guard.lock_id(), "stale001");
    }

    #[test]
    fn forged_lock_without_os_lock_is_ignored_even_for_live_pid() {
        let temp = TempDir::new().unwrap();
        let path = run_lock_path(temp.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        let forged = RunLockInfo {
            pid: std::process::id(),
            workflow: "commit-check".to_string(),
            step: "forged".to_string(),
            tree: None,
            started_at: Utc::now(),
            worktree: temp.path().to_path_buf(),
            child_pid: Some(std::process::id()),
            child_pgid: None,
            log_path: None,
            lock_id: "forged001".to_string(),
            tearing_down: false,
        };
        fs::write(&path, serde_json::to_vec_pretty(&forged).unwrap()).unwrap();

        assert!(inspect_active_run(temp.path()).unwrap().is_none());
        let outcome = cancel_active_run(temp.path(), None, None).unwrap();
        assert_eq!(outcome, CancelOutcome::NoActiveRun);
        assert!(!path.exists());
    }

    #[test]
    fn cancel_when_no_run_active_returns_no_active_run() {
        let temp = TempDir::new().unwrap();
        let outcome = cancel_active_run(temp.path(), Some("commit-check"), None).unwrap();
        assert_eq!(outcome, CancelOutcome::NoActiveRun);
    }

    #[test]
    fn cancel_with_mismatched_workflow_or_step_does_not_cancel() {
        let temp = TempDir::new().unwrap();
        let _guard = RunLockGuard::acquire(temp.path(), "commit-check", "test", None).unwrap();

        let wf_outcome = cancel_active_run(temp.path(), Some("other"), None).unwrap();
        assert!(matches!(wf_outcome, CancelOutcome::WorkflowMismatch { .. }));

        let step_outcome =
            cancel_active_run(temp.path(), Some("commit-check"), Some("lint")).unwrap();
        assert!(matches!(step_outcome, CancelOutcome::StepMismatch { .. }));
        assert!(inspect_active_run(temp.path()).unwrap().is_some());
    }

    #[test]
    fn register_child_updates_lock_file_on_disk() {
        let temp = TempDir::new().unwrap();
        let mut guard = RunLockGuard::acquire(temp.path(), "commit-check", "test", None).unwrap();
        guard.register_child(4242, Some(4242)).unwrap();

        let active = inspect_active_run(temp.path()).unwrap().unwrap();
        assert_eq!(active.child_pid, Some(4242));
        assert_eq!(active.child_pgid, Some(4242));
        guard.clear_child();
        let cleared = inspect_active_run(temp.path()).unwrap().unwrap();
        assert!(cleared.child_pid.is_none());
        assert!(cleared.child_pgid.is_none());
    }

    #[test]
    fn metadata_file_is_readable_separately_from_os_lock_and_both_are_cleaned_up() {
        let temp = TempDir::new().unwrap();
        let meta_path = run_lock_path(temp.path());
        let sidecar_path = os_lock_path(&meta_path);

        {
            let guard = RunLockGuard::acquire(temp.path(), "commit-check", "test", None).unwrap();
            assert!(meta_path.exists());
            assert!(sidecar_path.exists());

            let raw = fs::read_to_string(&meta_path).unwrap();
            let parsed: RunLockInfo = serde_json::from_str(&raw).unwrap();
            assert_eq!(parsed.lock_id, guard.lock_id());
            assert_eq!(parsed.step, "test");
            assert_eq!(parsed.workflow, "commit-check");

            let sidecar = File::open(&sidecar_path).unwrap();
            assert!(matches!(
                sidecar.try_lock_shared(),
                Err(TryLockError::WouldBlock)
            ));
        }

        assert!(!meta_path.exists());
        assert!(!sidecar_path.exists());
    }

    #[test]
    fn stale_lock_with_unlocked_sidecar_is_ignored_and_cleaned_up() {
        let temp = TempDir::new().unwrap();
        let meta_path = run_lock_path(temp.path());
        let sidecar_path = os_lock_path(&meta_path);
        fs::create_dir_all(meta_path.parent().unwrap()).unwrap();

        let stale = RunLockInfo {
            pid: std::process::id(),
            workflow: "commit-check".to_string(),
            step: "crashed".to_string(),
            tree: None,
            started_at: Utc::now(),
            worktree: temp.path().to_path_buf(),
            child_pid: None,
            child_pgid: None,
            log_path: None,
            lock_id: "crashed-sidecar".to_string(),
            tearing_down: false,
        };
        fs::write(&meta_path, serde_json::to_vec_pretty(&stale).unwrap()).unwrap();
        fs::write(&sidecar_path, b"").unwrap();

        assert!(inspect_active_run(temp.path()).unwrap().is_none());

        let outcome = cancel_active_run(temp.path(), None, None).unwrap();
        assert_eq!(outcome, CancelOutcome::NoActiveRun);
        assert!(!meta_path.exists());
        assert!(!sidecar_path.exists());
    }

    #[test]
    fn run_lock_info_tearing_down_defaults_false_and_omits_when_false() {
        let raw_without_field = serde_json::json!({
            "pid": 1234,
            "workflow": "commit-check",
            "step": "test",
            "tree": null,
            "started_at": Utc::now(),
            "worktree": "/tmp/demo",
            "lock_id": "legacy01"
        });
        let parsed: RunLockInfo = serde_json::from_value(raw_without_field).unwrap();
        assert!(!parsed.tearing_down);

        let serialized_false = serde_json::to_string(&parsed).unwrap();
        assert!(!serialized_false.contains("tearing_down"));

        let mut tearing = parsed;
        tearing.tearing_down = true;
        let serialized_true = serde_json::to_string(&tearing).unwrap();
        assert!(serialized_true.contains("\"tearing_down\":true"));
    }

    #[test]
    fn enter_teardown_and_teardown_child_update_lock_file_on_disk() {
        let temp = TempDir::new().unwrap();
        let mut guard = RunLockGuard::acquire(temp.path(), "commit-check", "test", None).unwrap();
        guard.register_child(4242, Some(4242)).unwrap();

        guard.enter_teardown().unwrap();
        let entered = inspect_active_run(temp.path()).unwrap().unwrap();
        assert!(entered.tearing_down);
        assert!(entered.child_pid.is_none());
        assert!(entered.child_pgid.is_none());

        guard.register_teardown_child(5353, Some(5353)).unwrap();
        let running = inspect_active_run(temp.path()).unwrap().unwrap();
        assert!(running.tearing_down);
        assert_eq!(running.child_pid, Some(5353));
        assert_eq!(running.child_pgid, Some(5353));

        guard.clear_teardown_child();
        let cleared = inspect_active_run(temp.path()).unwrap().unwrap();
        assert!(cleared.tearing_down);
        assert!(cleared.child_pid.is_none());
        assert!(cleared.child_pgid.is_none());
    }

    #[test]
    fn teardown_stop_marker_sets_is_teardown_cancelled_and_acknowledge_removes_both_markers() {
        let temp = TempDir::new().unwrap();
        let guard = RunLockGuard::acquire(temp.path(), "commit-check", "test", None).unwrap();
        let lock_path = guard.path().to_path_buf();
        let lock_id = guard.lock_id().to_string();
        let cancel_marker = cancel_marker_path(&lock_path, &lock_id);
        let teardown_marker = teardown_stop_marker_path(&lock_path, &lock_id);

        assert!(!guard.is_cancelled());
        assert!(!guard.is_teardown_cancelled());

        fs::write(&cancel_marker, "{}").unwrap();
        assert!(guard.is_cancelled());
        assert!(!guard.is_teardown_cancelled());

        fs::write(&teardown_marker, "{}").unwrap();
        assert!(guard.is_teardown_cancelled());

        acknowledge_cancellation(temp.path(), &lock_id);
        assert!(!cancel_marker.exists());
        assert!(!teardown_marker.exists());
        assert!(!guard.is_cancelled());
        assert!(!guard.is_teardown_cancelled());
    }

    #[cfg(unix)]
    #[test]
    fn wait_for_cancel_response_and_wait_for_teardown_completion_honor_tearing_down() {
        let temp = TempDir::new().unwrap();
        let lock_path = run_lock_path(temp.path());
        fs::create_dir_all(lock_path.parent().unwrap()).unwrap();

        let mut helper = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 10"])
            .spawn()
            .unwrap();
        let helper_pid = helper.id();

        let mut info = RunLockInfo {
            pid: helper_pid,
            workflow: "commit-check".to_string(),
            step: "test".to_string(),
            tree: None,
            started_at: Utc::now(),
            worktree: temp.path().to_path_buf(),
            child_pid: None,
            child_pgid: None,
            log_path: None,
            lock_id: "teardown01".to_string(),
            tearing_down: true,
        };
        write_lock_info_atomic(&lock_path, &info).unwrap();

        let mut latest_allow = info.clone();
        latest_allow.tearing_down = false;
        let state_allow = wait_for_cancel_response(
            &lock_path,
            &mut latest_allow,
            Duration::from_millis(80),
            true,
        );
        assert_eq!(state_allow, CancelWaitState::TearingDown);
        assert!(latest_allow.tearing_down);

        let mut latest_disallow = info.clone();
        let state_disallow = wait_for_cancel_response(
            &lock_path,
            &mut latest_disallow,
            Duration::from_millis(40),
            false,
        );
        assert_eq!(state_disallow, CancelWaitState::StillLocked);

        let lock_path_for_thread = lock_path.clone();
        let mut updated = info.clone();
        updated.tearing_down = false;
        let updater = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            write_lock_info_atomic(&lock_path_for_thread, &updated).unwrap();
        });
        wait_for_teardown_completion(&lock_path, &info);
        updater.join().unwrap();

        info.tearing_down = true;
        write_lock_info_atomic(&lock_path, &info).unwrap();
        let lock_path_for_id_change = lock_path.clone();
        let mut replaced = info.clone();
        replaced.lock_id = "other-lock".to_string();
        let id_updater = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            write_lock_info_atomic(&lock_path_for_id_change, &replaced).unwrap();
        });
        wait_for_teardown_completion(&lock_path, &info);
        id_updater.join().unwrap();

        let _ = helper.kill();
        let _ = helper.wait();
    }
}
