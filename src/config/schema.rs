//! Configuration schema definitions for Bivvy.
//!
//! This module contains all the struct definitions that map to
//! the YAML configuration file format.

use crate::checks::{Check, SatisfactionCondition};
use crate::config::connect_guard::UrlSource;
use crate::config::run_slots::{RunSlotsSettings, SlotWeight};
use crate::config::state::StateSettings;
use crate::config::step_result_key::StepResultKeyConfig;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

/// Configurable timeout or watchdog duration in YAML.
///
/// Accepts either whole seconds (e.g., `60`, or `0` to disable) or a
/// human-readable duration string with a unit suffix (`"500ms"`, `"30s"`,
/// `"5m"`, `"1h"`, `"1d"`, or `"0"` / `"none"` / `"off"` to disable).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum TimeoutValue {
    /// Duration in whole seconds (`0` disables the limit).
    Seconds(u64),
    /// Human-readable duration string (e.g., `"30s"`, `"5m"`, `"1h"`, `"500ms"`, `"none"`).
    Duration(String),
}

impl TimeoutValue {
    /// Parse this value into an optional [`Duration`].
    ///
    /// Returns `Ok(None)` when the value explicitly disables the limit
    /// (`0`, `"0"`, `"none"`, or `"off"`), `Ok(Some(duration))` for a positive
    /// duration, or `Err(message)` when the string format is invalid.
    pub fn parse_duration(&self) -> std::result::Result<Option<Duration>, String> {
        match self {
            Self::Seconds(0) => Ok(None),
            Self::Seconds(secs) => Ok(Some(Duration::from_secs(*secs))),
            Self::Duration(raw) => parse_timeout_str(raw),
        }
    }

    /// Format a [`Duration`] concisely for human-readable timeout messages.
    pub fn format_duration(duration: Duration) -> String {
        let total_millis = duration.as_millis();
        if total_millis == 0 {
            return "0s".to_string();
        }
        if total_millis < 1000 || !total_millis.is_multiple_of(1000) {
            return format!("{total_millis}ms");
        }
        let secs = duration.as_secs();
        if secs.is_multiple_of(86_400) {
            format!("{}d", secs / 86_400)
        } else if secs.is_multiple_of(3_600) {
            format!("{}h", secs / 3_600)
        } else if secs.is_multiple_of(60) {
            format!("{}m", secs / 60)
        } else if secs > 60 {
            format!("{}m {}s", secs / 60, secs % 60)
        } else {
            format!("{secs}s")
        }
    }
}

impl fmt::Display for TimeoutValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Seconds(secs) => write!(f, "{secs}s"),
            Self::Duration(raw) => f.write_str(raw),
        }
    }
}

fn parse_timeout_str(raw: &str) -> std::result::Result<Option<Duration>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(
            "empty timeout string: expected a duration like '30s', '5m', '1h', '500ms', or '0'/'none'"
                .to_string(),
        );
    }

    if matches!(trimmed.to_ascii_lowercase().as_str(), "0" | "none" | "off") {
        return Ok(None);
    }

    if let Some(num_str) = trimmed.strip_suffix("ms") {
        let millis = parse_timeout_number(num_str, raw)?;
        return Ok((millis > 0).then(|| Duration::from_millis(millis)));
    }

    let suffix_char = trimmed.chars().next_back().ok_or_else(|| {
        format!(
            "invalid timeout '{raw}': expected a number followed by ms/s/m/h/d (e.g., '30s', '5m', '1h') or '0'/'none'"
        )
    })?;
    let suffix_len = suffix_char.len_utf8();
    let num_str = &trimmed[..trimmed.len() - suffix_len];
    let suffix = &trimmed[trimmed.len() - suffix_len..];

    let multiplier = match suffix {
        "s" => 1u64,
        "m" => 60u64,
        "h" => 3_600u64,
        "d" => 86_400u64,
        _ => {
            return Err(format!(
                "invalid timeout '{raw}': expected a number followed by ms/s/m/h/d (e.g., '30s', '5m', '1h') or '0'/'none'"
            ));
        }
    };

    let amount = parse_timeout_number(num_str, raw)?;
    if amount == 0 {
        return Ok(None);
    }

    let secs = amount
        .checked_mul(multiplier)
        .ok_or_else(|| format!("timeout '{raw}' is too large"))?;
    Ok(Some(Duration::from_secs(secs)))
}

fn parse_timeout_number(num_str: &str, raw: &str) -> std::result::Result<u64, String> {
    if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "invalid timeout '{raw}': expected a non-negative integer followed by ms/s/m/h/d (e.g., '30s', '5m', '1h') or '0'/'none'"
        ));
    }
    num_str
        .parse::<u64>()
        .map_err(|_| format!("timeout '{raw}' is too large"))
}

/// Helper for `serde_yaml::Value` fields — accepts any valid YAML/JSON value.
fn any_value_schema(_: &mut schemars::generate::SchemaGenerator) -> schemars::Schema {
    true.into()
}

/// Helper for `HashMap<String, serde_yaml::Value>` — object with any values.
fn any_value_map_schema(_: &mut schemars::generate::SchemaGenerator) -> schemars::Schema {
    let mut map = serde_json::Map::new();
    map.insert(
        "type".to_string(),
        serde_json::Value::String("object".to_string()),
    );
    map.insert(
        "additionalProperties".to_string(),
        serde_json::Value::Bool(true),
    );
    map.into()
}

fn accept_weight_alias(schema: &mut schemars::Schema) {
    let properties = schema
        .get_mut("properties")
        .and_then(serde_json::Value::as_object_mut)
        .expect("schema with a slot_weight field has properties");
    let mut weight = properties
        .get("slot_weight")
        .cloned()
        .expect("schema lists slot_weight");
    weight
        .as_object_mut()
        .expect("slot_weight schema is an object")
        .insert(
            "description".to_string(),
            serde_json::Value::String("Another name for `slot_weight`.".to_string()),
        );
    properties.insert("weight".to_string(), weight);
}

/// Root configuration structure for bivvy.yml
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct BivvyConfig {
    /// Application name (for display purposes)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,

    /// Global settings
    pub settings: Settings,

    /// Remote template sources
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub template_sources: Vec<TemplateSource>,

    /// Step definitions
    #[serde(default)]
    pub steps: HashMap<String, StepConfig>,

    /// Workflow definitions
    #[serde(default)]
    pub workflows: HashMap<String, WorkflowConfig>,

    /// Secrets configuration
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub secrets: HashMap<String, SecretConfig>,

    /// Config inheritance
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extends: Option<Vec<ExtendsConfig>>,

    /// Remote scripts fetched and made available to steps
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub scripts: HashMap<String, ScriptConfig>,

    /// Custom requirement definitions
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub requirements: HashMap<String, CustomRequirement>,

    /// User-defined variables for interpolation.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub vars: HashMap<String, VarDefinition>,
}

/// JSONL event logging settings.
///
/// Controls whether structured event logs are written to `~/.bivvy/logs/`
/// and how long they are retained.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LoggingSettings {
    /// Enable JSONL event logging. When false, no log files are written.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub logging: bool,

    /// Maximum age of log files in days. Files older than this are deleted
    /// during cleanup. Default: 30.
    #[serde(
        default = "default_log_retention_days",
        skip_serializing_if = "is_default_log_retention_days"
    )]
    pub log_retention_days: u32,

    /// Maximum total size of log files in megabytes. When exceeded, oldest
    /// files are deleted first. Default: 500.
    #[serde(
        default = "default_log_retention_mb",
        skip_serializing_if = "is_default_log_retention_mb"
    )]
    pub log_retention_mb: u64,
}

impl Default for LoggingSettings {
    fn default() -> Self {
        Self {
            logging: true,
            log_retention_days: default_log_retention_days(),
            log_retention_mb: default_log_retention_mb(),
        }
    }
}

impl LoggingSettings {
    /// Convert to a [`RetentionPolicy`](crate::logging::RetentionPolicy).
    pub fn to_retention_policy(&self) -> crate::logging::RetentionPolicy {
        crate::logging::RetentionPolicy {
            max_age_days: self.log_retention_days,
            max_size_mb: self.log_retention_mb,
        }
    }
}

fn default_log_retention_days() -> u32 {
    30
}

fn is_default_log_retention_days(v: &u32) -> bool {
    *v == default_log_retention_days()
}

fn default_log_retention_mb() -> u64 {
    500
}

fn is_default_log_retention_mb(v: &u64) -> bool {
    *v == default_log_retention_mb()
}

/// Execution-related settings (parallelism, history, updates).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ExecutionSettings {
    /// Enable parallel execution
    #[serde(default, skip_serializing_if = "is_false")]
    pub parallel: bool,

    /// Maximum concurrent steps
    #[serde(
        default = "default_max_parallel",
        skip_serializing_if = "is_default_max_parallel"
    )]
    pub max_parallel: usize,

    /// History retention count
    #[serde(
        default = "default_history_retention",
        skip_serializing_if = "is_default_history_retention"
    )]
    pub history_retention: usize,

    /// Use the diagnostic funnel pipeline for step failure recovery.
    ///
    /// When true, step failures are analyzed by a multi-stage pipeline that
    /// produces ranked resolution candidates. When false, the legacy pattern
    /// registry is used (single fix per error). Default: true.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub diagnostic_funnel: bool,

    /// Enable automatic background updates.
    ///
    /// When true, bivvy checks for new versions in the background after each
    /// run and automatically installs updates so the next invocation uses the
    /// latest version. Set to false to disable (users can still run `bivvy update`).
    #[serde(default = "default_auto_update")]
    pub auto_update: bool,

    /// Run every step again when its last pass is older than this. Same as
    /// `defaults.rerun_window`, which wins when both are set.
    /// Accepts duration strings: `"4h"`, `"30m"`, `"7d"`, `"0"`/`"never"` (an earlier pass is
    /// never enough), `"forever"`. When not set, a pass does not expire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_rerun_window: Option<String>,
}

impl Default for ExecutionSettings {
    fn default() -> Self {
        Self {
            parallel: false,
            max_parallel: default_max_parallel(),
            history_retention: default_history_retention(),
            diagnostic_funnel: true,
            auto_update: default_auto_update(),
            default_rerun_window: None,
        }
    }
}

/// Environment variable settings (global env, env files, secret patterns).
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EnvVarSettings {
    /// Global environment variables
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,

    /// Global env file to load
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_file: Option<PathBuf>,

    /// Exact names of additional environment variables whose values are masked
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_env: Vec<String>,
}

/// Environment profile settings (named environments, default environment).
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EnvironmentProfileSettings {
    /// Default environment name (used when no --env flag and no auto-detection)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_environment: Option<String>,

    /// Named environment configurations
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub environments: HashMap<String, EnvironmentConfig>,
}

/// Default values for step behavior flags.
///
/// These serve as project-wide (or system-wide) defaults. Step-level settings
/// override these, and workflow `step_overrides` override step-level settings.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DefaultsSettings {
    /// Default output mode: verbose, quiet, silent
    #[serde(default = "default_output")]
    pub output: OutputMode,

    /// Whether steps auto-run when the pipeline determines they need to run.
    /// When false, the user is prompted before each step executes.
    /// Default: true.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub auto_run: bool,

    /// Whether to ask before skipping a step that passed recently. When false, the
    /// step is skipped without asking. Has no effect when `settings.state.mode` is
    /// `tree`. Default: false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub prompt_on_rerun: bool,

    /// Run every step again when its last pass is older than this.
    /// Steps can override this with their own `rerun_window` field.
    /// Accepts duration strings: `"4h"`, `"30m"`, `"7d"`, `"0"`/`"never"` (an earlier pass is
    /// never enough), `"forever"`. When not set, a pass does not expire,
    /// and `prompt_on_rerun` treats the last 4 hours as recent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerun_window: Option<String>,

    /// Default wall-clock timeout for all steps.
    /// Accepts whole seconds (e.g., `600`) or duration strings (e.g., `"10m"`, `"30s"`, `"0"`/`"none"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<TimeoutValue>,

    /// Default no-output watchdog limit for all steps.
    /// Stops a step if it produces no stdout or stderr output for this duration.
    /// Accepts whole seconds (e.g., `300`) or duration strings (e.g., `"5m"`, `"30s"`, `"0"`/`"none"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_output_timeout: Option<TimeoutValue>,

    /// Whether `after` hooks run regardless of step outcome (passed, failed,
    /// stopped by a failed `before` hook, or interrupted/cancelled).
    /// Steps and workflows can override this default. Default: false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub after_always: bool,

    /// Default run-slot weight for steps when `settings.run_slots.budget` is configured.
    /// Accepts a non-negative integer (`0` skips slot acquisition) or `"all"` / `"full"`.
    /// Default: `1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_weight: Option<SlotWeight>,

    /// Whether steps that already passed with the same inputs are skipped.
    /// Default: `true`. Only `false` changes anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reuse_recorded_result: Option<bool>,
}

