//! State management for execution history and preferences.
//!
//! This module provides persistent state storage for Bivvy projects,
//! tracking execution history, step states, and user preferences.

pub mod declared_inputs;
pub mod git_tree;
pub mod history;
pub mod index;
pub mod preferences;
pub mod project;
pub mod recorder;
pub mod satisfaction;
pub mod store;
pub mod tree_results;

pub use declared_inputs::DeclaredKeyInputs;
pub use history::{RunHistoryBuilder, RunRecord, RunStatus};
pub use index::{ProjectEntry, ProjectIndex};
pub use preferences::Preferences;
pub use project::{ProjectId, StorageScope};
pub use recorder::StateRecorder;
pub use satisfaction::{
    PresenceKind, SatisfactionCache, SatisfactionEvidence, SatisfactionRecord, SatisfactionSource,
};
pub use store::{BaselineMigration, StateStore, StatusSummary, StepState, StepStatus};
pub use tree_results::{
    compute_step_result_key, current_platform, BaselineRecord, KeyComputeInputs, StepResultKey,
    StepScopeData, TreeEvaluation, TreeResultEntry, TreeResultStore, TreeStepOutcome,
};
