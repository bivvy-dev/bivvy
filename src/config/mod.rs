//! Configuration loading, parsing, and validation for Bivvy.
//!
//! This module handles all aspects of configuration:
//! - Schema definitions in [`schema`]
//! - File discovery and loading in [`loader`]
//! - Deep merging in [`merger`]
//! - Validation in [`validator`]
//! - Variable interpolation in [`interpolation`]
//! - Environment variable handling in [`environment`]
//!
//! # Example
//!
//! ```
//! use bivvy::config::{load_merged_config, validate};
//! use tempfile::TempDir;
//! use std::fs;
//!
//! let temp = TempDir::new().unwrap();
//! let bivvy_dir = temp.path().join(".bivvy");
//! fs::create_dir_all(&bivvy_dir).unwrap();
//! fs::write(bivvy_dir.join("config.yml"), "app_name: test").unwrap();
//!
//! let config = load_merged_config(temp.path()).unwrap();
//! validate(&config).unwrap();
//! assert_eq!(config.app_name, Some("test".to_string()));
//! ```
//!
//! # Configuration File Locations
//!
//! Bivvy discovers and merges configuration in this order:
//! 1. Remote base configs (from `extends:`)
//! 2. User global config (`~/.bivvy/config.yml`)
//! 3. Project config (`.bivvy/config.yml`)
//! 4. Split-file steps (`.bivvy/steps/*.yml`)
//! 5. Split-file workflows (`.bivvy/workflows/*.yml`)
//! 6. Local overrides (`.bivvy/config.local.yml`)

pub mod address_refusal;
pub mod connect_guard;
pub mod discovery;
pub mod entry_origin;
pub mod env_file;
pub mod env_layer;
pub mod environment;
pub mod extends;
pub mod interpolation;
pub mod loader;
pub mod merger;
pub mod redirect_guard;
pub mod remote;
pub mod remote_sources;
pub mod remote_trust;
pub mod run_slots;
pub mod schema;
pub mod scripts;
pub mod state;
pub mod step_result_key;
pub mod trust;
pub mod validator;
pub mod vars;
pub mod workflow_resolver;

pub use run_slots::{
    parse_wait_timeout, ByteSize, DiskFloorConfig, LoadLimitConfig, ResourceLimitAction,
    RunSlotsSettings, SlotWeight, SlotWeightKeyword,
};
pub use schema::{
    AuthConfig, AuthType, BehaviorConfig, BivvyConfig, CustomRequirement, CustomRequirementCheck,
    EnvVarSettings, EnvironmentProfileSettings, EnvironmentScopingConfig, EnvironmentVarsConfig,
    ExecutionConfig, ExecutionSettings, ExtendsConfig, HookConfig, OutputMode, PromptConfig,
    PromptType, ScriptConfig, SecretConfig, Settings, StepConfig, StepEnvironmentOverride,
    StepOutputConfig, StepOutputSettings, StepOverride, TemplateSource, TimeoutValue,
    VarDefinition, WorkflowConfig, WorkflowFile, WorkflowInclude, WorkflowSettings,
    WorkflowStepEntry,
};
pub use state::{
    collect_requires_passed_validation_errors, collect_state_validation_errors,
    has_configured_input_files, has_configured_requires_passed,
    has_configured_reuse_recorded_result, validate_input_pattern, RequiresPassedConfig,
    RequiresPassedSpec, ResolvedRequiresPassed, ResultKeyConfig, StateMode, StateSettings,
    StateValidationIssue, DEFAULT_MAX_TREE_ENTRIES,
};
pub use step_result_key::{
    collect_result_key_validation_errors, has_configured_result_key, StepResultKeyConfig,
};

pub use workflow_resolver::{
    any_workflow_has_includes, build_workflow_tree, collect_reachable_step_names,
    find_workflow_cycles, resolve_step_list, resolve_workflow, ResolvedWorkflow,
    ResolvedWorkflowStep, WorkflowTreeItem, WorkflowTreeNode,
};

pub use discovery::{discover_all_workflow_names, Discovery, WorkflowHeader};

pub use crate::checks::{
    BaselineConfig, ChangeKind, Check, CheckOutcome, CheckResult as NewCheckResult, OnChange,
    PresenceKind, SatisfactionCondition, SizeLimit, SnapshotScope, ValidationMode,
};

pub use vars::evaluate_vars;

pub use loader::{
    ensure_global_config, find_project_root, load_config, load_config_file, load_config_value,
    load_for_run, load_for_run_unresolved, load_for_run_with_trust,
    load_for_run_with_trust_and_warnings, load_for_steps_unresolved, load_included_workflow_files,
    load_merged_config, load_merged_config_unresolved, load_merged_config_with_trust,
    load_merged_config_with_trust_and_warnings, load_project_config, load_single_step_file,
    load_single_workflow_file, parse_config, parse_workflow_file_value,
    resolve_extends_with_trust_and_warnings, ConfigPaths,
};

pub use merger::{deep_merge, merge_configs};

pub use validator::{validate, validate_config, ValidationError};

pub use interpolation::{
    extract_variables, has_interpolation, parse_interpolation, resolve_string,
    resolve_string_with_default, InterpolationContext, Segment,
};

pub use environment::{
    is_secret, load_env_file, load_env_file_optional, load_system_env, merge_env, SECRET_PATTERNS,
};

pub use remote::{
    default_scripts_cache_dir, is_github_contents_api_url, resolve_auth, resolve_auth_config,
    sanitize_secret, AuthHeader, FetchResult, FetchStatus, RemoteFetcher,
};

pub use address_refusal::AddressRefusal;
pub use connect_guard::ConnectRefusal;
pub use redirect_guard::RedirectRefusal;
pub use remote_sources::{collect_remote_source_issues, RemoteSourceIssue, RemoteSourceProblem};
pub use scripts::{validate_script_key, MaterializedScripts, ScriptResolver};

pub use extends::{validate_extends, ExtendsResolver};

pub use remote_trust::{RemoteTrust, RemoteUrlKind, TrustSession};
pub use trust::{TrustPolicy, TrustStore};

pub use env_layer::{
    build_yaml_env_stack, build_yaml_env_stack_for_chain, EnvLayer, EnvLayerStack,
};

pub use env_file::EnvFileParser;

#[cfg(test)]
mod tests {
    #[test]
    fn serde_yaml_parses_basic_yaml() {
        let yaml = "name: test\nvalue: 42";
        let parsed: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(parsed["name"], "test");
        assert_eq!(parsed["value"], 42);
    }

    #[test]
    fn serde_yaml_handles_nested_structures() {
        let yaml = r#"
          settings:
            output: verbose
            logging: true
          steps:
            - name: first
            - name: second
        "#;
        let parsed: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(parsed["settings"]["output"], "verbose");
        assert_eq!(parsed["steps"][0]["name"], "first");
    }
}