impl Default for DefaultsSettings {
    fn default() -> Self {
        Self {
            output: default_output(),
            auto_run: true,
            prompt_on_rerun: false,
            rerun_window: None,
            timeout: None,
            no_output_timeout: None,
            after_always: false,
            slot_weight: None,
            reuse_recorded_result: None,
        }
    }
}

impl DefaultsSettings {
    fn is_default(&self) -> bool {
        matches!(self.output, OutputMode::Verbose)
            && self.auto_run
            && !self.prompt_on_rerun
            && self.rerun_window.is_none()
            && self.timeout.is_none()
            && self.no_output_timeout.is_none()
            && !self.after_always
            && self.slot_weight.is_none()
            && self.reuse_recorded_result.is_none()
    }
}

/// Global settings that apply to all workflows and steps.
///
/// Uses `#[serde(flatten)]` on sub-structs so the YAML surface stays flat
/// (e.g., `settings.parallel` in YAML, not `settings.execution.parallel`).
///
/// `deny_unknown_fields` is applied via the `schemars`-only attribute because
/// serde's variant is incompatible with `#[serde(flatten)]`, so the schema
/// rejects unknown fields in editors. At runtime the config still loads, but
/// unrecognized keys are captured by the [`unknown`](Settings::unknown)
/// catch-all so [`BivvyConfig::unknown_field_warnings`] can surface typos and
/// removed fields instead of dropping them silently.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
#[schemars(deny_unknown_fields)]
pub struct Settings {
    /// JSONL event logging settings (enable/disable, retention)
    #[serde(flatten)]
    pub logging: LoggingSettings,

    /// Execution-related settings (parallelism, history, updates)
    #[serde(flatten)]
    pub execution: ExecutionSettings,

    /// Environment variable settings (global env, env files, secrets)
    #[serde(flatten)]
    pub env_vars: EnvVarSettings,

    /// Environment profile settings (named environments, default)
    #[serde(flatten)]
    pub environment_profiles: EnvironmentProfileSettings,

    /// Default values for step behavior flags.
    #[serde(default, skip_serializing_if = "DefaultsSettings::is_default")]
    pub defaults: DefaultsSettings,

    /// Machine-wide run slot budget and pre-run resource guards.
    #[serde(default, skip_serializing_if = "RunSlotsSettings::is_default")]
    pub run_slots: RunSlotsSettings,

    /// Where step results are kept, and what makes an earlier result stop counting.
    #[serde(default, skip_serializing_if = "StateSettings::is_default")]
    pub state: StateSettings,

    /// Unrecognized keys under `settings:`. Because `deny_unknown_fields` is
    /// incompatible with `#[serde(flatten)]`, this catch-all captures typos and
    /// removed fields that serde would otherwise silently drop, so they can be
    /// surfaced as warnings. Empty in normal use.
    #[serde(flatten)]
    #[schemars(skip)]
    pub unknown: BTreeMap<String, serde_yaml::Value>,
}

impl Settings {
    /// Names of unrecognized `settings:` keys, sorted.
    pub fn unknown_field_keys(&self) -> Vec<&str> {
        self.unknown.keys().map(String::as_str).collect()
    }
}

fn default_output() -> OutputMode {
    OutputMode::Verbose
}

fn default_max_parallel() -> usize {
    4
}

fn is_default_max_parallel(v: &usize) -> bool {
    *v == default_max_parallel()
}

fn default_history_retention() -> usize {
    50
}

fn is_default_history_retention(v: &usize) -> bool {
    *v == default_history_retention()
}

fn default_auto_update() -> bool {
    true
}

pub(crate) fn is_false(v: &bool) -> bool {
    !v
}

fn is_true(v: &bool) -> bool {
    *v
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

/// Output verbosity mode
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OutputMode {
    #[default]
    Verbose,
    Quiet,
    Silent,
}

/// Fields related to what the step actually runs and how.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ExecutionConfig {
    /// Shell command to execute
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,

    /// Single check (new `Check` enum).
    /// Mutually exclusive with `checks`.
    ///
    /// Also accepts the deprecated `completed_check` field name via serde alias.
    #[serde(skip_serializing_if = "Option::is_none", alias = "completed_check")]
    pub check: Option<Check>,

    /// Multiple checks (implicit `all`).
    /// Mutually exclusive with `check`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<Check>")]
    pub checks: Option<Vec<Check>>,

    /// Precondition that must pass before the step runs.
    /// Unlike `check` (which skips when passing), a precondition
    /// *blocks* the step when it does not pass. `--force` does not bypass preconditions.
    /// Uses the same check types as `check`/`checks` (presence, execution, change, combinators).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precondition: Option<Check>,

    /// Number of retries on failure
    #[serde(default, skip_serializing_if = "is_zero")]
    pub retry: u32,

    /// Step requires sudo/elevated permissions
    #[serde(default, skip_serializing_if = "is_false")]
    pub requires_sudo: bool,

    /// Maximum wall-clock duration for this step before it is stopped as failed.
    /// Accepts whole seconds (e.g., `600`) or duration strings (e.g., `"10m"`, `"30s"`, `"0"`/`"none"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<TimeoutValue>,

    /// Maximum duration without stdout or stderr output before this step is stopped as failed.
    /// Accepts whole seconds (e.g., `300`) or duration strings (e.g., `"5m"`, `"30s"`, `"0"`/`"none"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_output_timeout: Option<TimeoutValue>,

    /// Files that affect this step. When one of them changes, an earlier pass stops
    /// counting. Prefix a pattern with `!` to exclude matching paths. When empty, all
    /// project files that are not ignored count.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "input_globs"
    )]
    #[schemars(with = "Vec<String>")]
    pub input_files: Option<Vec<String>>,

    /// Environment variables and commands that also decide whether an earlier pass of
    /// this step still counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_key: Option<StepResultKeyConfig>,
}

/// Fields related to environment variable management.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EnvironmentVarsConfig {
    /// Step-specific environment variables
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,

    /// Env file to load for this step
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_file: Option<PathBuf>,

    /// Don't fail if env_file is missing
    #[serde(default, skip_serializing_if = "is_false")]
    pub env_file_optional: bool,

    /// Required environment variables (fail if missing)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_env: Vec<String>,
}

/// Fields controlling step lifecycle behavior.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
#[schemars(transform = accept_weight_alias)]
pub struct BehaviorConfig {
    /// Whether user can skip this step via `--skip` on the CLI.
    /// Does NOT trigger interactive prompts — use `confirm` for that.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub skippable: bool,

    /// Step must run, cannot be skipped
    #[serde(default, skip_serializing_if = "is_false")]
    pub required: bool,

    /// Always prompt the user before running this step.
    /// Default: false. When true, the step will never auto-run — the user
    /// must explicitly confirm.
    #[serde(default, skip_serializing_if = "is_false")]
    pub confirm: bool,

    /// Whether this step auto-runs when the pipeline determines it needs to run.
    /// `None` means "use the global default" (`settings.defaults.auto_run`).
    /// `Some(true)` = auto-run, `Some(false)` = prompt user before running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_run: Option<bool>,

    /// Ask before skipping this step when it passed recently.
    /// `None` means "use the global default" (`settings.defaults.prompt_on_rerun`).
    /// `Some(true)` = ask, `Some(false)` = skip without asking.
    /// Has no effect when `settings.state.mode` is `tree`.
    ///
    /// Also accepts the deprecated `prompt_if_complete` field name via serde alias.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "prompt_if_complete"
    )]
    pub prompt_on_rerun: Option<bool>,

    /// Continue workflow if this step fails
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_failure: bool,

    /// Mark step as handling sensitive data
    #[serde(default, skip_serializing_if = "is_false")]
    pub sensitive: bool,

    /// Run this step again when its last pass is older than this.
    /// Accepts duration strings: `"4h"`, `"30m"`, `"7d"`, `"0"`/`"never"` (an earlier pass is
    /// never enough), `"forever"`. When not set, uses
    /// `settings.defaults.rerun_window`. Without either, a pass does not expire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerun_window: Option<String>,

    /// Run this step every time, whatever its `check`, `checks`, `satisfied_when` and
    /// earlier results say. Still asks when the step sets `confirm` or `sensitive`.
    /// Preconditions and `requires_passed` still apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "bool")]
    pub force: Option<bool>,

    /// Hold a worktree run lock while this step runs so active runs can be
    /// detected by `bivvy status` and stopped immediately by `bivvy cancel`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub run_lock: bool,

    /// Machine-wide run-slot weight consumed while this step runs.
    /// Accepts a non-negative integer (`0` skips slot acquisition) or `"all"` / `"full"`.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "weight")]
    pub slot_weight: Option<SlotWeight>,

    /// Whether this step is skipped when it already passed with the same inputs.
    /// `None` inherits `settings.defaults.reuse_recorded_result` (default `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reuse_recorded_result: Option<bool>,
}

impl Default for BehaviorConfig {
    fn default() -> Self {
        Self {
            skippable: true,
            required: false,
            confirm: false,
            auto_run: None,
            prompt_on_rerun: None,
            allow_failure: false,
            sensitive: false,
            rerun_window: None,
            force: None,
            run_lock: false,
            slot_weight: None,
            reuse_recorded_result: None,
        }
    }
}

/// Before/after lifecycle hooks.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct HookConfig {
    /// Commands to run before the step
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,

    /// Commands to run after the step
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,

    /// Run `after` hooks regardless of step outcome (passed, failed,
    /// stopped by a failed `before` hook, or interrupted/cancelled).
    /// `None` inherits the workflow or global default (`false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_always: Option<bool>,
}

/// Step-specific output and prompt settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StepOutputSettings {
    /// Step output settings
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<StepOutputConfig>,

    /// Interactive prompts within this step
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompts: Vec<PromptConfig>,
}

/// Environment-scoping and override settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EnvironmentScopingConfig {
    /// Per-environment overrides for this step.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub environments: HashMap<String, StepEnvironmentOverride>,

    /// Restrict this step to specific environments.
    /// Empty list (default) means "run in all environments".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub only_environments: Vec<String>,
}

/// Configuration for a single setup step
///
/// `deny_unknown_fields` is applied via the `schemars`-only attribute because
/// serde's variant is incompatible with `#[serde(flatten)]`, so the schema
/// rejects unknown fields in editors. At runtime the config still loads, but
/// unrecognized keys are captured by the [`unknown`](StepConfig::unknown)
/// catch-all so [`BivvyConfig::unknown_field_warnings`] can surface typos and
/// removed fields instead of dropping them silently.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
#[schemars(deny_unknown_fields)]
pub struct StepConfig {
    /// Reference to a template (mutually exclusive with inline config)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,

    /// Template inputs (when using template)
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[schemars(schema_with = "any_value_map_schema")]
    pub inputs: HashMap<String, serde_yaml::Value>,

    /// Step title (for display)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,

    /// Step description
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Steps that must complete before this one
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,

    /// Named steps that must have a recorded pass on their current inputs
    /// before this step may run (checked on every run including `--only`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_passed: Option<Vec<String>>,

