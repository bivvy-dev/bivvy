//! Integration test crate for bivvy CLI workflows.

#[path = "../support/mod.rs"]
mod support;
#[cfg(unix)]
#[path = "../system/mod.rs"]
mod system;

mod after_always_test;
mod cache_test;
mod cli_test;
mod completions_test;
mod config_api_test;
mod config_cmd_test;
mod detection_test;
mod feedback_test;
mod history_test;
mod init_gaps_test;
mod last_test;
mod lib_test;
mod lint_gaps_test;
mod list_gaps_test;
mod output_test;
mod parallel_test;
mod registry_api_test;
mod remote_address_parity_test;
mod remote_redirect_test;
mod remote_shared_test;
mod remote_source_validation_test;
mod remote_trust_prompt_test;
mod remote_trust_test;
mod run_gaps_test;
mod run_json_test;
mod run_lock_test;
mod run_slots_test;
mod schema_sync_test;
mod status_gaps_test;
mod step_gate_test;
mod step_result_key_test;
mod steps_api_test;
mod templates_cmd_test;
mod timeout_test;
mod tree_results_test;
mod update_test;
