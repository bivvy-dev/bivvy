//! Integration test crate for bivvy CLI workflows.

#[path = "../support/mod.rs"]
mod support;
#[cfg(unix)]
#[path = "../system/mod.rs"]
mod system;

mod after_always_test;
mod build_freshness_test;
#[cfg(unix)]
mod builtin_audits_test;
#[cfg(unix)]
mod builtin_build_templates_test;
#[cfg(unix)]
mod builtin_installs_test;
#[cfg(unix)]
mod builtin_migrations_test;
#[cfg(unix)]
mod builtin_preconditions_test;
#[cfg(unix)]
mod builtin_system_packages_test;
#[cfg(unix)]
mod builtin_template_checks_test;
mod builtin_template_configs_test;
#[cfg(unix)]
mod builtin_template_fields_test;
#[cfg(unix)]
mod builtin_tools_test;
#[cfg(unix)]
mod builtin_upgrade_test;
#[cfg(unix)]
mod builtin_version_bumps_test;
mod cache_test;
mod change_check_baselines_test;
mod change_check_project_folder_test;
mod change_check_targets_test;
mod cli_test;
mod completions_test;
mod config_api_test;
mod config_cmd_test;
mod detection_test;
mod feedback_test;
mod history_test;
mod included_workflow_settings_test;
mod init_gaps_test;
#[cfg(unix)]
mod install_commands_test;
#[cfg(unix)]
mod installed_versions_test;
mod last_test;
mod lib_test;
mod lint_gaps_test;
mod list_gaps_test;
mod output_test;
mod parallel_test;
mod prerequisites_test;
mod recreated_folder_test;
mod registry_api_test;
mod remote_address_parity_test;
mod remote_redirect_test;
mod remote_shared_test;
mod remote_source_validation_test;
mod remote_trust_prompt_test;
mod remote_trust_test;
mod requires_passed;
mod rerun_policy_test;
mod result_reuse_test;
mod reuse_project;
mod run_gaps_test;
mod run_json_test;
mod run_lock_test;
mod run_reason_test;
mod run_slots_test;
mod satisfaction_conditions_test;
mod schema_sync_test;
mod secret_values_test;
mod shared_scan_test;
#[cfg(unix)]
mod stand_in_managers;
#[cfg(unix)]
mod stand_in_tools;
mod status_gaps_test;
mod step_gate_test;
mod step_result_key_test;
mod steps_api_test;
#[cfg(unix)]
mod template_project;
mod templates_cmd_test;
mod timeout_test;
mod tree_results_test;
mod update_test;