    /// System-level prerequisites this step requires (e.g., ruby, node, postgres-server).
    ///
    /// The canonical YAML field name is `tools`. The old name `requires` is
    /// accepted as an alias for backward compatibility.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        rename = "tools",
        alias = "requires"
    )]
    pub requires: Vec<String>,

    /// Declarative satisfaction conditions.
    /// If all conditions pass, the step's purpose is already fulfilled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<SatisfactionCondition>")]
    pub satisfied_when: Option<Vec<SatisfactionCondition>>,

    /// Execution settings (command, checks, retry, sudo)
    #[serde(flatten)]
    pub execution: ExecutionConfig,

    /// Environment variable settings (env, env_file, required_env)
    #[serde(flatten)]
    pub env_vars: EnvironmentVarsConfig,

    /// Behavior settings (skippable, required, prompt_on_rerun, allow_failure, sensitive)
    #[serde(flatten)]
    pub behavior: BehaviorConfig,

    /// Lifecycle hooks (before, after)
    #[serde(flatten)]
    pub hooks: HookConfig,

    /// Output and prompt settings
    #[serde(flatten)]
    pub output_settings: StepOutputSettings,

    /// Environment scoping and overrides
    #[serde(flatten)]
    pub scoping: EnvironmentScopingConfig,

    /// Deprecated `watches` field. Accepted for backward compatibility and
    /// converted to change checks during config loading. Users should migrate
    /// to `check: { type: change, target: ... }`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watches: Vec<String>,

    /// Unrecognized keys within this step. Because `deny_unknown_fields` is
    /// incompatible with `#[serde(flatten)]`, this catch-all captures typos and
    /// removed fields that serde would otherwise silently drop, so they can be
    /// surfaced as warnings. Empty in normal use.
    #[serde(flatten)]
    #[schemars(skip)]
    pub unknown: BTreeMap<String, serde_yaml::Value>,
}

impl StepConfig {
    /// Names of unrecognized keys within this step, sorted.
    pub fn unknown_field_keys(&self) -> Vec<&str> {
        self.unknown.keys().map(String::as_str).collect()
    }
}

fn default_true() -> bool {
    true
}

/// Prompt configuration for interactive input
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PromptConfig {
    /// Unique key for this prompt (used in interpolation)
    pub key: String,

    /// Question to display
    pub question: String,

    /// Prompt type: select, multiselect, confirm, input
    #[serde(rename = "type")]
    pub prompt_type: PromptType,

    /// Options for select/multiselect
    #[serde(default)]
    pub options: Vec<PromptOption>,

    /// Default value
    #[schemars(schema_with = "any_value_schema")]
    pub default: Option<serde_yaml::Value>,
}

/// Type of interactive prompt
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PromptType {
    Select,
    Multiselect,
    Confirm,
    Input,
}

/// Option for select/multiselect prompts
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PromptOption {
    /// Display label
    pub label: String,
    /// Value to use when selected
    pub value: String,
}

/// Step-specific output configuration
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StepOutputConfig {
    /// Output mode for this step
    pub default: Option<OutputMode>,
}

/// Reference to an included workflow inside a workflow's `steps` list.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowInclude {
    /// Name of the workflow to include.
    pub workflow: String,
}

/// An entry in a workflow's `steps` list: either a step name or an
/// included workflow reference (`workflow: <name>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum WorkflowStepEntry {
    /// Reference to a step by name.
    Step(String),
    /// Include another workflow by name.
    Workflow(WorkflowInclude),
}

impl WorkflowStepEntry {
    /// Create a step reference entry.
    pub fn step(name: impl Into<String>) -> Self {
        Self::Step(name.into())
    }

    /// Create an included workflow entry.
    pub fn workflow(name: impl Into<String>) -> Self {
        Self::Workflow(WorkflowInclude {
            workflow: name.into(),
        })
    }

    /// Return the step name if this entry is a direct step reference.
    pub fn as_step(&self) -> Option<&str> {
        match self {
            Self::Step(name) => Some(name.as_str()),
            Self::Workflow(_) => None,
        }
    }

    /// Return the included workflow name if this entry includes a workflow.
    pub fn as_workflow(&self) -> Option<&str> {
        match self {
            Self::Step(_) => None,
            Self::Workflow(inc) => Some(inc.workflow.as_str()),
        }
    }

    /// Whether this entry includes another workflow.
    pub fn is_workflow(&self) -> bool {
        matches!(self, Self::Workflow(_))
    }
}

impl From<&str> for WorkflowStepEntry {
    fn from(s: &str) -> Self {
        Self::Step(s.to_string())
    }
}

impl From<String> for WorkflowStepEntry {
    fn from(s: String) -> Self {
        Self::Step(s)
    }
}

impl PartialEq<&str> for WorkflowStepEntry {
    fn eq(&self, other: &&str) -> bool {
        matches!(self, Self::Step(s) if s == other)
    }
}

impl PartialEq<str> for WorkflowStepEntry {
    fn eq(&self, other: &str) -> bool {
        matches!(self, Self::Step(s) if s == other)
    }
}

impl PartialEq<String> for WorkflowStepEntry {
    fn eq(&self, other: &String) -> bool {
        matches!(self, Self::Step(s) if s == other)
    }
}

/// Configuration for a named workflow
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkflowConfig {
    /// Human-readable description
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Ordered list of step names and/or included workflows to execute
    #[serde(default)]
    pub steps: Vec<WorkflowStepEntry>,

    /// Step-specific overrides for this workflow
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub overrides: HashMap<String, StepOverride>,

    /// Workflow-level settings
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<WorkflowSettings>,

    /// Override auto_run for the steps this workflow lists itself.
    /// Individual step overrides take precedence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_run_steps: Option<bool>,

    /// Environment variables for the steps this workflow lists itself
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,

    /// Env file for the steps this workflow lists itself
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_file: Option<PathBuf>,

    /// Steps to always force when this workflow runs. Same effect as
    /// passing `--force <step>` on the CLI for each entry. Step names
    /// must reference steps defined in the configuration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub force: Vec<String>,

    /// Run every step this workflow lists itself without asking, whatever its checks
    /// and earlier results say. Steps of included workflows are not forced.
    #[serde(default, skip_serializing_if = "is_false")]
    pub force_all: bool,
}

/// A self-contained workflow file. Lives at `.bivvy/workflows/<stem>.yml`.
///
/// Can carry its own step definitions, vars, and workflow declaration.
/// When loaded as part of `bivvy run <stem>`, the contents are spliced
/// into the merged [`BivvyConfig`] at the workflow-file slot of the
/// resolution chain (between split steps and `config.local.yml`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkflowFile {
    /// Human-readable description (shown in `bivvy list`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Step definitions private to this workflow file (in the absence of
    /// overrides from later in the resolution chain).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub steps: HashMap<String, StepConfig>,

    /// Variables available during interpolation when this workflow runs.
    /// Merged into the global vars table from `.bivvy/config.yml`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub vars: HashMap<String, VarDefinition>,

    /// The workflow declaration itself: ordering, env, force directives.
    #[serde(default)]
    pub workflow: WorkflowConfig,
}

/// Per-step overrides within a workflow
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(transform = accept_weight_alias)]
pub struct StepOverride {
    /// Skip prompts, just run
    #[serde(default, skip_serializing_if = "is_false")]
    pub skip_prompt: bool,

    /// Override required flag
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,

    /// Override auto_run flag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_run: Option<bool>,

    /// Override prompt_on_rerun flag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_on_rerun: Option<bool>,

    /// Override rerun_window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rerun_window: Option<String>,

    /// Override run_lock flag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_lock: Option<bool>,

    /// Override wall-clock step timeout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<TimeoutValue>,

    /// Override no-output watchdog limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_output_timeout: Option<TimeoutValue>,

    /// Override after_always flag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_always: Option<bool>,

    /// Override machine-wide run-slot weight.
    #[serde(skip_serializing_if = "Option::is_none", alias = "weight")]
    pub slot_weight: Option<SlotWeight>,

    /// Override the files that affect this step.
    #[serde(skip_serializing_if = "Option::is_none", alias = "input_globs")]
    pub input_files: Option<Vec<String>>,

    /// Override `result_key` for this step in this workflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_key: Option<StepResultKeyConfig>,

    /// Override the `requires_passed` list for this step in this workflow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_passed: Option<Vec<String>>,

    /// Override `reuse_recorded_result` for this step in this workflow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reuse_recorded_result: Option<bool>,

    /// Environment variables for this step in this workflow. They replace the
    /// step's own values; a value set in the shell still wins.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,

    /// Override whether this step runs without asking anything in this workflow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub non_interactive: Option<bool>,
}

/// Workflow-level settings overrides
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkflowSettings {
    /// Force non-interactive mode for this workflow.
    /// Applies only to the steps this workflow lists itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_interactive: Option<bool>,

    /// Default `after_always` setting for the steps this workflow lists itself.
    /// `None` uses `settings.defaults.after_always`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_always: Option<bool>,
}

impl WorkflowSettings {
    /// Effective `non_interactive` flag.
    pub fn is_non_interactive(&self) -> bool {
        self.non_interactive.unwrap_or(false)
    }
}

/// Source kind for a remote template registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TemplateSourceKind {
    /// Fetch a single YAML file (or list of templates) over HTTP/HTTPS.
    Http,
    /// Clone a git repository and walk its templates directory.
    Git,
}

/// Remote template source configuration
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TemplateSource {
    /// Source kind. When omitted, auto-detected from `url`:
    /// SCP-style (`git@...`), `ssh://`, `git://`, or URLs ending in `.git`
    /// are treated as `git`; everything else as `http`.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<TemplateSourceKind>,

    /// URL to template repository or file
    pub url: String,

    /// Git ref (branch, tag, or commit SHA). Only used for git sources.
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,

    /// Subdirectory within the git repository to walk for `*.yml` templates.
    /// Defaults to the repository root when omitted. Only used for git sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,

    /// Priority (lower = higher priority)
    #[serde(default = "default_priority")]
    pub priority: u32,

    /// Network timeout in seconds
    #[serde(default = "default_timeout")]
    pub timeout: u64,

    /// Cache configuration
    pub cache: Option<CacheConfig>,

    /// Authentication configuration
    pub auth: Option<AuthConfig>,

    /// Where this entry was written, recorded while `extends:` is resolved.
    #[serde(skip)]
    pub(crate) origin: UrlSource,
}

impl TemplateSource {
    /// Resolve the effective source kind, auto-detecting from `url` when
    /// `kind` is not explicitly set.
    pub fn effective_kind(&self) -> TemplateSourceKind {
        if let Some(k) = self.kind {
            return k;
        }
        detect_kind_from_url(&self.url)
    }
}

/// Auto-detect the source kind from a URL.
///
/// Returns `Git` for SCP-style addresses (`git@host:path`), `ssh://`, `git://`,
/// or URLs ending in `.git`. Everything else is `Http`.
pub fn detect_kind_from_url(url: &str) -> TemplateSourceKind {
    if url.starts_with("git@") || url.starts_with("ssh://") || url.starts_with("git://") {
        return TemplateSourceKind::Git;
    }

    let trimmed = url.trim_end_matches('/');
    if trimmed.ends_with(".git") {
        return TemplateSourceKind::Git;
    }

    TemplateSourceKind::Http
}

fn default_priority() -> u32 {
    100
}

fn default_timeout() -> u64 {
    30
}

/// Cache configuration for remote templates
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CacheConfig {
    /// Legacy time-to-live field retained for compatibility; remote sources always revalidate via ETag
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,

    /// Cache strategy: etag, git
    #[serde(default)]
    pub strategy: CacheStrategy,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CacheStrategy {
    #[default]
    Etag,
    Git,
}

/// Authentication for remote configs, templates, and scripts
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    /// Auth type: bearer, header
    #[serde(rename = "type", default)]
    pub auth_type: AuthType,

    /// Environment variable containing the token
    pub token_env: String,

    /// Custom header name (for header auth type)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AuthType {
    #[default]
    Bearer,
    Header,
}

