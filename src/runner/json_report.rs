//! Structured JSON output contract for `bivvy run --json`.
//!
//! Defines the versioned, machine-readable schemas emitted by `bivvy run --json`
//! on stdout and structured JSON errors emitted on stderr. All optional fields
//! serialize as `null` rather than being omitted, timestamps are ISO 8601 UTC
//! with millisecond precision, durations are integer milliseconds, and enum
//! values use lowercase `snake_case`.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::interpolation::InterpolationContext;
use crate::config::BivvyConfig;
use crate::error::Result;
use crate::secrets::{OutputMasker, SecretMatcher};
use crate::steps::StepResult;

/// Current JSON output schema version.
pub const JSON_SCHEMA_VERSION: u32 = 1;

/// Placeholder used in JSON output when a step is marked `sensitive: true`.
pub const SENSITIVE_COMMAND_PLACEHOLDER: &str = "[SENSITIVE]";

/// Top-level status of a `bivvy run --json` execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunJsonStatus {
    /// Every step completed, reused a recorded result, or was skipped.
    Completed,
    /// One or more steps executed and failed, or the run was aborted.
    Failed,
    /// No step failed during execution, but one or more steps were blocked.
    Blocked,
    /// The run was interrupted by signal or cancelled via `bivvy cancel`.
    Interrupted,
}

/// Per-step status reported in `bivvy run --json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepJsonStatus {
    /// Step was planned but never reached (for example after an early abort or cancel).
    Pending,
    /// Step executed and exited cleanly.
    Completed,
    /// Step executed and exited with an error.
    Failed,
    /// Step was skipped or reused a recorded result without executing.
    Skipped,
    /// Step was blocked by a precondition, dependency, or active lock.
    Blocked,
    /// Step was stopped by a wall-clock timeout or no-output watchdog.
    TimedOut,
    /// Step was cancelled or interrupted while running.
    Cancelled,
    /// Step is waiting for a concurrency slot before it can run.
    WaitingForSlot,
}

/// High-level decision recorded for each step in `bivvy run --json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepRunDecision {
    /// Step executed and passed.
    Passed,
    /// Step executed and failed (including timeouts).
    Failed,
    /// Step reused a recorded pass for the same inputs without re-running.
    ReusedRecordedResult,
    /// Step's own `check`, `checks` or `satisfied_when` passed, so it did not run.
    Satisfied,
    /// Step was not allowed to run because of a precondition, dependency, or lock.
    Blocked,
    /// Step is waiting for a concurrency slot.
    WaitingForSlot,
    /// Step was filtered out by flags or environment scoping, or declined.
    Skipped,
    /// Step was cancelled or interrupted during execution.
    Cancelled,
    /// Step was evaluated in `--dry-run` mode and not executed.
    DryRun,
}

/// Action planned for a step before execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlannedAction {
    /// Plan intended to execute this step.
    Run,
    /// Step was already satisfied and skipped.
    SkipCompleted,
    /// Step was explicitly listed in `--skip`.
    SkipExplicit,
    /// Step was skipped transitively because a dependency was skipped.
    SkipDependency,
    /// Step was filtered out by `only_environments`.
    SkipEnvironment,
    /// Step was skipped while resuming an earlier run.
    SkipResumed,
    /// Step was excluded by `--only`.
    SkipNotSelected,
    /// Step was blocked from running.
    Block,
}

/// Structured reason why a step was blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockReasonKind {
    /// A configured `precondition` check failed or was indeterminate.
    PreconditionFailed,
    /// An upstream dependency failed during this run.
    DependencyFailed,
    /// An upstream dependency was blocked or not satisfied.
    DependencyUnsatisfied,
    /// Another active locked run holds the worktree lock.
    RunLocked,
    /// A required tool or environment requirement was not met.
    RequirementNotMet,
    /// No concurrency slot was available to run this step.
    SlotUnavailable,
    /// One or more steps named in `requires_passed` have not passed on their current inputs.
    RequiredStepsNotPassed,
}

