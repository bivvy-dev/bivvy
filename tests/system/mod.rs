//! PTY-based system tests for bivvy CLI commands.

#[allow(dead_code)]
pub mod helpers;

mod system_add_tests;
mod system_cache_tests;
mod system_change_detection_tests;
mod system_command_tests;
mod system_completions_tests;
mod system_config_features;
mod system_config_tests;
mod system_feedback_tests;
mod system_global_tests;
mod system_history_tests;
mod system_included_workflow_tests;
mod system_init_tests;
mod system_last_tests;
mod system_lint_tests;
mod system_list_tests;
mod system_prerequisites_tests;
mod system_requires_passed_tests;
mod system_rerun_policy_tests;
mod system_run_flags;
mod system_run_realistic;
mod system_run_tests;
mod system_secret_recovery_tests;
mod system_snapshot_tests;
mod system_status_tests;
mod system_templates_tests;
mod system_update_tests;