/// Config inheritance source
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExtendsConfig {
    /// URL to base config
    pub url: String,

    /// Authentication configuration for private remote configs
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthConfig>,
}

/// Remote script file fetched and made available to steps
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScriptConfig {
    /// URL to the script file (for example a GitHub Contents API URL)
    pub url: String,

    /// Authentication configuration for private remote scripts
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthConfig>,

    /// Whether to mark the fetched script executable on Unix (defaults to true)
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub executable: bool,

    /// Where this entry was written, recorded while `extends:` is resolved.
    #[serde(skip)]
    pub(crate) origin: UrlSource,
}

/// Secret configuration
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretConfig {
    /// Command to fetch the secret
    pub command: String,
}

/// A variable definition: either a static value or a shell-computed value.
///
/// In YAML, static values are plain strings and computed values use
/// `{ command: "..." }` syntax:
///
/// ```yaml
/// vars:
///   app_name: "bivvy"                       # static
///   version:
///     command: "cat VERSION"                 # computed
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum VarDefinition {
    /// Computed from a shell command's stdout (trimmed).
    Computed {
        /// Shell command to run
        command: String,
    },
    /// A static string value.
    Static(String),
}

/// A project-specific requirement definition.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomRequirement {
    /// How to check if this requirement is satisfied
    pub check: CustomRequirementCheck,

    /// Command that installs the tool. Used instead of `install_template`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_command: Option<String>,

    /// Template whose command installs the tool
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_template: Option<String>,

    /// Install instructions to show. Never run
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_hint: Option<String>,
}

/// Check type for a custom requirement.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CustomRequirementCheck {
    /// Check if a command succeeds (exit code 0)
    CommandSucceeds {
        /// Command to run
        command: String,
    },

    /// Check if a file or directory exists
    FileExists {
        /// Path to check
        path: String,
    },

    /// Check if a service is reachable
    ServiceReachable {
        /// Command to check reachability (e.g., curl health endpoint)
        command: String,
    },
}

/// Configuration for a named environment.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct EnvironmentConfig {
    /// Rules for auto-detecting this environment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detect: Vec<EnvironmentDetectRule>,

    /// Default workflow to run in this environment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_workflow: Option<String>,

    /// Requirements that are assumed to be satisfied in this environment.
    /// These skip gap detection checks when this environment is active.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provided_requirements: Vec<String>,
}

/// A rule for auto-detecting an environment.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentDetectRule {
    /// Environment variable name to check.
    pub env: String,

    /// If set, the variable must equal this value. If absent, just checks presence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// Per-environment overrides for a step.
///
/// All fields are `Option` — only specified fields override the base step.
/// The `env` field uses `HashMap<String, Option<String>>`:
/// `Some(val)` = set/override, `None` = remove the key from the base env.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(transform = accept_weight_alias)]
pub struct StepEnvironmentOverride {
    /// Override step title
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,

    /// Override step description
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Override step command
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,

    /// Override/remove env vars (None value = remove key)
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, Option<String>>,

    /// Override check
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<Check>,

    /// Override precondition
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precondition: Option<Check>,

    /// Override skippable
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skippable: Option<bool>,

    /// Override allow_failure
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_failure: Option<bool>,

    /// Override requires_sudo
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_sudo: Option<bool>,

    /// Override sensitive
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<bool>,

    /// Override before hooks
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Vec<String>>,

    /// Override after hooks
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Vec<String>>,

    /// Override dependencies
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<Vec<String>>,

    /// Override requirements.
    /// The canonical YAML field name is `tools`. `requires` is accepted as an alias.
    #[serde(
        skip_serializing_if = "Option::is_none",
        rename = "tools",
        alias = "requires"
    )]
    pub requires: Option<Vec<String>>,

    /// Override retry count
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry: Option<u32>,

    /// Override confirm
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm: Option<bool>,

    /// Override auto_run
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_run: Option<bool>,

    /// Override rerun_window
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rerun_window: Option<String>,

    /// Override run_lock
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_lock: Option<bool>,

    /// Override wall-clock step timeout
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<TimeoutValue>,

    /// Override no-output watchdog limit
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_output_timeout: Option<TimeoutValue>,

    /// Override after_always
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_always: Option<bool>,

    /// Override machine-wide run-slot weight
    #[serde(skip_serializing_if = "Option::is_none", alias = "weight")]
    pub slot_weight: Option<SlotWeight>,

    /// Override the files that affect this step.
    #[serde(skip_serializing_if = "Option::is_none", alias = "input_globs")]
    pub input_files: Option<Vec<String>>,

    /// Override `result_key` for this step in this environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_key: Option<StepResultKeyConfig>,

    /// Override the `requires_passed` list for this step in this environment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_passed: Option<Vec<String>>,

    /// Override `reuse_recorded_result` for this step in this environment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reuse_recorded_result: Option<bool>,
}

impl BivvyConfig {
    /// Migrate deprecated fields to their modern equivalents.
    ///
    /// Converts:
    /// - `watches: [path, ...]` → change checks on the step
    ///
    /// Returns deprecation warning messages for any fields that were migrated.
    /// Should be called after deserialization to ensure backward compatibility.
    pub fn migrate_deprecated_fields(&mut self) -> Vec<String> {
        let mut warnings = Vec::new();

        for (step_name, step) in &mut self.steps {
            if !step.watches.is_empty() {
                warnings.push(format!(
                    "Step '{}': 'watches' is deprecated. Use 'check: {{ type: change, target: ... }}' instead.",
                    step_name
                ));

                let change_checks: Vec<Check> = step
                    .watches
                    .drain(..)
                    .map(|target| Check::Change {
                        name: None,
                        target,
                        kind: crate::checks::ChangeKind::default(),
                        on_change: crate::checks::OnChange::default(),
                        require_step: None,
                        baseline: crate::checks::BaselineConfig::default(),
                        baseline_snapshot: None,
                        baseline_git: None,
                        size_limit: crate::checks::SizeLimit::default(),
                        scope: crate::checks::SnapshotScope::default(),
                    })
                    .collect();

                step.execution
                    .checks
                    .get_or_insert_with(Vec::new)
                    .extend(change_checks);
            }
        }

        warnings
    }

    /// Collect warnings for unrecognized fields under `settings:` and within
    /// each step. These fields are captured by the flattened catch-all maps
    /// because `deny_unknown_fields` cannot be combined with `#[serde(flatten)]`.
    ///
    /// The config still loads (the unknown fields are ignored at runtime); the
    /// warnings exist so typos and removed fields are not dropped silently.
    /// Messages are ordered deterministically: settings fields first, then
    /// steps sorted by name.
    pub fn unknown_field_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();

        for key in self.settings.unknown_field_keys() {
            warnings.push(format!(
                "Unknown field '{key}' in settings will be ignored. \
                 Run 'bivvy lint' to check your config."
            ));
        }

        let mut step_names: Vec<&String> = self.steps.keys().collect();
        step_names.sort();
        for step_name in step_names {
            let step = &self.steps[step_name];
            for key in step.unknown_field_keys() {
                warnings.push(format!(
                    "Unknown field '{key}' in step '{step_name}' will be ignored. \
                     Run 'bivvy lint' to check your config."
                ));
            }
        }

        warnings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_config_has_defaults() {
        let config: BivvyConfig = serde_yaml::from_str("").unwrap();
        assert_eq!(config.settings.defaults.output, OutputMode::Verbose);
        assert_eq!(config.settings.execution.max_parallel, 4);
        assert_eq!(config.settings.execution.history_retention, 50);
        assert!(config.settings.logging.logging);
        assert_eq!(config.settings.logging.log_retention_days, 30);
        assert_eq!(config.settings.logging.log_retention_mb, 500);
        assert!(config.steps.is_empty());
        assert!(config.workflows.is_empty());
    }