/// Captured standard output and standard error streams for an executed step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepOutputJson {
    /// Captured standard output (secret-masked).
    pub stdout: String,
    /// Captured standard error (secret-masked).
    pub stderr: String,
}

/// Per-step entry in [`RunJsonReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRunReport {
    /// Step identifier.
    pub name: String,
    /// Human-readable step title.
    pub title: String,
    /// Terminal or current step status.
    pub status: StepJsonStatus,
    /// Typed step decision.
    pub decision: StepRunDecision,
    /// Whether the step's command actually executed.
    pub ran: bool,
    /// Human-readable explanation for the decision, when applicable.
    pub decision_reason: Option<String>,
    /// What the execution plan intended to do for this step.
    pub planned_action: PlannedAction,
    /// Why the step was skipped, or `null` if not skipped.
    pub skip_reason: Option<String>,
    /// Machine-readable block cause, or `null` if not blocked.
    pub block_reason: Option<BlockReasonKind>,
    /// ISO 8601 UTC start timestamp with millisecond precision, or `null` if not executed.
    pub started_at: Option<String>,
    /// Execution duration in milliseconds (`0` if not executed).
    pub duration_ms: u64,
    /// Process exit code, or `null` if not executed or terminated by signal.
    pub exit_code: Option<i32>,
    /// Number of execution attempts (`0` if not executed, `1+` if ran).
    pub attempts: u32,
    /// Resolved command (redacted to `[SENSITIVE]` for sensitive steps, secret-masked otherwise).
    pub command: String,
    /// Configured wall-clock timeout in seconds, or `null` if unset.
    pub timeout: Option<u64>,
    /// Direct dependency step names.
    pub depends_on: Vec<String>,
    /// Captured stdout and stderr, or `null` if not executed or sensitive.
    pub output: Option<StepOutputJson>,
}

impl StepRunReport {
    /// Add how the last attempt failed before the step was blocked.
    pub(super) fn after_failed_attempt(mut self, failed: &StepResult) -> Self {
        self.ran = true;
        self.attempts = failed.attempts;
        self.exit_code = failed.exit_code;
        self.duration_ms = failed.duration.as_millis() as u64;
        self.started_at = failed.started_at.map(format_utc_millis);
        self
    }
}

/// Top-level JSON report emitted on stdout by `bivvy run --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunJsonReport {
    /// Schema version (currently `1`).
    pub _schema_version: u32,
    /// Command identifier (always `"run"`).
    pub command: String,
    /// Unique identifier for this run session.
    pub run_id: String,
    /// Overall run status.
    pub status: RunJsonStatus,
    /// Process exit code for this run.
    pub exit_code: i32,
    /// Executed workflow name, or `null` when running steps directly via `--step`.
    pub workflow: Option<String>,
    /// Active environment name.
    pub environment: String,
    /// ISO 8601 UTC run start timestamp with millisecond precision.
    pub started_at: String,
    /// ISO 8601 UTC run completion timestamp with millisecond precision.
    pub finished_at: String,
    /// Total run duration in milliseconds.
    pub duration_ms: u64,
    /// SHA-256 hex digest of the resolved configuration.
    pub config_hash: String,
    /// Git tree OID captured at run start, or `null` outside a git repository.
    pub tree_id: Option<String>,
    /// Path to the JSONL session log file, or `null` if logging is disabled.
    pub log_path: Option<String>,
    /// Total number of steps in the plan.
    pub total_steps: usize,
    /// Number of steps whose command actually executed.
    pub executed_steps: usize,
    /// Number of steps skipped or satisfied without executing.
    pub skipped_steps: usize,
    /// Number of steps that failed.
    pub failed_steps: usize,
    /// Number of steps that were blocked.
    pub blocked_steps: usize,
    /// Ordered per-step execution and decision reports.
    pub steps: Vec<StepRunReport>,
    /// Resume token when a run can be resumed, or `null`.
    pub resume_token: Option<String>,
}

