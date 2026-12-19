//! Integration test crate for bivvy CLI workflows.

#[path = "../support/mod.rs"]
mod support;

mod after_always_test;
mod parallel_test;
mod remote_shared_test;
mod run_gaps_test;
mod run_json_test;
mod run_lock_test;
mod run_slots_test;
mod status_gaps_test;
mod step_gate_test;
mod timeout_test;
mod tree_results_test;
