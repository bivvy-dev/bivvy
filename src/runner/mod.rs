//! Step execution orchestration.

pub mod decision;
pub mod dependency;
pub mod diagnostic;
pub mod display;
pub mod engine;
mod execution;
pub mod json_report;
mod orchestrate;
mod parallel;
mod parallel_ui;
pub mod patterns;
pub mod plan;
pub mod recovery;
pub mod rerun_window;
pub mod run_lock;
pub mod run_slots;
pub mod satisfaction;
mod scheduler;
mod step_manager;
pub mod telemetry;
pub mod tree_cache;
pub mod workflow;

pub use dependency::{DependencyGraph, DependencyGraphBuilder, SkipBehavior};
pub use plan::{build_execution_plan, ExecutionPlan};
pub use rerun_window::RerunWindow;
pub use run_lock::{
    acknowledge_cancellation, cancel_active_run, capture_starting_tree, inspect_active_run,
    run_lock_path, CancelOutcome, RunLockGuard, RunLockInfo,
};
pub use run_slots::{
    acquire_for_step, default_slots_dir, free_disk_bytes, inspect_active_slots,
    system_load_average, RunSlotsPolicy, SlotAcquireOutcome, SlotGuard, SlotHolderInfo,
    SlotRequest, SlotWaitEvent, SlotWaitStatus, WaitReason, WaitStatusCallback,
};
pub use workflow::{
    RunChannels, RunContext, RunInputs, RunOptions, RunProgress, WorkflowResult, WorkflowRunner,
};