/// Inputs used to construct a [`RunJsonReport`] from a completed workflow run.
pub struct RunReportMetadata<'a> {
    /// Unique run identifier.
    pub run_id: &'a str,
    /// Overall run status.
    pub status: RunJsonStatus,
    /// Process exit code for the run.
    pub exit_code: i32,
    /// Workflow name, or `None` for direct `--step` runs.
    pub workflow: Option<&'a str>,
    /// Active environment name.
    pub environment: &'a str,
    /// Run start timestamp.
    pub started_at: DateTime<Utc>,
    /// Run finish timestamp.
    pub finished_at: DateTime<Utc>,
    /// Total duration in milliseconds.
    pub duration_ms: u64,
    /// SHA-256 hex digest of the resolved config.
    pub config_hash: &'a str,
    /// Starting git tree OID, if available.
    pub tree_id: Option<&'a str>,
    /// Path to the JSONL session log, if enabled.
    pub log_path: Option<&'a Path>,
    /// Resume token, if applicable.
    pub resume_token: Option<&'a str>,
}

impl RunJsonReport {
    /// Build a [`RunJsonReport`] from run metadata and per-step reports.
    pub fn build(meta: RunReportMetadata<'_>, steps: Vec<StepRunReport>) -> Self {
        let total_steps = steps.len();
        let executed_steps = steps.iter().filter(|s| s.ran).count();
        let skipped_steps = steps
            .iter()
            .filter(|s| {
                matches!(
                    s.decision,
                    StepRunDecision::ReusedRecordedResult
                        | StepRunDecision::Satisfied
                        | StepRunDecision::Skipped
                )
            })
            .count();
        let failed_steps = steps
            .iter()
            .filter(|s| s.decision == StepRunDecision::Failed)
            .count();
        let blocked_steps = steps
            .iter()
            .filter(|s| s.decision == StepRunDecision::Blocked)
            .count();

        Self {
            _schema_version: JSON_SCHEMA_VERSION,
            command: "run".to_string(),
            run_id: meta.run_id.to_string(),
            status: meta.status,
            exit_code: meta.exit_code,
            workflow: meta.workflow.map(str::to_string),
            environment: meta.environment.to_string(),
            started_at: format_utc_millis(meta.started_at),
            finished_at: format_utc_millis(meta.finished_at),
            duration_ms: meta.duration_ms,
            config_hash: meta.config_hash.to_string(),
            tree_id: meta.tree_id.map(str::to_string),
            log_path: meta.log_path.map(|p| p.display().to_string()),
            total_steps,
            executed_steps,
            skipped_steps,
            failed_steps,
            blocked_steps,
            steps,
            resume_token: meta.resume_token.map(str::to_string),
        }
    }
}

/// Structured JSON error object written to stderr when `--json` is active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonErrorReport {
    /// Schema version (currently `1`).
    pub _schema_version: u32,
    /// Always `true`.
    pub error: bool,
    /// Process exit code associated with this error.
    pub code: i32,
    /// Error category (`config`, `detect`, `template`, `blocked`, `engine`, `internal`).
    pub kind: String,
    /// Human-readable error summary.
    pub message: String,
    /// Optional structured error details (`null` when absent).
    pub details: Option<serde_json::Value>,
}

impl JsonErrorReport {
    /// Create a new structured JSON error report.
    pub fn new(
        code: i32,
        kind: impl Into<String>,
        message: impl Into<String>,
        details: Option<serde_json::Value>,
    ) -> Self {
        Self {
            _schema_version: JSON_SCHEMA_VERSION,
            error: true,
            code,
            kind: kind.into(),
            message: message.into(),
            details,
        }
    }
}

