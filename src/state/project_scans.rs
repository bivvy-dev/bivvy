//! Shares what fingerprints read from the project while nothing can change it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use super::fingerprint::{compute_fingerprint_from, FingerprintOutcome, FingerprintRequest};
use super::input_content::{ProjectScan, ScanEnvironment};

/// Computes the fingerprints of one run, reading the project again only when a
/// file may have changed since it was last read.
///
/// Nothing is shared while a step runs. Whoever runs a command or waits for the
/// user has to call [`files_may_have_changed`](Self::files_may_have_changed).
///
/// ```
/// use bivvy::state::ProjectScans;
///
/// let scans = ProjectScans::new(std::path::Path::new("."));
/// let period = scans.quiet_period();
/// assert_eq!(scans.quiet_period(), period);
///
/// let running = scans.start_step();
/// assert_eq!(scans.quiet_period(), None);
/// drop(running);
/// assert_ne!(scans.quiet_period(), period);
/// ```
pub struct ProjectScans {
    project_root: PathBuf,
    environment: OnceLock<ScanEnvironment>,
    activity: Mutex<Activity>,
}

#[derive(Default)]
struct Activity {
    period: u64,
    running_steps: usize,
    shared: Option<Arc<ProjectScan>>,
}

impl Activity {
    fn start_period(&mut self, shared: Option<Arc<ProjectScan>>) {
        self.period += 1;
        self.shared = shared;
    }
}

impl ProjectScans {
    /// Start without having read anything in `project_root`.
    pub fn new(project_root: &Path) -> Arc<Self> {
        Arc::new(Self {
            project_root: project_root.to_path_buf(),
            environment: OnceLock::new(),
            activity: Mutex::default(),
        })
    }

    fn activity(&self) -> MutexGuard<'_, Activity> {
        self.activity.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Note that something other than a step may have changed files.
    pub fn files_may_have_changed(&self) {
        self.activity().start_period(None);
    }

    /// Identify the current period in which nothing changed files, or return
    /// `None` while a step runs.
    pub fn quiet_period(&self) -> Option<u64> {
        let activity = self.activity();
        (activity.running_steps == 0).then_some(activity.period)
    }

    /// Compute a fingerprint from the files as they are now.
    pub fn fingerprint(&self, request: &FingerprintRequest<'_>) -> FingerprintOutcome {
        if request.runs_commands() {
            let outcome = self.read_again(request).0;
            self.files_may_have_changed();
            return outcome;
        }
        let (period, shared) = {
            let activity = self.activity();
            let is_quiet = activity.running_steps == 0;
            (is_quiet.then_some(activity.period), activity.shared.clone())
        };
        if let Some(scan) = shared {
            return compute_fingerprint_from(request, &scan);
        }
        let (outcome, scan) = self.read_again(request);
        let mut activity = self.activity();
        if period == Some(activity.period) {
            activity.shared = scan;
        }
        outcome
    }

    /// Compute a fingerprint from what was already read, or return `None` when files may
    /// have changed since then.
    pub fn shared_fingerprint(
        &self,
        request: &FingerprintRequest<'_>,
    ) -> Option<FingerprintOutcome> {
        if request.runs_commands() {
            return None;
        }
        let shared = self.activity().shared.clone()?;
        Some(compute_fingerprint_from(request, &shared))
    }

    /// Note that a step starts. Files count as changing until the returned value is
    /// finished or dropped.
    pub fn start_step(self: &Arc<Self>) -> RunningStep {
        let mut activity = self.activity();
        activity.running_steps += 1;
        activity.start_period(None);
        drop(activity);
        RunningStep {
            scans: Arc::clone(self),
            end_scan: None,
        }
    }

    fn period_with_one_step(&self) -> Option<u64> {
        let activity = self.activity();
        (activity.running_steps == 1).then_some(activity.period)
    }

    fn read_again(
        &self,
        request: &FingerprintRequest<'_>,
    ) -> (FingerprintOutcome, Option<Arc<ProjectScan>>) {
        let environment = self.environment.get_or_init(ScanEnvironment::detect);
        match ProjectScan::open(&self.project_root, environment) {
            Ok(scan) => {
                let outcome = compute_fingerprint_from(request, &scan);
                (outcome, Some(Arc::new(scan)))
            }
            Err(reason) => (FingerprintOutcome::Unknown { reason }, None),
        }
    }
}

/// A step that may be changing files.
pub struct RunningStep {
    scans: Arc<ProjectScans>,
    end_scan: Option<(u64, Arc<ProjectScan>)>,
}

impl RunningStep {
    /// Note that the step ended, and compute its fingerprint by reading every file again.
    ///
    /// What was read is shared with the next fingerprint if no other step ran meanwhile.
    pub fn finish(mut self, request: &FingerprintRequest<'_>) -> FingerprintOutcome {
        let period = self
            .scans
            .period_with_one_step()
            .filter(|_| !request.runs_commands());
        let (outcome, scan) = self.scans.read_again(request);
        self.end_scan = period.zip(scan);
        outcome
    }
}

impl Drop for RunningStep {
    fn drop(&mut self) {
        let mut activity = self.scans.activity();
        activity.running_steps -= 1;
        let still_current = |(period, _): &(u64, _)| *period == activity.period;
        let shared = self.end_scan.take().filter(still_current);
        activity.start_period(shared.map(|(_, scan)| scan));
    }
}

#[cfg(test)]
mod tests;
