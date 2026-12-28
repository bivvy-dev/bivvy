//! Tells which baselines were saved in the project folder that is there now.

use chrono::{DateTime, Utc};

use crate::state::{ProjectId, WorktreeInstance};

use super::{
    BaselineEntry, SnapshotData, FIRST_RUN_BASELINE, LAST_RUN_BASELINE, UNFINISHED_RUN_BASELINE,
};

/// The project folder whose runs the baselines describe, or none when every baseline counts.
///
/// A folder that was removed and created again has not run anything, so the baselines of
/// its earlier runs do not count. A named snapshot was captured by the user and always counts.
#[derive(Debug, Clone, Default)]
pub(super) struct BaselineFolder(Option<WorktreeInstance>);

impl BaselineFolder {
    pub(super) fn of_project(project_id: &ProjectId) -> Self {
        let folder = WorktreeInstance::identify(project_id.path())
            .inspect_err(|error| tracing::warn!("Could not identify the project folder: {error}"));
        Self(folder.ok())
    }

    /// Return the folder to save with the baseline called `name`.
    pub(super) fn to_save_with(&self, name: &str) -> Option<String> {
        let folder = self.0.as_ref().filter(|_| describes_a_run(name))?;
        Some(folder.id().to_string())
    }

    /// Remove what runs in an earlier folder at the same path left behind.
    pub(super) fn forget_earlier_folders(&self, data: &mut SnapshotData) {
        data.baselines
            .retain(|name, baseline| !describes_a_run(name) || self.saved(baseline));
    }

    fn saved(&self, baseline: &BaselineEntry) -> bool {
        let Some(folder) = &self.0 else {
            return true;
        };
        match &baseline.worktree_instance {
            Some(saved_in) => saved_in == folder.id(),
            None => baseline
                .captured_at
                .parse::<DateTime<Utc>>()
                .is_ok_and(|captured_at| folder.existed_at(captured_at.into())),
        }
    }
}

fn describes_a_run(name: &str) -> bool {
    [
        LAST_RUN_BASELINE,
        UNFINISHED_RUN_BASELINE,
        FIRST_RUN_BASELINE,
    ]
    .contains(&name)
}
