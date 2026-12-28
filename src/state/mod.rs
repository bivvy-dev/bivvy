//! State management for execution history and preferences.
//!
//! This module provides persistent state storage for Bivvy projects,
//! tracking execution history, step states, and user preferences.

pub mod changed_files;
pub mod declared_inputs;
pub mod fingerprint;
pub mod git_tree;
mod hashing;
pub mod history;
pub mod index;
pub mod input_content;
pub mod key_inputs;
pub mod preferences;
pub mod project;
pub mod project_scans;
pub mod recorder;
pub mod satisfaction;
pub mod step_results;
pub mod store;
pub mod worktree_instance;

pub use changed_files::ChangedFiles;
pub use declared_inputs::DeclaredKeyInputs;
pub use fingerprint::{Fingerprint, FingerprintOutcome, FingerprintRequest, ToolPresence};
pub use history::{RunHistoryBuilder, RunRecord, RunStatus};
pub use index::{ProjectEntry, ProjectIndex};
pub use key_inputs::{current_platform, KeyComputeInputs};
pub use preferences::Preferences;
pub use project::{ProjectId, StorageScope};
pub use project_scans::{ProjectScans, RunningStep};
pub use recorder::StateRecorder;
pub use satisfaction::{
    PresenceKind, SatisfactionCache, SatisfactionEvidence, SatisfactionRecord, SatisfactionSource,
};
pub use step_results::{
    FinishedRun, LastRun, LastRunOutcome, RunEnding, StartedRun, StepOutcome, StepRecord,
    StepResultStore,
};
pub use store::{BaselineMigration, StateStore, StatusSummary, StepState, StepStatus};
pub use worktree_instance::WorktreeInstance;