/// Format a UTC timestamp as ISO 8601 with millisecond precision and trailing `Z`.
///
/// # Example
///
/// ```
/// use bivvy::runner::json_report::format_utc_millis;
/// use chrono::DateTime;
///
/// let dt = DateTime::parse_from_rfc3339("2026-03-10T14:32:45.123Z")
///     .unwrap()
///     .to_utc();
/// assert_eq!(format_utc_millis(dt), "2026-03-10T14:32:45.123Z");
/// ```
pub fn format_utc_millis(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Compute a deterministic SHA-256 hex digest of a resolved configuration.
///
/// Recursively sorts JSON object keys before hashing so `HashMap` iteration
/// randomization cannot change the digest across invocations.
pub fn compute_config_hash(config: &BivvyConfig) -> Result<String> {
    compute_canonical_hash(config)
}

fn compute_canonical_hash<T: Serialize>(input: &T) -> Result<String> {
    let value = serde_json::to_value(input)
        .map_err(|e| anyhow::anyhow!("Failed to serialize configuration for hashing: {e}"))?;
    let canonical = canonicalize_json(value);
    let serialized = serde_json::to_vec(&canonical)
        .map_err(|e| anyhow::anyhow!("Failed to encode canonical configuration JSON: {e}"))?;
    let digest = Sha256::digest(&serialized);
    Ok(hex::encode(digest))
}

fn canonicalize_json(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<String, serde_json::Value> = map
                .into_iter()
                .map(|(k, v)| (k, canonicalize_json(v)))
                .collect();
            let mut ordered = serde_json::Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                ordered.insert(k, v);
            }
            serde_json::Value::Object(ordered)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(canonicalize_json).collect())
        }
        other => other,
    }
}

/// Build an [`OutputMasker`] using `***` for all secret values in `env`.
///
/// Matches built-in secret variable name patterns and `custom_patterns`, while
/// excluding standard directory variables (`PWD`, `OLDPWD`) so paths are not
/// corrupted.
pub fn build_json_secret_masker(
    env: &HashMap<String, String>,
    custom_patterns: &[String],
) -> OutputMasker {
    masker_for(env, custom_patterns)
}

/// Build an [`OutputMasker`] like [`build_json_secret_masker`] that also masks the values
/// of variables, prompt answers and template inputs in `context` with a secret name.
pub fn build_step_secret_masker(
    env: &HashMap<String, String>,
    context: &InterpolationContext,
    custom_patterns: &[String],
) -> OutputMasker {
    masker_for(env.iter().chain(context.given_values()), custom_patterns)
}