    #[test]
    fn parses_minimal_config() {
        let yaml = r#"
app_name: "MyApp"
settings:
  defaults:
    output: quiet
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.app_name, Some("MyApp".to_string()));
        assert_eq!(config.settings.defaults.output, OutputMode::Quiet);
    }

    #[test]
    fn logging_settings_parse_from_yaml() {
        let yaml = r#"
settings:
  logging: false
  log_retention_days: 7
  log_retention_mb: 100
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(!config.settings.logging.logging);
        assert_eq!(config.settings.logging.log_retention_days, 7);
        assert_eq!(config.settings.logging.log_retention_mb, 100);
    }

    #[test]
    fn logging_settings_to_retention_policy() {
        let settings = LoggingSettings {
            logging: true,
            log_retention_days: 14,
            log_retention_mb: 250,
        };
        let policy = settings.to_retention_policy();
        assert_eq!(policy.max_age_days, 14);
        assert_eq!(policy.max_size_mb, 250);
    }

    #[test]
    fn parses_template_sources() {
        let yaml = r#"
template_sources:
  - url: "https://example.com/templates"
    priority: 10
    timeout: 60
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.template_sources.len(), 1);
        assert_eq!(config.template_sources[0].priority, 10);
        assert_eq!(config.template_sources[0].timeout, 60);
    }

    #[test]
    fn parses_template_source_with_explicit_git_kind() {
        let yaml = r#"
template_sources:
  - type: git
    url: "https://github.com/myorg/templates.git"
    ref: main
    path: templates/
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let source = &config.template_sources[0];
        assert_eq!(source.kind, Some(TemplateSourceKind::Git));
        assert_eq!(source.git_ref.as_deref(), Some("main"));
        assert_eq!(source.path.as_deref(), Some("templates/"));
        assert_eq!(source.effective_kind(), TemplateSourceKind::Git);
    }

    #[test]
    fn parses_template_source_with_explicit_http_kind() {
        let yaml = r#"
template_sources:
  - type: http
    url: "https://example.com/templates.yml"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let source = &config.template_sources[0];
        assert_eq!(source.kind, Some(TemplateSourceKind::Http));
        assert_eq!(source.effective_kind(), TemplateSourceKind::Http);
    }

    #[test]
    fn detects_git_from_scp_style_url() {
        assert_eq!(
            detect_kind_from_url("git@github.com:org/repo.git"),
            TemplateSourceKind::Git
        );
    }

    #[test]
    fn detects_git_from_ssh_scheme() {
        assert_eq!(
            detect_kind_from_url("ssh://git@github.com/org/repo.git"),
            TemplateSourceKind::Git
        );
    }

    #[test]
    fn detects_git_from_git_scheme() {
        assert_eq!(
            detect_kind_from_url("git://github.com/org/repo.git"),
            TemplateSourceKind::Git
        );
    }

    #[test]
    fn detects_git_from_dot_git_suffix() {
        assert_eq!(
            detect_kind_from_url("https://github.com/org/repo.git"),
            TemplateSourceKind::Git
        );
    }

    #[test]
    fn detects_git_from_dot_git_suffix_with_trailing_slash() {
        assert_eq!(
            detect_kind_from_url("https://github.com/org/repo.git/"),
            TemplateSourceKind::Git
        );
    }

    #[test]
    fn detects_http_for_plain_https_url() {
        assert_eq!(
            detect_kind_from_url("https://example.com/templates.yml"),
            TemplateSourceKind::Http
        );
    }

    #[test]
    fn effective_kind_uses_explicit_when_set() {
        let source = TemplateSource {
            kind: Some(TemplateSourceKind::Git),
            url: "https://example.com/templates".to_string(),
            git_ref: None,
            path: None,
            priority: 100,
            timeout: 30,
            cache: None,
            auth: None,
            origin: UrlSource::UserConfig,
        };
        assert_eq!(source.effective_kind(), TemplateSourceKind::Git);
    }

    #[test]
    fn effective_kind_falls_back_to_url_detection() {
        let source = TemplateSource {
            kind: None,
            url: "git@github.com:org/repo.git".to_string(),
            git_ref: None,
            path: None,
            priority: 100,
            timeout: 30,
            cache: None,
            auth: None,
            origin: UrlSource::UserConfig,
        };
        assert_eq!(source.effective_kind(), TemplateSourceKind::Git);
    }

    #[test]
    fn parses_settings_with_env() {
        let yaml = r#"
settings:
  env:
    RAILS_ENV: development
    DEBUG: "true"
  parallel: true
  max_parallel: 8
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            config.settings.env_vars.env.get("RAILS_ENV"),
            Some(&"development".to_string())
        );
        assert!(config.settings.execution.parallel);
        assert_eq!(config.settings.execution.max_parallel, 8);
    }

    #[test]
    fn captures_removed_log_path_field_as_unknown() {
        let yaml = r#"
settings:
  logging: true
  log_path: "logs/bivvy.log"
  defaults:
    output: verbose
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.settings.logging.logging);
        assert_eq!(config.settings.defaults.output, OutputMode::Verbose);
        assert_eq!(config.settings.unknown_field_keys(), vec!["log_path"]);
    }

    #[test]
    fn captures_unknown_settings_field() {
        let yaml = r#"
settings:
  paralel: true
  max_parallel: 8
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.settings.unknown_field_keys(), vec!["paralel"]);
        assert_eq!(config.settings.execution.max_parallel, 8);
    }

    #[test]
    fn known_settings_fields_are_not_unknown() {
        let yaml = r#"
settings:
  # LoggingSettings
  logging: false
  log_retention_days: 7
  log_retention_mb: 100
  # ExecutionSettings
  parallel: true
  max_parallel: 8
  history_retention: 25
  diagnostic_funnel: false
  auto_update: false
  default_rerun_window: "2h"
  # EnvVarSettings
  env:
    FOO: bar
  env_file: ".env"
  secret_env: [MY_TOKEN]
  # EnvironmentProfileSettings
  default_environment: ci
  environments:
    ci:
      default_workflow: default
  # non-flatten defaults
  defaults:
    output: quiet
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(
            config.settings.unknown_field_keys().is_empty(),
            "no real field should be captured, got: {:?}",
            config.settings.unknown_field_keys()
        );
    }

    #[test]
    fn unknown_field_nested_under_settings_defaults_still_hard_errors() {
        let yaml = r#"
settings:
  defaults:
    outpt: quiet
"#;
        let result: Result<BivvyConfig, _> = serde_yaml::from_str(yaml);
        assert!(result.is_err());
    }

    #[test]
    fn captures_unknown_step_field() {
        let yaml = r#"
steps:
  custom:
    comand: "cargo build"
    command: "cargo build"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.steps["custom"].unknown_field_keys(), vec!["comand"]);
        assert_eq!(
            config.steps["custom"].execution.command,
            Some("cargo build".to_string())
        );
    }

    #[test]
    fn step_aliases_are_not_unknown() {
        let yaml = r#"
steps:
  deps:
    command: "bundle install"
    completed_check:
      type: presence
      target: "vendor/bundle"
    requires: [ruby]
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.steps["deps"].unknown_field_keys().is_empty());
        assert!(config.steps["deps"].execution.check.is_some());
        assert_eq!(config.steps["deps"].requires, vec!["ruby"]);
    }

    #[test]
    fn unknown_field_warnings_lists_settings_and_steps() {
        let yaml = r#"
settings:
  paralel: true
steps:
  build:
    command: "cargo build"
    comand: "typo"
  test:
    command: "cargo test"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let warnings = config.unknown_field_warnings();
        assert_eq!(
            warnings,
            vec![
                "Unknown field 'paralel' in settings will be ignored. \
                 Run 'bivvy lint' to check your config."
                    .to_string(),
                "Unknown field 'comand' in step 'build' will be ignored. \
                 Run 'bivvy lint' to check your config."
                    .to_string(),
            ]
        );
    }

    #[test]
    fn unknown_field_warnings_empty_for_clean_config() {
        let yaml = r#"
settings:
  parallel: true
steps:
  build:
    command: "cargo build"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.unknown_field_warnings().is_empty());
    }

    #[test]
    fn parses_extends_config() {
        let yaml = r#"
extends:
  - url: "https://example.com/base-config.yml"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.extends.is_some());
        assert_eq!(config.extends.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn parses_secrets_config() {
        let yaml = r#"
secrets:
  db_password:
    command: "op read op://vault/database/password"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.secrets.contains_key("db_password"));
    }

    #[test]
    fn parses_step_with_template() {
        let yaml = r#"
steps:
  node_deps:
    template: yarn-install
    inputs:
      frozen: true
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let step = &config.steps["node_deps"];
        assert_eq!(step.template, Some("yarn-install".to_string()));
    }

    #[test]
    fn parses_step_with_inline_config() {
        let yaml = r#"
steps:
  custom:
    title: "Custom Step"
    command: "echo hello"
    depends_on: [other]
    env:
      MY_VAR: "value"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let step = &config.steps["custom"];
        assert_eq!(step.title, Some("Custom Step".to_string()));
        assert_eq!(step.execution.command, Some("echo hello".to_string()));
        assert_eq!(step.depends_on, vec!["other"]);
    }

    #[test]
    fn step_defaults_are_correct() {
        let yaml = r#"
steps:
  minimal:
    command: "echo test"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let step = &config.steps["minimal"];
        assert!(step.behavior.skippable);
        assert!(!step.behavior.required);
        assert!(step.behavior.prompt_on_rerun.is_none());
        assert!(!step.behavior.allow_failure);
        assert_eq!(step.execution.retry, 0);
    }

    #[test]
    fn parses_step_with_prompts() {
        let yaml = r#"
steps:
  interactive:
    command: "yarn ${install_mode}"
    prompts:
      - key: install_mode
        question: "How to install?"
        type: select
        options:
          - label: "Normal"
            value: "install"
          - label: "Frozen"
            value: "install --frozen-lockfile"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let step = &config.steps["interactive"];
        assert_eq!(step.output_settings.prompts.len(), 1);
        assert_eq!(step.output_settings.prompts[0].key, "install_mode");
        assert_eq!(step.output_settings.prompts[0].options.len(), 2);
    }

    #[test]
    fn parses_step_with_hooks() {
        let yaml = r#"
steps:
  database:
    command: "rails db:setup"
    before:
      - echo "Starting..."
    after:
      - echo "Done!"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let step = &config.steps["database"];
        assert_eq!(step.hooks.before.len(), 1);
        assert_eq!(step.hooks.after.len(), 1);
    }

    #[test]
    fn step_config_defaults_to_empty_hooks() {
        let yaml = r#"
            command: "echo hello"
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();

        assert!(config.hooks.before.is_empty());
        assert!(config.hooks.after.is_empty());
    }

    #[test]
    fn step_config_parses_before_hooks() {
        let yaml = r#"
            command: "echo main"
            before:
              - "echo pre-1"
              - "echo pre-2"
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();

        assert_eq!(config.hooks.before.len(), 2);
        assert_eq!(config.hooks.before[0], "echo pre-1");
    }

    #[test]
    fn step_config_parses_after_hooks() {
        let yaml = r#"
            command: "echo main"
            after:
              - "echo post-1"
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();

        assert_eq!(config.hooks.after.len(), 1);
    }

    #[test]
    fn step_config_parses_both_hooks() {
        let yaml = r#"
            command: "bin/rails db:setup"
            before:
              - "echo Starting database setup..."
              - "./scripts/pre-db-check.sh"
            after:
              - "echo Database setup complete"
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();

        assert_eq!(config.hooks.before.len(), 2);
        assert_eq!(config.hooks.after.len(), 1);
    }

    #[test]
    fn parses_workflow_definition() {
        let yaml = r#"
workflows:
  default:
    description: "Full development setup"
    steps: [brew, deps, database]
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let workflow = &config.workflows["default"];
        assert_eq!(
            workflow.description,
            Some("Full development setup".to_string())
        );
        assert_eq!(workflow.steps, vec!["brew", "deps", "database"]);
    }

    #[test]
    fn parses_workflow_with_overrides() {
        let yaml = r#"
workflows:
  onboarding:
    steps: [deps, database, seeds]
    overrides:
      seeds:
        required: true
        skip_prompt: true
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let workflow = &config.workflows["onboarding"];
        let override_ = &workflow.overrides["seeds"];
        assert_eq!(override_.required, Some(true));
        assert!(override_.skip_prompt);
    }

    #[test]
    fn parses_workflow_with_env() {
        let yaml = r#"
workflows:
  ci:
    steps: [deps, test]
    env:
      CI: "true"
      RAILS_ENV: test
    settings:
      non_interactive: true
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let workflow = &config.workflows["ci"];
        assert_eq!(workflow.env.get("CI"), Some(&"true".to_string()));
        assert_eq!(
            workflow.settings.as_ref().unwrap().non_interactive,
            Some(true)
        );
        assert!(workflow.settings.as_ref().unwrap().is_non_interactive());
    }

    #[test]
    fn parses_multiple_workflows() {
        let yaml = r#"
workflows:
  default:
    steps: [deps, database]
  ci:
    steps: [deps, test]
  reset:
    description: "Clean slate"
    steps: [clean, deps, database, seeds]
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.workflows.len(), 3);
        assert!(config.workflows.contains_key("default"));
        assert!(config.workflows.contains_key("ci"));
        assert!(config.workflows.contains_key("reset"));
    }

    #[test]
    fn parses_presence_check() {
        let yaml = r#"
steps:
  deps:
    command: "yarn install"
    check:
      type: presence
      target: "node_modules"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let check = config.steps["deps"].execution.check.as_ref().unwrap();
        assert!(matches!(check, Check::Presence { target: Some(t), .. } if t == "node_modules"));
    }

    #[test]
    fn parses_execution_check() {
        let yaml = r#"
steps:
  deps:
    command: "bundle install"
    check:
      type: execution
      command: "bundle check"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let check = config.steps["deps"].execution.check.as_ref().unwrap();
        assert!(matches!(check, Check::Execution { command, .. } if command == "bundle check"));
    }

    #[test]
    fn parses_all_check() {
        let yaml = r#"
steps:
  deps:
    command: "yarn install"
    check:
      type: all
      checks:
        - type: presence
          target: "node_modules"
        - type: execution
          command: "yarn check"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let check = config.steps["deps"].execution.check.as_ref().unwrap();
        if let Check::All { checks, .. } = check {
            assert_eq!(checks.len(), 2);
        } else {
            panic!("Expected All check");
        }
    }

    #[test]
    fn parses_any_check() {
        let yaml = r#"
steps:
  env:
    command: "cp .env.example .env"
    check:
      type: any
      checks:
        - type: presence
          target: ".env"
        - type: presence
          target: ".env.local"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let check = config.steps["env"].execution.check.as_ref().unwrap();
        assert!(matches!(check, Check::Any { .. }));
    }

    #[test]
    fn serialize_omits_default_values() {
        let config: BivvyConfig = serde_yaml::from_str(
            r#"
app_name: "TestApp"
steps:
  hello:
    command: "echo hello"
workflows:
  default:
    steps: [hello]
"#,
        )
        .unwrap();

        let yaml = serde_yaml::to_string(&config).unwrap();

        assert!(yaml.contains("app_name"));
        assert!(yaml.contains("command"));

        assert!(
            !yaml.contains("template_sources"),
            "empty template_sources should be omitted"
        );
        assert!(!yaml.contains("secrets"), "empty secrets should be omitted");
        assert!(
            !yaml.contains("requirements"),
            "empty requirements should be omitted"
        );
        assert!(!yaml.contains("extends"), "None extends should be omitted");
        assert!(
            !yaml.contains("log_path"),
            "None log_path should be omitted"
        );
        assert!(!yaml.contains("logging"), "false logging should be omitted");
        assert!(
            !yaml.contains("parallel"),
            "false parallel should be omitted"
        );
        assert!(
            !yaml.contains("max_parallel"),
            "default max_parallel should be omitted"
        );
        assert!(
            !yaml.contains("history_retention"),
            "default history_retention should be omitted"
        );
        assert!(
            !yaml.contains("secret_env"),
            "empty secret_env should be omitted"
        );
        assert!(
            !yaml.contains("depends_on"),
            "empty depends_on should be omitted"
        );
        assert!(
            !yaml.contains("skippable"),
            "default true skippable should be omitted"
        );
        assert!(
            !yaml.contains("prompt_on_rerun"),
            "None prompt_on_rerun should be omitted"
        );
        assert!(
            !yaml.contains("required"),
            "false required should be omitted"
        );
        assert!(
            !yaml.contains("allow_failure"),
            "false allow_failure should be omitted"
        );
        assert!(!yaml.contains("retry"), "zero retry should be omitted");
        assert!(
            !yaml.contains("sensitive"),
            "false sensitive should be omitted"
        );
        assert!(
            !yaml.contains("requires_sudo"),
            "false requires_sudo should be omitted"
        );
        assert!(!yaml.contains("before"), "empty before should be omitted");
        assert!(!yaml.contains("after"), "empty after should be omitted");
        assert!(!yaml.contains("prompts"), "empty prompts should be omitted");
        assert!(!yaml.contains("tools"), "empty tools should be omitted");
        assert!(
            !yaml.contains("environments"),
            "empty environments should be omitted"
        );
        assert!(
            !yaml.contains("only_environments"),
            "empty only_environments should be omitted"
        );
        assert!(
            !yaml.contains("default_environment"),
            "None default_environment should be omitted"
        );
        assert!(
            !yaml.contains("overrides"),
            "empty overrides should be omitted"
        );
    }

    #[test]
    fn serialize_includes_non_default_values() {
        let config: BivvyConfig = serde_yaml::from_str(
            r#"
steps:
  test:
    command: "echo test"
    required: true
    skippable: false
    retry: 3
    allow_failure: true
    sensitive: true
    depends_on: [other]
    before: ["echo pre"]
    after: ["echo post"]
settings:
  parallel: true
  max_parallel: 8
"#,
        )
        .unwrap();

        let yaml = serde_yaml::to_string(&config).unwrap();

        assert!(
            yaml.contains("required"),
            "non-default required should be present"
        );
        assert!(
            yaml.contains("skippable"),
            "non-default skippable should be present"
        );
        assert!(yaml.contains("retry"), "non-zero retry should be present");
        assert!(
            yaml.contains("allow_failure"),
            "true allow_failure should be present"
        );
        assert!(
            yaml.contains("sensitive"),
            "true sensitive should be present"
        );
        assert!(
            yaml.contains("depends_on"),
            "non-empty depends_on should be present"
        );
        assert!(
            yaml.contains("before"),
            "non-empty before should be present"
        );
        assert!(yaml.contains("after"), "non-empty after should be present");
        assert!(yaml.contains("parallel"), "true parallel should be present");
        assert!(
            yaml.contains("max_parallel"),
            "non-default max_parallel should be present"
        );
    }

    #[test]
    fn step_config_requires_defaults_empty() {
        let yaml = r#"
            command: "echo hello"
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.requires.is_empty());
    }

    #[test]
    fn step_config_requires_parses() {
        let yaml = r#"
            command: "bundle install"
            requires:
              - ruby
              - postgres-server
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.requires, vec!["ruby", "postgres-server"]);
    }

    #[test]
    fn step_config_tools_is_canonical_name() {
        let yaml = r#"
            command: "bundle install"
            tools:
              - ruby
              - postgres-server
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.requires, vec!["ruby", "postgres-server"]);
    }

    #[test]
    fn step_config_tools_serializes_as_tools() {
        let config = StepConfig {
            requires: vec!["ruby".to_string()],
            ..Default::default()
        };
        let yaml = serde_yaml::to_string(&config).unwrap();
        assert!(yaml.contains("tools:"), "should serialize as 'tools'");
        assert!(
            !yaml.contains("requires:"),
            "should not serialize as 'requires'"
        );
    }

    #[test]
    fn behavior_config_confirm_defaults_false() {
        let yaml = r#"
            command: "echo hello"
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(!config.behavior.confirm);
    }

    #[test]
    fn behavior_config_confirm_parses() {
        let yaml = r#"
            command: "bin/deploy"
            confirm: true
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.behavior.confirm);
    }

    #[test]
    fn behavior_config_rerun_window_defaults_none() {
        let yaml = r#"
            command: "echo hello"
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.behavior.rerun_window.is_none());
    }

    #[test]
    fn behavior_config_rerun_window_parses() {
        let yaml = r#"
            command: "yarn install"
            rerun_window: "24h"
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.behavior.rerun_window, Some("24h".to_string()));
    }

    #[test]
    fn execution_settings_default_rerun_window() {
        let yaml = r#"
            default_rerun_window: "8h"
        "#;
        let settings: ExecutionSettings = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(settings.default_rerun_window, Some("8h".to_string()));
    }

    #[test]
    fn behavior_config_confirm_omitted_when_false() {
        let config = BehaviorConfig::default();
        let yaml = serde_yaml::to_string(&config).unwrap();
        assert!(!yaml.contains("confirm"), "false confirm should be omitted");
    }

    #[test]
    fn behavior_config_rerun_window_omitted_when_none() {
        let config = BehaviorConfig::default();
        let yaml = serde_yaml::to_string(&config).unwrap();
        assert!(
            !yaml.contains("rerun_window"),
            "None rerun_window should be omitted"
        );
    }

    #[test]
    fn behavior_config_auto_run_defaults_none() {
        let yaml = r#"
            command: "echo hello"
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.behavior.auto_run.is_none());
    }

    #[test]
    fn behavior_config_auto_run_parses_false() {
        let yaml = r#"
            command: "yarn install"
            auto_run: false
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.behavior.auto_run, Some(false));
    }

    #[test]
    fn behavior_config_auto_run_parses_true() {
        let yaml = r#"
            command: "yarn install"
            auto_run: true
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.behavior.auto_run, Some(true));
    }

    #[test]
    fn behavior_config_auto_run_omitted_when_none() {
        let config = BehaviorConfig::default();
        let yaml = serde_yaml::to_string(&config).unwrap();
        assert!(
            !yaml.contains("auto_run"),
            "None auto_run should be omitted"
        );
    }

    #[test]
    fn behavior_config_force_defaults_false() {
        let yaml = r#"
            command: "echo hello"
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.behavior.force, None);
    }

    #[test]
    fn behavior_config_force_parses_true() {
        let yaml = r#"
            command: "bin/migrate"
            force: true
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.behavior.force, Some(true));
    }

    #[test]
    fn behavior_config_force_omitted_when_false() {
        let config = BehaviorConfig::default();
        let yaml = serde_yaml::to_string(&config).unwrap();
        assert!(
            !yaml.contains("force"),
            "false force should be omitted from serialized output"
        );
    }

    #[test]
    fn defaults_settings_parses() {
        let yaml = r#"
settings:
  defaults:
    auto_run: false
    prompt_on_rerun: true
    rerun_window: "8h"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(!config.settings.defaults.auto_run);
        assert!(config.settings.defaults.prompt_on_rerun);
        assert_eq!(
            config.settings.defaults.rerun_window,
            Some("8h".to_string())
        );
    }

    #[test]
    fn defaults_settings_has_correct_defaults() {
        let yaml = r#"
app_name: test
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.settings.defaults.auto_run);
        assert!(!config.settings.defaults.prompt_on_rerun);
        assert!(config.settings.defaults.rerun_window.is_none());
    }

    #[test]
    fn defaults_settings_omitted_when_default() {
        let settings = Settings::default();
        let yaml = serde_yaml::to_string(&settings).unwrap();
        assert!(
            !yaml.contains("defaults"),
            "default DefaultsSettings should be omitted"
        );
    }

    #[test]
    fn workflow_auto_run_steps_parses() {
        let yaml = r#"
app_name: test
steps:
  build:
    command: "cargo build"
workflows:
  ci:
    steps: [build]
    auto_run_steps: false
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.workflows["ci"].auto_run_steps, Some(false));
    }

    #[test]
    fn workflow_force_list_parses() {
        let yaml = r#"
app_name: test
steps:
  install:
    command: "yarn install"
  build:
    command: "yarn build"
workflows:
  refresh:
    steps: [install, build]
    force: [install]
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            config.workflows["refresh"].force,
            vec!["install".to_string()]
        );
        assert!(!config.workflows["refresh"].force_all);
    }

    #[test]
    fn workflow_force_all_parses_true() {
        let yaml = r#"
app_name: test
steps:
  install:
    command: "yarn install"
workflows:
  fresh:
    steps: [install]
    force_all: true
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.workflows["fresh"].force_all);
        assert!(config.workflows["fresh"].force.is_empty());
    }

    #[test]
    fn workflow_force_defaults_empty() {
        let yaml = r#"
app_name: test
steps:
  install:
    command: "yarn install"
workflows:
  default:
    steps: [install]
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.workflows["default"].force.is_empty());
        assert!(!config.workflows["default"].force_all);
    }

    #[test]
    fn workflow_auto_run_steps_defaults_none() {
        let yaml = r#"
app_name: test
steps:
  build:
    command: "cargo build"
workflows:
  default:
    steps: [build]
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.workflows["default"].auto_run_steps.is_none());
    }

    #[test]
    fn step_override_auto_run_parses() {
        let yaml = r#"
auto_run: false
"#;
        let overrides: StepOverride = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(overrides.auto_run, Some(false));
    }

    #[test]
    fn step_environment_override_auto_run_parses() {
        let yaml = r#"
auto_run: true
"#;
        let overrides: StepEnvironmentOverride = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(overrides.auto_run, Some(true));
    }

    #[test]
    fn custom_requirement_parses() {
        let yaml = r#"
requirements:
  internal-cli:
    check:
      type: command_succeeds
      command: "internal-cli --version"
    install_hint: "Download from https://internal.company.com/cli"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.requirements.contains_key("internal-cli"));
        let req = &config.requirements["internal-cli"];
        assert!(matches!(
            &req.check,
            CustomRequirementCheck::CommandSucceeds { command } if command == "internal-cli --version"
        ));
        assert_eq!(
            req.install_hint,
            Some("Download from https://internal.company.com/cli".to_string())
        );
        assert!(req.install_template.is_none());
    }

    #[test]
    fn custom_requirement_service_check_parses() {
        let yaml = r#"
requirements:
  minio:
    check:
      type: service_reachable
      command: "curl -sf http://localhost:9000/minio/health/live"
    install_hint: "Run: docker compose up -d minio"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let req = &config.requirements["minio"];
        assert!(matches!(
            &req.check,
            CustomRequirementCheck::ServiceReachable { command } if command.contains("curl")
        ));
    }

    #[test]
    fn custom_requirement_with_install_command() {
        let config: BivvyConfig = serde_yaml::from_str(
            "requirements: {graphviz: {check: {type: command_succeeds, command: dot -V}, install_command: get graphviz}}",
        )
        .unwrap();

        let requirement = &config.requirements["graphviz"];
        assert_eq!(requirement.install_command.as_deref(), Some("get graphviz"));
        assert!(requirement.install_template.is_none());
        assert!(requirement.install_hint.is_none());
    }

    #[test]
    fn custom_requirement_with_install_template() {
        let yaml = r#"
requirements:
  libvips:
    check:
      type: command_succeeds
      command: "vips --version"
    install_template: libvips
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let req = &config.requirements["libvips"];
        assert_eq!(req.install_template, Some("libvips".to_string()));
    }

    #[test]
    fn custom_requirement_file_exists_check() {
        let yaml = r#"
requirements:
  local-config:
    check:
      type: file_exists
      path: "/etc/myapp/config.yml"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let req = &config.requirements["local-config"];
        assert!(matches!(
            &req.check,
            CustomRequirementCheck::FileExists { path } if path == "/etc/myapp/config.yml"
        ));
    }

    #[test]
    fn empty_requirements_defaults() {
        let yaml = r#"
app_name: "TestApp"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.requirements.is_empty());
    }

    #[test]
    fn settings_default_environment_defaults_none() {
        let config: BivvyConfig = serde_yaml::from_str("").unwrap();
        assert!(config
            .settings
            .environment_profiles
            .default_environment
            .is_none());
        assert!(config.settings.environment_profiles.environments.is_empty());
    }

    #[test]
    fn parses_default_environment() {
        let yaml = r#"
settings:
  default_environment: staging
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            config.settings.environment_profiles.default_environment,
            Some("staging".to_string())
        );
    }

    #[test]
    fn parses_environment_config() {
        let yaml = r#"
settings:
  environments:
    ci:
      detect:
        - env: CI
        - env: GITHUB_ACTIONS
      default_workflow: ci
      provided_requirements:
        - docker
        - node
    staging:
      detect:
        - env: DEPLOY_ENV
          value: staging
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.settings.environment_profiles.environments.len(), 2);

        let ci = &config.settings.environment_profiles.environments["ci"];
        assert_eq!(ci.detect.len(), 2);
        assert_eq!(ci.detect[0].env, "CI");
        assert!(ci.detect[0].value.is_none());
        assert_eq!(ci.default_workflow, Some("ci".to_string()));
        assert_eq!(ci.provided_requirements, vec!["docker", "node"]);

        let staging = &config.settings.environment_profiles.environments["staging"];
        assert_eq!(staging.detect.len(), 1);
        assert_eq!(staging.detect[0].env, "DEPLOY_ENV");
        assert_eq!(staging.detect[0].value, Some("staging".to_string()));
        assert!(staging.default_workflow.is_none());
        assert!(staging.provided_requirements.is_empty());
    }

    #[test]
    fn parses_step_environments_override() {
        let yaml = r#"
steps:
  database:
    command: "rails db:setup"
    environments:
      ci:
        command: "rails db:schema:load"
        env:
          RAILS_ENV: test
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let step = &config.steps["database"];
        assert_eq!(step.scoping.environments.len(), 1);

        let ci_override = &step.scoping.environments["ci"];
        assert_eq!(
            ci_override.command,
            Some("rails db:schema:load".to_string())
        );
        assert_eq!(
            ci_override.env.get("RAILS_ENV"),
            Some(&Some("test".to_string()))
        );
    }

    #[test]
    fn parses_step_only_environments() {
        let yaml = r#"
steps:
  seeds:
    command: "rails db:seed"
    only_environments:
      - development
      - staging
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let step = &config.steps["seeds"];
        assert_eq!(
            step.scoping.only_environments,
            vec!["development", "staging"]
        );
    }

    #[test]
    fn step_only_environments_defaults_empty() {
        let yaml = r#"
            command: "echo hello"
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.scoping.only_environments.is_empty());
    }

    #[test]
    fn step_environments_defaults_empty() {
        let yaml = r#"
            command: "echo hello"
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.scoping.environments.is_empty());
    }

    #[test]
    fn environment_config_defaults() {
        let config: EnvironmentConfig = serde_yaml::from_str("").unwrap();
        assert!(config.detect.is_empty());
        assert!(config.default_workflow.is_none());
        assert!(config.provided_requirements.is_empty());
    }

    #[test]
    fn parses_nested_composite_checks() {
        let yaml = r#"
steps:
  complex:
    command: "echo complex"
    check:
      type: all
      checks:
        - type: presence
          target: "required.txt"
        - type: any
          checks:
            - type: presence
              target: "option_a.txt"
            - type: presence
              target: "option_b.txt"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let check = config.steps["complex"].execution.check.as_ref().unwrap();
        if let Check::All { checks, .. } = check {
            assert_eq!(checks.len(), 2);
            assert!(matches!(&checks[1], Check::Any { .. }));
        } else {
            panic!("Expected All check");
        }
    }

    #[test]
    fn environment_override_depends_on_parses() {
        let yaml = r#"
            depends_on: [a, b]
        "#;
        let o: StepEnvironmentOverride = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(o.depends_on, Some(vec!["a".to_string(), "b".to_string()]));
    }

    #[test]
    fn environment_override_title_parses() {
        let yaml = r#"
            title: "CI Title"
        "#;
        let o: StepEnvironmentOverride = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(o.title, Some("CI Title".to_string()));
    }

    #[test]
    fn parses_static_var() {
        let yaml = r#"
vars:
  name: "bivvy"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(matches!(
            config.vars.get("name"),
            Some(VarDefinition::Static(v)) if v == "bivvy"
        ));
    }

    #[test]
    fn parses_computed_var() {
        let yaml = r#"
vars:
  v:
    command: "echo 1"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(matches!(
            config.vars.get("v"),
            Some(VarDefinition::Computed { command }) if command == "echo 1"
        ));
    }

    #[test]
    fn parses_mixed_vars() {
        let yaml = r#"
vars:
  app_name: "bivvy"
  version:
    command: "echo 1.0.0"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.vars.len(), 2);
        assert!(matches!(
            config.vars.get("app_name"),
            Some(VarDefinition::Static(_))
        ));
        assert!(matches!(
            config.vars.get("version"),
            Some(VarDefinition::Computed { .. })
        ));
    }

    #[test]
    fn empty_vars_defaults() {
        let config: BivvyConfig = serde_yaml::from_str("").unwrap();
        assert!(config.vars.is_empty());
    }

    #[test]
    fn serialize_omits_empty_vars() {
        let config: BivvyConfig = serde_yaml::from_str("app_name: test").unwrap();
        let yaml = serde_yaml::to_string(&config).unwrap();
        assert!(!yaml.contains("vars"), "empty vars should be omitted");
    }

    #[test]
    fn parses_precondition_execution() {
        let yaml = r#"
steps:
  release:
    command: "git tag v1"
    precondition:
      type: execution
      command: "test $(git branch --show-current) = main"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let step = &config.steps["release"];
        assert!(matches!(
            step.execution.precondition,
            Some(Check::Execution { .. })
        ));
    }

    #[test]
    fn parses_precondition_all() {
        let yaml = r#"
steps:
  release:
    command: "git tag v1"
    precondition:
      type: all
      checks:
        - type: execution
          command: "test $(git branch --show-current) = main"
        - type: execution
          command: "git diff --quiet"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let step = &config.steps["release"];
        if let Some(Check::All { checks, .. }) = &step.execution.precondition {
            assert_eq!(checks.len(), 2);
        } else {
            panic!("Expected All precondition");
        }
    }

    #[test]
    fn precondition_defaults_none() {
        let yaml = r#"
            command: "echo hello"
        "#;
        let config: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.execution.precondition.is_none());
    }

    #[test]
    fn serialize_omits_none_precondition() {
        let config: BivvyConfig = serde_yaml::from_str(
            r#"
steps:
  hello:
    command: "echo hello"
"#,
        )
        .unwrap();
        let yaml = serde_yaml::to_string(&config).unwrap();
        assert!(
            !yaml.contains("precondition"),
            "None precondition should be omitted"
        );
    }

    #[test]
    fn environment_override_bare_null_parses_as_none() {
        let yaml = "command:";
        let o: StepEnvironmentOverride = serde_yaml::from_str(yaml).unwrap();
        assert!(o.command.is_none());
    }

    #[test]
    fn environment_override_empty_string_is_not_null() {
        let yaml = r#"command: """#;
        let o: StepEnvironmentOverride = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(o.command, Some("".to_string()));
    }

    #[test]
    fn completed_check_alias_parses_as_check() {
        let yaml = r#"
steps:
  install:
    command: "cargo install"
    completed_check:
      type: presence
      target: "target/release/bivvy"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let step = &config.steps["install"];
        assert!(step.execution.check.is_some());
        assert!(matches!(step.execution.check, Some(Check::Presence { .. })));
    }

    #[test]
    fn file_exists_alias_parses_as_presence() {
        let yaml = r#"
type: file_exists
target: "Gemfile.lock"
"#;
        let check: Check = serde_yaml::from_str(yaml).unwrap();
        assert!(matches!(check, Check::Presence { .. }));
        assert_eq!(check.type_name(), "presence");
    }

    #[test]
    fn command_succeeds_alias_parses_as_execution() {
        let yaml = r#"
type: command_succeeds
command: "ruby --version"
"#;
        let check: Check = serde_yaml::from_str(yaml).unwrap();
        assert!(matches!(check, Check::Execution { .. }));
        assert_eq!(check.type_name(), "execution");
    }

    #[test]
    fn prompt_if_complete_alias_parses_as_prompt_on_rerun() {
        let yaml = r#"
command: "cargo build"
prompt_if_complete: false
"#;
        let step: StepConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(step.behavior.prompt_on_rerun, Some(false));
    }

    #[test]
    fn watches_field_parses_and_migrates_to_change_checks() {
        let yaml = r#"
steps:
  build:
    command: "cargo build"
    watches:
      - Cargo.toml
      - Cargo.lock
"#;
        let mut config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let warnings = config.migrate_deprecated_fields();

        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("'watches' is deprecated"));

        let step = &config.steps["build"];
        let checks = step.execution.checks.as_ref().unwrap();
        assert_eq!(checks.len(), 2);
        assert!(step.watches.is_empty());

        for (i, expected_target) in ["Cargo.toml", "Cargo.lock"].iter().enumerate() {
            match &checks[i] {
                Check::Change { target, .. } => assert_eq!(target, expected_target),
                other => panic!("Expected Change check, got {:?}", other),
            }
        }
    }

    #[test]
    fn watches_migration_merges_with_existing_checks() {
        let yaml = r#"
steps:
  build:
    command: "cargo build"
    checks:
      - type: presence
        target: "target/debug/bivvy"
    watches:
      - Cargo.toml
"#;
        let mut config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        config.migrate_deprecated_fields();

        let step = &config.steps["build"];
        let checks = step.execution.checks.as_ref().unwrap();
        assert_eq!(checks.len(), 2);
        assert!(matches!(checks[0], Check::Presence { .. }));
        assert!(matches!(checks[1], Check::Change { .. }));
    }

    #[test]
    fn parses_workflow_include_entries() {
        let yaml = r#"
workflows:
  rust-tests:
    steps: [test-core, test-cli]
  commit-gate:
    steps:
      - fmt
      - workflow: rust-tests
      - lint
  inline-gate:
    steps: [fmt, { workflow: rust-tests }, lint]
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        let gate = &config.workflows["commit-gate"];
        assert_eq!(gate.steps.len(), 3);
        assert_eq!(gate.steps[0], WorkflowStepEntry::step("fmt"));
        assert_eq!(gate.steps[1], WorkflowStepEntry::workflow("rust-tests"));
        assert_eq!(gate.steps[2], WorkflowStepEntry::step("lint"));
        assert_eq!(config.workflows["inline-gate"].steps, gate.steps);
    }

    #[test]
    fn workflow_include_rejects_unknown_fields() {
        let yaml = r#"
workflows:
  gate:
    steps:
      - workflow: rust-tests
        extra: true
"#;
        let result: Result<BivvyConfig, _> = serde_yaml::from_str(yaml);
        assert!(result.is_err());
    }

    #[test]
    fn step_override_env_and_non_interactive_parse_and_are_omitted_when_unset() {
        let set: StepOverride =
            serde_yaml::from_str("env: {RUST_LOG: debug}\nnon_interactive: false\n").unwrap();
        assert_eq!(set.env["RUST_LOG"], "debug");
        assert_eq!(set.non_interactive, Some(false));

        let unset: StepOverride = serde_yaml::from_str("required: true\n").unwrap();
        assert!(unset.env.is_empty());
        assert_eq!(unset.non_interactive, None);
        assert_eq!(serde_yaml::to_string(&unset).unwrap(), "required: true\n");
    }

    #[test]
    fn workflow_settings_non_interactive_distinguishes_unset_and_false() {
        let yaml = r#"
workflows:
  unset:
    steps: []
  explicit_false:
    steps: []
    settings:
      non_interactive: false
  explicit_true:
    steps: []
    settings:
      non_interactive: true
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.workflows["unset"].settings.is_none());
        assert_eq!(
            config.workflows["explicit_false"]
                .settings
                .as_ref()
                .unwrap()
                .non_interactive,
            Some(false)
        );
        assert_eq!(
            config.workflows["explicit_true"]
                .settings
                .as_ref()
                .unwrap()
                .non_interactive,
            Some(true)
        );
    }

    #[test]
    fn timeout_value_parses_seconds_and_duration_strings() {
        assert_eq!(
            TimeoutValue::Seconds(45).parse_duration().unwrap(),
            Some(Duration::from_secs(45))
        );
        assert_eq!(TimeoutValue::Seconds(0).parse_duration().unwrap(), None);
        assert_eq!(
            TimeoutValue::Duration("500ms".to_string())
                .parse_duration()
                .unwrap(),
            Some(Duration::from_millis(500))
        );
        assert_eq!(
            TimeoutValue::Duration("30s".to_string())
                .parse_duration()
                .unwrap(),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            TimeoutValue::Duration("5m".to_string())
                .parse_duration()
                .unwrap(),
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            TimeoutValue::Duration("2h".to_string())
                .parse_duration()
                .unwrap(),
            Some(Duration::from_secs(7_200))
        );
        assert_eq!(
            TimeoutValue::Duration("1d".to_string())
                .parse_duration()
                .unwrap(),
            Some(Duration::from_secs(86_400))
        );
        assert_eq!(
            TimeoutValue::Duration("0".to_string())
                .parse_duration()
                .unwrap(),
            None
        );
        assert_eq!(
            TimeoutValue::Duration("none".to_string())
                .parse_duration()
                .unwrap(),
            None
        );
        assert_eq!(
            TimeoutValue::Duration("off".to_string())
                .parse_duration()
                .unwrap(),
            None
        );
        assert_eq!(
            TimeoutValue::Duration("0s".to_string())
                .parse_duration()
                .unwrap(),
            None
        );
        assert_eq!(
            TimeoutValue::Duration("0ms".to_string())
                .parse_duration()
                .unwrap(),
            None
        );
    }

    #[test]
    fn timeout_value_rejects_invalid_strings() {
        for bad in ["", "   ", "30", "10mm", "-5s", "+5s", "abc", "5\u{65E5}"] {
            assert!(
                TimeoutValue::Duration(bad.to_string())
                    .parse_duration()
                    .is_err(),
                "expected error for '{bad}'"
            );
        }
        assert!(TimeoutValue::Duration("999999999999999999999d".to_string())
            .parse_duration()
            .is_err());
    }

    #[test]
    fn timeout_value_formats_durations() {
        assert_eq!(TimeoutValue::format_duration(Duration::ZERO), "0s");
        assert_eq!(
            TimeoutValue::format_duration(Duration::from_millis(250)),
            "250ms"
        );
        assert_eq!(
            TimeoutValue::format_duration(Duration::from_millis(1_500)),
            "1500ms"
        );
        assert_eq!(
            TimeoutValue::format_duration(Duration::from_secs(45)),
            "45s"
        );
        assert_eq!(
            TimeoutValue::format_duration(Duration::from_secs(300)),
            "5m"
        );
        assert_eq!(
            TimeoutValue::format_duration(Duration::from_secs(90)),
            "1m 30s"
        );
        assert_eq!(
            TimeoutValue::format_duration(Duration::from_secs(3_600)),
            "1h"
        );
        assert_eq!(
            TimeoutValue::format_duration(Duration::from_secs(86_400)),
            "1d"
        );
    }

    #[test]
    fn parses_step_default_override_and_environment_timeouts() {
        let yaml = r#"
settings:
  defaults:
    timeout: "15m"
    no_output_timeout: 300
steps:
  test:
    command: "cargo test"
    timeout: 600
    no_output_timeout: "2m"
    environments:
      ci:
        timeout: "30m"
        no_output_timeout: "none"
workflows:
  gate:
    steps: [test]
    overrides:
      test:
        timeout: "45m"
        no_output_timeout: "5m"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            config.settings.defaults.timeout,
            Some(TimeoutValue::Duration("15m".to_string()))
        );
        assert_eq!(
            config.settings.defaults.no_output_timeout,
            Some(TimeoutValue::Seconds(300))
        );
        assert!(!config.settings.defaults.is_default());

        let step = &config.steps["test"];
        assert_eq!(step.execution.timeout, Some(TimeoutValue::Seconds(600)));
        assert_eq!(
            step.execution.no_output_timeout,
            Some(TimeoutValue::Duration("2m".to_string()))
        );
        let ci = &step.scoping.environments["ci"];
        assert_eq!(ci.timeout, Some(TimeoutValue::Duration("30m".to_string())));
        assert_eq!(
            ci.no_output_timeout,
            Some(TimeoutValue::Duration("none".to_string()))
        );

        let ov = &config.workflows["gate"].overrides["test"];
        assert_eq!(ov.timeout, Some(TimeoutValue::Duration("45m".to_string())));
        assert_eq!(
            ov.no_output_timeout,
            Some(TimeoutValue::Duration("5m".to_string()))
        );
    }

    #[test]
    fn after_always_parses_at_global_workflow_step_and_override_levels() {
        let yaml = r#"
settings:
  defaults:
    after_always: true
steps:
  step_default:
    command: "true"
  step_true:
    command: "true"
    after_always: true
  step_false:
    command: "true"
    after_always: false
    environments:
      ci:
        after_always: true
workflows:
  wf_true:
    steps: [step_default]
    settings:
      after_always: true
  wf_false:
    steps: [step_true]
    settings:
      after_always: false
    overrides:
      step_true:
        after_always: false
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.settings.defaults.after_always);
        assert_eq!(config.steps["step_default"].hooks.after_always, None);
        assert_eq!(config.steps["step_true"].hooks.after_always, Some(true));
        assert_eq!(config.steps["step_false"].hooks.after_always, Some(false));
        assert_eq!(
            config.steps["step_false"].scoping.environments["ci"].after_always,
            Some(true)
        );
        assert_eq!(
            config.workflows["wf_true"]
                .settings
                .as_ref()
                .unwrap()
                .after_always,
            Some(true)
        );
        assert_eq!(
            config.workflows["wf_false"]
                .settings
                .as_ref()
                .unwrap()
                .after_always,
            Some(false)
        );
        assert_eq!(
            config.workflows["wf_false"].overrides["step_true"].after_always,
            Some(false)
        );
    }

    #[test]
    fn after_always_defaults_to_false_and_omits_default_serialization() {
        let config = BivvyConfig::default();
        assert!(!config.settings.defaults.after_always);
        let yaml = serde_yaml::to_string(&config).unwrap();
        assert!(!yaml.contains("after_always"));

        let mut custom = BivvyConfig::default();
        custom.settings.defaults.after_always = true;
        let custom_yaml = serde_yaml::to_string(&custom).unwrap();
        assert!(custom_yaml.contains("after_always: true"));
    }

    #[test]
    fn run_slots_and_slot_weight_parse_at_all_levels_and_omit_defaults() {
        let default_yaml = serde_yaml::to_string(&BivvyConfig::default()).unwrap();
        assert!(!default_yaml.contains("run_slots"));
        assert!(!default_yaml.contains("slot_weight"));

        let yaml = r#"
settings:
  defaults:
    slot_weight: 2
  run_slots:
    budget: 4
    wait_timeout: "5m"
    disk:
      min_free: "10GiB"
      path: "."
      action: refuse
    load:
      max: 8.0
      action: wait
steps:
  heavy:
    command: "cargo test"
    slot_weight: all
    environments:
      ci:
        slot_weight: 1
  light:
    command: "cargo check"
    weight: 0
workflows:
  gate:
    steps: [heavy, light]
    overrides:
      heavy:
        slot_weight: 3
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            config.settings.defaults.slot_weight,
            Some(crate::config::SlotWeight::Units(2))
        );
        assert_eq!(config.settings.run_slots.budget, Some(4));
        assert_eq!(
            config.settings.run_slots.disk.as_ref().unwrap().action,
            crate::config::ResourceLimitAction::Refuse
        );
        assert_eq!(
            config.settings.run_slots.load.as_ref().unwrap().action,
            crate::config::ResourceLimitAction::Delay
        );
        assert_eq!(
            config.steps["heavy"].behavior.slot_weight,
            Some(crate::config::SlotWeight::Keyword(
                crate::config::SlotWeightKeyword::All
            ))
        );
        assert_eq!(
            config.steps["heavy"].scoping.environments["ci"].slot_weight,
            Some(crate::config::SlotWeight::Units(1))
        );
        assert_eq!(
            config.steps["light"].behavior.slot_weight,
            Some(crate::config::SlotWeight::Units(0))
        );
        assert_eq!(
            config.workflows["gate"].overrides["heavy"].slot_weight,
            Some(crate::config::SlotWeight::Units(3))
        );
    }

    #[test]
    fn state_settings_and_input_files_parse_at_all_levels_and_omit_defaults() {
        let default_yaml = serde_yaml::to_string(&BivvyConfig::default()).unwrap();
        assert!(!default_yaml.contains("state:"));
        assert!(!default_yaml.contains("input_files"));

        let yaml = r#"
settings:
  state:
    mode: tree
    baseline_branch: trunk
    max_entries: 100
    key:
      platform: false
      settings: true
      environment: true
      workflow: true
      env: [RUSTFLAGS]
      commands: ["rustc --version"]
steps:
  test:
    command: "cargo test"
    input_files:
      - "src/**"
    environments:
      ci:
        input_globs:
          - "src/**"
          - "tests/**"
workflows:
  gate:
    steps: [test]
    overrides:
      test:
        input_files:
          - "Cargo.toml"
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert!(config.settings.state.is_tree_mode());
        assert_eq!(config.settings.state.baseline_branch, "trunk");
        assert_eq!(config.settings.state.max_entries, Some(100));
        assert!(!config.settings.state.key.platform);
        assert!(config.settings.state.key.environment);
        assert!(config.settings.state.key.workflow);
        assert_eq!(
            config.steps["test"].execution.input_files,
            Some(vec!["src/**".to_string()])
        );
        assert_eq!(
            config.steps["test"].scoping.environments["ci"].input_files,
            Some(vec!["src/**".to_string(), "tests/**".to_string()])
        );
        assert_eq!(
            config.workflows["gate"].overrides["test"].input_files,
            Some(vec!["Cargo.toml".to_string()])
        );
    }

    #[test]
    fn requires_passed_and_reuse_recorded_result_parse_at_all_levels_and_omit_defaults() {
        let default_yaml = serde_yaml::to_string(&BivvyConfig::default()).unwrap();
        assert!(!default_yaml.contains("requires_passed"));
        assert!(!default_yaml.contains("reuse_recorded_result"));

        let yaml = r#"
settings:
  defaults:
    reuse_recorded_result: false
steps:
  lint:
    command: "cargo clippy"
    reuse_recorded_result: true
  test:
    command: "cargo test"
    requires_passed: [lint]
    reuse_recorded_result: true
    environments:
      ci:
        requires_passed: []
        reuse_recorded_result: false
workflows:
  gate:
    steps: [lint, test]
    overrides:
      test:
        requires_passed: [lint]
        reuse_recorded_result: true
"#;
        let config: BivvyConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.settings.defaults.reuse_recorded_result, Some(false));
        assert_eq!(
            config.steps["lint"].behavior.reuse_recorded_result,
            Some(true)
        );
        let lint = Some(vec!["lint".to_string()]);
        assert_eq!(config.steps["test"].requires_passed, lint);
        assert_eq!(
            config.steps["test"].scoping.environments["ci"].requires_passed,
            Some(Vec::new())
        );
        assert_eq!(
            config.steps["test"].scoping.environments["ci"].reuse_recorded_result,
            Some(false)
        );
        let wf_ov = &config.workflows["gate"].overrides["test"];
        assert_eq!(wf_ov.requires_passed, lint);
        assert_eq!(wf_ov.reuse_recorded_result, Some(true));
    }
}