fn masker_for<'v>(
    values: impl IntoIterator<Item = (&'v String, &'v String)>,
    custom_patterns: &[String],
) -> OutputMasker {
    let matcher = SecretMatcher::with_builtins_and_custom(custom_patterns);
    let mut masker = OutputMasker::with_mask("***");
    for (name, value) in values {
        if name != "PWD" && name != "OLDPWD" && matcher.is_secret(name) {
            masker.add_secret(value);
        }
    }
    masker
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn sample_step(
        name: &str,
        status: StepJsonStatus,
        decision: StepRunDecision,
        ran: bool,
    ) -> StepRunReport {
        StepRunReport {
            name: name.to_string(),
            title: format!("Title {name}"),
            status,
            decision,
            ran,
            decision_reason: None,
            planned_action: PlannedAction::Run,
            skip_reason: None,
            block_reason: None,
            started_at: None,
            duration_ms: 0,
            exit_code: None,
            attempts: if ran { 1 } else { 0 },
            command: "git status".to_string(),
            timeout: None,
            depends_on: Vec::new(),
            output: None,
        }
    }

    #[test]
    fn format_utc_millis_always_includes_milliseconds_and_z() {
        let dt = Utc.with_ymd_and_hms(2026, 3, 10, 14, 32, 45).unwrap();
        assert_eq!(format_utc_millis(dt), "2026-03-10T14:32:45.000Z");
    }

    #[test]
    fn all_step_decisions_serialize_as_snake_case() {
        let cases = [
            (StepRunDecision::Passed, "\"passed\""),
            (StepRunDecision::Failed, "\"failed\""),
            (
                StepRunDecision::ReusedRecordedResult,
                "\"reused_recorded_result\"",
            ),
            (StepRunDecision::Satisfied, "\"satisfied\""),
            (StepRunDecision::Blocked, "\"blocked\""),
            (StepRunDecision::WaitingForSlot, "\"waiting_for_slot\""),
            (StepRunDecision::Skipped, "\"skipped\""),
            (StepRunDecision::Cancelled, "\"cancelled\""),
            (StepRunDecision::DryRun, "\"dry_run\""),
        ];

        for (variant, expected) in cases {
            let rendered = serde_json::to_string(&variant).unwrap();
            assert_eq!(rendered, expected);
            let round_trip: StepRunDecision = serde_json::from_str(&rendered).unwrap();
            assert_eq!(round_trip, variant);
        }
    }

    #[test]
    fn all_enums_serialize_as_snake_case() {
        let run_statuses = [
            (RunJsonStatus::Completed, "\"completed\""),
            (RunJsonStatus::Failed, "\"failed\""),
            (RunJsonStatus::Blocked, "\"blocked\""),
            (RunJsonStatus::Interrupted, "\"interrupted\""),
        ];
        for (variant, expected) in run_statuses {
            let rendered = serde_json::to_string(&variant).unwrap();
            assert_eq!(rendered, expected);
            let round_trip: RunJsonStatus = serde_json::from_str(&rendered).unwrap();
            assert_eq!(round_trip, variant);
        }

        let step_statuses = [
            (StepJsonStatus::Pending, "\"pending\""),
            (StepJsonStatus::Completed, "\"completed\""),
            (StepJsonStatus::Failed, "\"failed\""),
            (StepJsonStatus::Skipped, "\"skipped\""),
            (StepJsonStatus::Blocked, "\"blocked\""),
            (StepJsonStatus::TimedOut, "\"timed_out\""),
            (StepJsonStatus::Cancelled, "\"cancelled\""),
            (StepJsonStatus::WaitingForSlot, "\"waiting_for_slot\""),
        ];
        for (variant, expected) in step_statuses {
            let rendered = serde_json::to_string(&variant).unwrap();
            assert_eq!(rendered, expected);
            let round_trip: StepJsonStatus = serde_json::from_str(&rendered).unwrap();
            assert_eq!(round_trip, variant);
        }

        let planned_actions = [
            (PlannedAction::Run, "\"run\""),
            (PlannedAction::SkipCompleted, "\"skip_completed\""),
            (PlannedAction::SkipExplicit, "\"skip_explicit\""),
            (PlannedAction::SkipDependency, "\"skip_dependency\""),
            (PlannedAction::SkipEnvironment, "\"skip_environment\""),
            (PlannedAction::SkipResumed, "\"skip_resumed\""),
            (PlannedAction::SkipNotSelected, "\"skip_not_selected\""),
            (PlannedAction::Block, "\"block\""),
        ];
        for (variant, expected) in planned_actions {
            let rendered = serde_json::to_string(&variant).unwrap();
            assert_eq!(rendered, expected);
            let round_trip: PlannedAction = serde_json::from_str(&rendered).unwrap();
            assert_eq!(round_trip, variant);
        }

        let block_reasons = [
            (
                BlockReasonKind::PreconditionFailed,
                "\"precondition_failed\"",
            ),
            (BlockReasonKind::DependencyFailed, "\"dependency_failed\""),
            (
                BlockReasonKind::DependencyUnsatisfied,
                "\"dependency_unsatisfied\"",
            ),
            (BlockReasonKind::RunLocked, "\"run_locked\""),
            (
                BlockReasonKind::RequirementNotMet,
                "\"requirement_not_met\"",
            ),
            (BlockReasonKind::SlotUnavailable, "\"slot_unavailable\""),
            (
                BlockReasonKind::RequiredStepsNotPassed,
                "\"required_steps_not_passed\"",
            ),
        ];
        for (variant, expected) in block_reasons {
            let rendered = serde_json::to_string(&variant).unwrap();
            assert_eq!(rendered, expected);
            let round_trip: BlockReasonKind = serde_json::from_str(&rendered).unwrap();
            assert_eq!(round_trip, variant);
        }
    }

    #[test]
    fn report_counts_all_decisions_and_preserves_null_and_present_optional_fields() {
        let start = Utc.with_ymd_and_hms(2026, 3, 10, 14, 0, 0).unwrap();
        let finish = Utc.with_ymd_and_hms(2026, 3, 10, 14, 0, 5).unwrap();

        let mut waiting = sample_step(
            "heavy-tests",
            StepJsonStatus::WaitingForSlot,
            StepRunDecision::WaitingForSlot,
            false,
        );
        waiting.decision_reason = Some("Waiting for concurrency slot".to_string());

        let mut blocked = sample_step(
            "gated",
            StepJsonStatus::Blocked,
            StepRunDecision::Blocked,
            false,
        );
        blocked.planned_action = PlannedAction::Block;
        blocked.block_reason = Some(BlockReasonKind::PreconditionFailed);
        blocked.decision_reason = Some("Blocked (precondition failed: review missing)".to_string());

        let mut reused = sample_step(
            "lint",
            StepJsonStatus::Skipped,
            StepRunDecision::ReusedRecordedResult,
            false,
        );
        reused.planned_action = PlannedAction::SkipCompleted;
        reused.skip_reason = Some("completed".to_string());
        reused.decision_reason = Some("Check passed".to_string());

        let mut passed = sample_step(
            "build",
            StepJsonStatus::Completed,
            StepRunDecision::Passed,
            true,
        );
        passed.started_at = Some(format_utc_millis(start));
        passed.duration_ms = 120;
        passed.exit_code = Some(0);
        passed.output = Some(StepOutputJson {
            stdout: "ok\n".to_string(),
            stderr: String::new(),
        });

        let mut failed = sample_step(
            "unit",
            StepJsonStatus::Failed,
            StepRunDecision::Failed,
            true,
        );
        failed.exit_code = Some(1);
        failed.decision_reason = Some("Command failed with exit code Some(1)".to_string());

        let mut skipped = sample_step(
            "optional",
            StepJsonStatus::Skipped,
            StepRunDecision::Skipped,
            false,
        );
        skipped.planned_action = PlannedAction::SkipExplicit;
        skipped.skip_reason = Some("skip_flag".to_string());

        let cancelled = sample_step(
            "interrupted",
            StepJsonStatus::Cancelled,
            StepRunDecision::Cancelled,
            true,
        );

        let dry = sample_step(
            "preview",
            StepJsonStatus::Pending,
            StepRunDecision::DryRun,
            false,
        );

        let log_path = Path::new("/tmp/synthetic-bivvy.jsonl");
        let report = RunJsonReport::build(
            RunReportMetadata {
                run_id: "sess_1700000000000_0123456789abcdef",
                status: RunJsonStatus::Failed,
                exit_code: 1,
                workflow: Some("gate"),
                environment: "development",
                started_at: start,
                finished_at: finish,
                duration_ms: 5000,
                config_hash: "deadbeef",
                tree_id: Some("4b825dc642cb6eb9a060e54bf8d69288fbee4904"),
                log_path: Some(log_path),
                resume_token: Some("resume_tok_1"),
            },
            vec![
                passed, reused, blocked, waiting, failed, skipped, cancelled, dry,
            ],
        );

        assert_eq!(report.total_steps, 8);
        assert_eq!(report.executed_steps, 3);
        assert_eq!(report.skipped_steps, 2);
        assert_eq!(report.failed_steps, 1);
        assert_eq!(report.blocked_steps, 1);

        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(value["_schema_version"], 1);
        assert_eq!(value["command"], "run");
        assert_eq!(value["status"], "failed");
        assert_eq!(value["exit_code"], 1);
        assert_eq!(value["tree_id"], "4b825dc642cb6eb9a060e54bf8d69288fbee4904");
        assert_eq!(value["log_path"], "/tmp/synthetic-bivvy.jsonl");
        assert_eq!(value["resume_token"], "resume_tok_1");
        assert_eq!(value["steps"][2]["decision"], "blocked");
        assert_eq!(value["steps"][2]["block_reason"], "precondition_failed");
        assert_eq!(value["steps"][3]["decision"], "waiting_for_slot");
        assert_eq!(value["steps"][3]["status"], "waiting_for_slot");
        assert!(value["steps"][3]["output"].is_null());

        let null_report = RunJsonReport::build(
            RunReportMetadata {
                run_id: "sess_1700000000000_fedcba9876543210",
                status: RunJsonStatus::Completed,
                exit_code: 0,
                workflow: None,
                environment: "development",
                started_at: start,
                finished_at: finish,
                duration_ms: 0,
                config_hash: "0000",
                tree_id: None,
                log_path: None,
                resume_token: None,
            },
            Vec::new(),
        );
        let null_value = serde_json::to_value(&null_report).unwrap();
        assert!(null_value["workflow"].is_null());
        assert!(null_value["tree_id"].is_null());
        assert!(null_value["log_path"].is_null());
        assert!(null_value["resume_token"].is_null());
    }

    #[test]
    fn json_error_report_serializes_contract_fields() {
        let err = JsonErrorReport::new(2, "config", "No configuration found.", None);
        let value = serde_json::to_value(&err).unwrap();
        assert_eq!(value["_schema_version"], 1);
        assert_eq!(value["error"], true);
        assert_eq!(value["code"], 2);
        assert_eq!(value["kind"], "config");
        assert_eq!(value["message"], "No configuration found.");
        assert!(value["details"].is_null());
    }

    #[test]
    fn secret_masker_masks_secrets_but_preserves_pwd() {
        let mut env = HashMap::new();
        env.insert("API_TOKEN".to_string(), "example-value".to_string());
        env.insert("CUSTOM_KEY_NAME".to_string(), "custom-value".to_string());
        env.insert("PWD".to_string(), "/workspace/project".to_string());
        env.insert("OLDPWD".to_string(), "/workspace/other".to_string());

        let masker = build_json_secret_masker(&env, &["CUSTOM_KEY_NAME".to_string()]);
        let masked = masker.mask(
            "cwd=/workspace/project old=/workspace/other first=example-value second=custom-value",
        );
        assert_eq!(
            masked,
            "cwd=/workspace/project old=/workspace/other first=*** second=***"
        );
    }

    #[test]
    fn step_masker_also_masks_vars_answers_and_inputs_with_secret_names() {
        let named = |name: &str, value: &str| HashMap::from([(name.into(), value.into())]);
        let context = InterpolationContext {
            prompts: named("db_password", "from-prompt"),
            preferences: named("api_key", "from-preference"),
            vars: named("api_token", "from-var"),
            inputs: named("client_secret", "from-input"),
            env: named("OTHER_TOKEN", "from-context"),
            builtins: named("project_name", "demo"),
        };
        let env = named("DEPLOY_TOKEN", "from-env");
        let text = "from-prompt from-preference from-var from-input from-env demo";

        let masker = build_step_secret_masker(&env, &context, &[]);

        assert_eq!(masker.mask(text), "*** *** *** *** *** demo");
    }

    #[test]
    fn compute_config_hash_is_deterministic_and_sensitive_to_changes() {
        let mut config_a = BivvyConfig::default();
        config_a
            .settings
            .env_vars
            .env
            .insert("ALPHA".to_string(), "1".to_string());
        config_a
            .settings
            .env_vars
            .env
            .insert("BETA".to_string(), "2".to_string());

        let mut config_a_reversed = BivvyConfig::default();
        config_a_reversed
            .settings
            .env_vars
            .env
            .insert("BETA".to_string(), "2".to_string());
        config_a_reversed
            .settings
            .env_vars
            .env
            .insert("ALPHA".to_string(), "1".to_string());

        let mut config_b = config_a.clone();
        config_b.app_name = Some("DifferentApp".to_string());

        let h1 = compute_config_hash(&config_a).unwrap();
        let h2 = compute_config_hash(&config_a_reversed).unwrap();
        let h3 = compute_config_hash(&config_b).unwrap();
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);
        assert_eq!(h1.len(), 64);
        assert!(h1.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn compute_canonical_hash_propagates_serialization_errors() {
        struct FailingSerialize;

        impl Serialize for FailingSerialize {
            fn serialize<S>(&self, _serializer: S) -> std::result::Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                Err(serde::ser::Error::custom("cannot serialize"))
            }
        }

        let err = compute_canonical_hash(&FailingSerialize).unwrap_err();
        assert!(err.to_string().contains("cannot serialize"));
    }
}
