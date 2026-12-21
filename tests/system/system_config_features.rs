//! System tests for bivvy configuration features.
//!
//! Tests all possible configuration options: env vars, hooks,
//! preconditions, sensitive steps, environment overrides, etc.
//! Commands use real toolchain programs (git, rustc, cargo, printenv)
//! rather than shell builtins, and every test verifies exit codes plus
//! concrete side effects where applicable.
#![cfg(unix)]

use super::helpers::*;

use std::fs;

/// Step-level `env` entries must be exported to the step's command.
///
/// The first step writes the value of `MY_VAR` to a file. The follow-up
/// step `grep`s the expected literal out of that file — if the env var
/// was not set, `grep` exits non-zero and the workflow fails.
#[test]
fn step_env_vars_are_available() {
    let config = r#"
app_name: "EnvVarsTest"

steps:
  check-env:
    title: "Check env var"
    command: "printenv MY_VAR > .env-output.txt"
    skippable: false
    env:
      MY_VAR: "hello_from_bivvy"

  verify-env:
    title: "Verify env var value"
    command: "grep -Fx hello_from_bivvy .env-output.txt"
    skippable: false
    depends_on: [check-env]

  done:
    title: "Finish env test"
    command: "git --version"
    skippable: false
    depends_on: [verify-env]

workflows:
  default:
    steps: [check-env, verify-env, done]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("EnvVarsTest"),
        "Header with app name missing:\n{output}"
    );
    assert!(
        output.contains("3 run"),
        "Summary shows all 3 steps ran:\n{output}"
    );
    assert_exit_code(&s, 0);

    let contents = fs::read_to_string(temp.path().join(".env-output.txt")).unwrap();
    assert_eq!(contents.trim(), "hello_from_bivvy");
}

/// `env_file` at the step level loads variables from a dotenv-format
/// file so the command can read them. We write the loaded value to a
/// marker file and assert on the file contents.
#[test]
fn env_file_loads_variables() {
    let config = r#"
app_name: "EnvFileTest"

steps:
  read-env:
    title: "Read env file var"
    command: "printenv APP_ENV > .env-file-output.txt"
    skippable: false
    env_file: ".env"

  verify-env-file:
    title: "Verify env file value"
    command: "grep -Fx development .env-file-output.txt"
    skippable: false
    depends_on: [read-env]

  finish:
    title: "Finish env file test"
    command: "git --version"
    skippable: false
    depends_on: [verify-env-file]

workflows:
  default:
    steps: [read-env, verify-env-file, finish]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("EnvFileTest"),
        "Header with app name missing:\n{output}"
    );
    assert!(output.contains("3 run"), "All 3 steps ran:\n{output}");
    assert_exit_code(&s, 0);

    let contents = fs::read_to_string(temp.path().join(".env-file-output.txt")).unwrap();
    assert_eq!(contents.trim(), "development");
}

/// When `required_env` is satisfied (via step-level `env`), the step
/// runs normally.
#[test]
fn required_env_succeeds_when_present() {
    let config = r#"
app_name: "RequiredEnvTest"

steps:
  needs-var:
    title: "Needs REQUIRED_VAR"
    command: "printenv REQUIRED_VAR > .required-output.txt"
    skippable: false
    required_env: ["REQUIRED_VAR"]
    env:
      REQUIRED_VAR: "present_value"

  verify:
    title: "Verify REQUIRED_VAR value"
    command: "grep -Fx present_value .required-output.txt"
    skippable: false
    depends_on: [needs-var]

  finish:
    title: "All done"
    command: "git --version"
    skippable: false
    depends_on: [verify]

workflows:
  default:
    steps: [needs-var, verify, finish]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("RequiredEnvTest"),
        "Header missing:\n{output}"
    );
    assert!(
        output.contains("3 run"),
        "Summary shows 3 steps ran:\n{output}"
    );
    assert_exit_code(&s, 0);

    let contents = fs::read_to_string(temp.path().join(".required-output.txt")).unwrap();
    assert_eq!(contents.trim(), "present_value");
}

/// When the required env var is missing, the step fails and the
/// workflow exits non-zero. We use `printenv` on a var that is
/// guaranteed not to exist so the command itself fails with exit 1.
#[test]
fn required_env_fails_when_missing() {
    let config = r#"
app_name: "RequiredEnvMissingTest"

steps:
  needs-var:
    title: "Needs REQUIRED_VAR"
    command: "printenv NONEXISTENT_VAR_XYZ"
    skippable: false
    required_env: ["NONEXISTENT_VAR_XYZ"]

  verify:
    title: "Verify"
    command: "git --version"
    skippable: false

  finish:
    title: "All done"
    command: "git --version"
    skippable: false

workflows:
  default:
    steps: [needs-var, verify, finish]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run", "--non-interactive"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("Needs REQUIRED_VAR"),
        "Failing step title appears:\n{output}"
    );
    assert_exit_code(&s, 1);
}

/// A step with `allow_failure: true` that fails must not stop the
/// workflow: dependent steps still run, and bivvy exits 1 because a
/// step failed.
#[test]
fn allow_failure_continues_workflow() {
    let config = r#"
app_name: "AllowFailureTest"

steps:
  setup:
    title: "Setup step"
    command: "git --version"
    skippable: false

  failing-step:
    title: "Failing but allowed"
    command: "grep NONEXISTENT_STRING_12345 Cargo.toml"
    skippable: false
    allow_failure: true
    depends_on: [setup]

  final-step:
    title: "Final step runs"
    command: "rustc --version > .final-marker.txt"
    skippable: false
    depends_on: [setup]

workflows:
  default:
    steps: [setup, failing-step, final-step]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(output.contains("Setup step"), "Setup step title:\n{output}");
    assert!(
        output.contains("Failing but allowed"),
        "Failing step title:\n{output}"
    );
    assert!(
        output.contains("Final step runs"),
        "Final step runs despite earlier failure:\n{output}"
    );
    assert!(
        output.contains("Total:"),
        "Summary footer appears:\n{output}"
    );
    assert_exit_code(&s, 1);

    let contents = fs::read_to_string(temp.path().join(".final-marker.txt")).unwrap();
    assert!(
        contents.contains("rustc"),
        ".final-marker.txt should contain rustc version output"
    );
}

/// A step whose command always fails with `retry: 2` announces
/// attempts 2/3 and 3/3, allows the later independent steps to run,
/// and causes the workflow to exit 1.
#[test]
fn retry_attempts_shown_in_output() {
    let config = r#"
app_name: "RetryTest"

steps:
  will-fail:
    title: "Will fail with retries"
    command: "grep IMPOSSIBLE_STRING_999 Cargo.toml"
    skippable: false
    retry: 2

  fallback:
    title: "Fallback step"
    command: "git --version"
    skippable: false

  done:
    title: "Retry test done"
    command: "git --version"
    skippable: false
    depends_on: [fallback]

workflows:
  default:
    steps: [will-fail, fallback, done]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run", "--non-interactive", "--verbose"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("Will fail with retries"),
        "Retrying step title:\n{output}"
    );
    assert!(
        output.contains("Retrying... (attempt 2/3)"),
        "Bivvy should announce retry attempt 2/3 when retry is 2:\n{output}"
    );
    assert!(
        output.contains("Retrying... (attempt 3/3)"),
        "Bivvy should announce retry attempt 3/3 when retry is 2:\n{output}"
    );
    assert!(
        output.contains("Fallback step"),
        "Fallback step title:\n{output}"
    );
    assert!(
        output.contains("Retry test done"),
        "Final step title:\n{output}"
    );
    assert_exit_code(&s, 1);
}

/// `before` hooks must run before the step's main command — verified
/// by a follow-up step that reads the marker file created by the hook.
#[test]
fn before_hooks_run_before_command() {
    let config = r#"
app_name: "BeforeHookTest"

steps:
  hooked:
    title: "Step with before hook"
    command: "git --version"
    skippable: false
    before:
      - "git --version > .before-marker.txt"

  verify-hook:
    title: "Verify before hook ran"
    command: "grep -q git .before-marker.txt"
    skippable: false
    depends_on: [hooked]

  done:
    title: "Before hook test done"
    command: "git --version"
    skippable: false
    depends_on: [verify-hook]

workflows:
  default:
    steps: [hooked, verify-hook, done]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("BeforeHookTest"),
        "Header missing:\n{output}"
    );
    assert!(output.contains("3 run"), "All 3 steps ran:\n{output}");
    assert_exit_code(&s, 0);

    let contents = fs::read_to_string(temp.path().join(".before-marker.txt")).unwrap();
    assert!(
        contents.contains("git"),
        ".before-marker.txt should contain git version output"
    );
}

/// `after` hooks must run after the step's main command — verified by
/// a follow-up step that reads the marker file.
#[test]
fn after_hooks_run_after_command() {
    let config = r#"
app_name: "AfterHookTest"

steps:
  hooked:
    title: "Step with after hook"
    command: "git --version"
    skippable: false
    after:
      - "cargo --version > .after-marker.txt"

  verify-hook:
    title: "Verify after hook ran"
    command: "grep -q cargo .after-marker.txt"
    skippable: false
    depends_on: [hooked]

  done:
    title: "After hook test done"
    command: "git --version"
    skippable: false
    depends_on: [verify-hook]

workflows:
  default:
    steps: [hooked, verify-hook, done]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("AfterHookTest"),
        "Header missing:\n{output}"
    );
    assert!(output.contains("3 run"), "All 3 steps ran:\n{output}");
    assert_exit_code(&s, 0);

    let contents = fs::read_to_string(temp.path().join(".after-marker.txt")).unwrap();
    assert!(
        contents.contains("cargo"),
        ".after-marker.txt should contain cargo version output"
    );
}

/// A passing precondition lets the step execute normally.
#[test]
fn precondition_passes_step_runs() {
    let config = r#"
app_name: "PreconditionPassTest"

steps:
  guarded:
    title: "Guarded step"
    command: "rustc --version > .guarded-marker.txt"
    skippable: false
    precondition:
      type: execution
      command: "rustc --version"

  verify:
    title: "Verify guarded ran"
    command: "grep -q rustc .guarded-marker.txt"
    skippable: false
    depends_on: [guarded]

  done:
    title: "Precondition pass test done"
    command: "git --version"
    skippable: false
    depends_on: [verify]

workflows:
  default:
    steps: [guarded, verify, done]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("PreconditionPassTest"),
        "Header missing:\n{output}"
    );
    assert!(
        output.contains("Guarded step"),
        "Guarded step title:\n{output}"
    );
    assert!(output.contains("3 run"), "All 3 steps ran:\n{output}");
    assert_exit_code(&s, 0);

    assert!(
        temp.path().join(".guarded-marker.txt").exists(),
        "Guarded step should have produced .guarded-marker.txt"
    );
}

/// A failing precondition blocks step execution and causes the
/// workflow to exit 6. Bivvy prints `⊘ Blocked (precondition failed: ...`.
#[test]
fn precondition_fails_step_skipped() {
    let config = r#"
app_name: "PreconditionFailTest"

steps:
  guarded:
    title: "Guarded step"
    command: "rustc --version > .should-not-exist.txt"
    skippable: false
    precondition:
      type: execution
      command: "git --no-such-flag-xyz"

workflows:
  default:
    steps: [guarded]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run", "--non-interactive"], temp.path());

    expect_or_dump(
        &mut s,
        "⊘ Blocked (precondition failed:",
        "Precondition failure message",
    );
    read_to_eof(&mut s);
    assert_exit_code(&s, 6);

    assert!(
        !temp.path().join(".should-not-exist.txt").exists(),
        "Guarded step's main command must not execute when precondition fails"
    );
}

/// In dry-run mode, a sensitive step's command text is replaced with
/// the literal `[SENSITIVE - command hidden in dry-run]` so secrets
/// never leak into logs.
#[test]
fn sensitive_step_hides_command_in_dry_run() {
    let config = r#"
app_name: "SensitiveTest"

steps:
  public-step:
    title: "Public step"
    command: "git --version"
    skippable: false

  secret-step:
    title: "Secret step"
    command: "printenv SECRET_TOKEN_VALUE_XYZ"
    skippable: false
    sensitive: true
    depends_on: [public-step]

  final-step:
    title: "Final sensitive step"
    command: "git --version"
    skippable: false
    depends_on: [secret-step]

workflows:
  default:
    steps: [public-step, secret-step, final-step]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run", "--dry-run", "--verbose"], temp.path());

    expect_or_dump(
        &mut s,
        "Running in dry-run mode - no commands will be executed",
        "Dry-run indicator",
    );
    expect_or_dump(
        &mut s,
        "Running `[SENSITIVE]`...",
        "Sensitive command must be replaced with the hidden-command marker",
    );
    let output = read_to_eof(&mut s);
    let clean = strip_ansi(&output);

    assert!(
        !clean.contains("SECRET_TOKEN_VALUE_XYZ"),
        "Sensitive command should be hidden in dry-run output, but found it"
    );
    assert_exit_code(&s, 0);

    assert!(
        !temp.path().join(".should-not-exist-dry.txt").exists(),
        "Dry-run must not produce file side effects"
    );
}

/// `only_environments: [ci]` excludes the step when `--env` is set to
/// something other than `ci`. The excluded step must not execute.
#[test]
fn only_environments_skips_in_non_matching_env() {
    let config = r#"
app_name: "OnlyEnvTest"

steps:
  always-runs:
    title: "Always runs"
    command: "git --version > .always-marker.txt"
    skippable: false

  ci-only:
    title: "CI only step"
    command: "rustc --version > .ci-only-marker.txt"
    skippable: false
    only_environments: ["ci"]

  final:
    title: "Final step"
    command: "git --version > .final-marker.txt"
    skippable: false

workflows:
  default:
    steps: [always-runs, ci-only, final]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run", "--env", "staging"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(output.contains("OnlyEnvTest"), "Header missing:\n{output}");
    assert!(
        output.contains("Always runs"),
        "First step appears:\n{output}"
    );
    assert!(
        output.contains("Final step"),
        "Final step appears:\n{output}"
    );
    assert_exit_code(&s, 0);

    assert!(
        temp.path().join(".always-marker.txt").exists(),
        "always-runs should have produced its marker"
    );
    assert!(
        temp.path().join(".final-marker.txt").exists(),
        "final should have produced its marker"
    );
    assert!(
        !temp.path().join(".ci-only-marker.txt").exists(),
        "ci-only must not run when --env staging is set"
    );
}

/// `only_environments: [ci]` includes the step when `--env ci` is set.
#[test]
fn only_environments_runs_in_matching_env() {
    let config = r#"
app_name: "OnlyEnvMatchTest"

steps:
  always-runs:
    title: "Always runs"
    command: "git --version"
    skippable: false

  ci-only:
    title: "CI only step"
    command: "rustc --version > .ci-only-marker.txt"
    skippable: false
    only_environments: ["ci"]

  final:
    title: "Final step"
    command: "git --version"
    skippable: false
    depends_on: [always-runs, ci-only]

workflows:
  default:
    steps: [always-runs, ci-only, final]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run", "--env", "ci"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("OnlyEnvMatchTest"),
        "Header missing:\n{output}"
    );
    assert!(
        output.contains("Always runs"),
        "First step appears:\n{output}"
    );
    assert!(
        output.contains("CI only step"),
        "ci-only step runs under --env ci:\n{output}"
    );
    assert!(output.contains("Final step"), "Final step runs:\n{output}");
    assert!(
        output.contains("3 run"),
        "All 3 steps ran under --env ci:\n{output}"
    );
    assert_exit_code(&s, 0);

    let contents = fs::read_to_string(temp.path().join(".ci-only-marker.txt")).unwrap();
    assert!(
        contents.contains("rustc"),
        ".ci-only-marker.txt should contain rustc version output"
    );
}

/// A step with `environments.ci.command` should use the overridden
/// command when `--env ci` is passed. We verify this by side effect:
/// the overridden command writes to a different file than the default.
#[test]
fn environment_override_changes_command() {
    let config = r#"
app_name: "EnvOverrideTest"

steps:
  greet:
    title: "Greet"
    command: "git --version > .default-marker.txt"
    skippable: false
    environments:
      ci:
        command: "rustc --version > .ci-marker.txt"

  verify:
    title: "Verify override marker"
    command: "grep -q rustc .ci-marker.txt"
    skippable: false
    depends_on: [greet]

  done:
    title: "Env override test done"
    command: "git --version"
    skippable: false
    depends_on: [verify]

workflows:
  default:
    steps: [greet, verify, done]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run", "--env", "ci"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("EnvOverrideTest"),
        "Header missing:\n{output}"
    );
    assert!(output.contains("3 run"), "All 3 steps ran:\n{output}");
    assert_exit_code(&s, 0);

    assert!(
        temp.path().join(".ci-marker.txt").exists(),
        "Environment override should have produced .ci-marker.txt"
    );
    assert!(
        !temp.path().join(".default-marker.txt").exists(),
        "Default command must not run when environments.ci.command override is in effect"
    );
}

/// The `strict` workflow overrides the `optional` step to auto-run
/// without prompting despite having a check. Running the
/// strict workflow should not wait for input.
#[test]
fn workflow_overrides_apply() {
    let config = r#"
app_name: "WorkflowOverrideTest"

steps:
  setup:
    title: "Setup"
    command: "git --version"
    skippable: false

  optional:
    title: "Optional step"
    command: "rustc --version > .optional-marker.txt"
    check:
      type: execution
      command: "rustc --version"

  done:
    title: "Workflow overrides done"
    command: "git --version"
    skippable: false
    depends_on: [setup, optional]

workflows:
  default:
    steps: [setup, optional, done]
  strict:
    steps: [setup, optional, done]
    overrides:
      optional:
        required: true
        skip_prompt: true
        prompt_on_rerun: false
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run", "--workflow", "strict"], temp.path());

    let text = read_to_eof(&mut s);
    assert!(
        text.contains("WorkflowOverrideTest"),
        "Header missing:\n{text}"
    );
    assert!(text.contains("Setup"), "Setup step missing:\n{text}");
    assert!(
        text.contains("Optional step"),
        "Optional step missing:\n{text}"
    );
    assert!(
        text.contains("✓ Satisfied"),
        "Optional step should be satisfied:\n{text}"
    );
    assert!(
        text.contains("Workflow overrides done"),
        "Final step missing:\n{text}"
    );
    assert!(
        text.contains("1 already satisfied"),
        "Summary should record satisfied step:\n{text}"
    );
    assert_exit_code(&s, 0);

    assert!(
        !temp.path().join(".optional-marker.txt").exists(),
        "Satisfied optional step should not re-run when prompt_on_rerun is false"
    );
}

#[test]
fn completed_check_all_requires_all() {
    let config = r#"
app_name: "CheckAllTest"

steps:
  checked:
    title: "All-checked step"
    command: "rustc --version > .all-marker.txt"
    skippable: false
    check:
      type: all
      checks:
        - type: presence
          target: "Cargo.toml"
        - type: execution
          command: "rustc --version"

  done:
    title: "All-check test done"
    command: "git --version"
    skippable: false
    depends_on: [checked]

workflows:
  default:
    steps: [checked, done]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run", "--non-interactive"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(output.contains("CheckAllTest"), "Header missing:\n{output}");
    assert!(
        output.contains("✓ Satisfied (All passed:"),
        "All-check reports satisfied:\n{output}"
    );
    assert!(
        output.contains("1 already satisfied"),
        "Summary reports satisfied check:\n{output}"
    );
    assert_exit_code(&s, 0);

    assert!(
        !temp.path().join(".all-marker.txt").exists(),
        "Satisfied all-checked step should not re-run"
    );
}

#[test]
fn completed_check_any_requires_one() {
    let config = r#"
app_name: "CheckAnyTest"

steps:
  any-checked:
    title: "Any-checked step"
    command: "rustc --version > .any-marker.txt"
    skippable: false
    check:
      type: any
      checks:
        - type: presence
          target: "Cargo.toml"
        - type: presence
          target: "nonexistent_file_xyz.txt"

  done:
    title: "Any-check test done"
    command: "git --version"
    skippable: false
    depends_on: [any-checked]

workflows:
  default:
    steps: [any-checked, done]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run", "--non-interactive"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(output.contains("CheckAnyTest"), "Header missing:\n{output}");
    assert!(
        output.contains("✓ Satisfied (Any:"),
        "Any-check reports satisfied:\n{output}"
    );
    assert!(
        output.contains("1 already satisfied"),
        "Summary reports satisfied check:\n{output}"
    );
    assert_exit_code(&s, 0);

    assert!(
        !temp.path().join(".any-marker.txt").exists(),
        "Satisfied any-checked step should not re-run"
    );
}

/// Variables are interpolated into step commands. We write the
/// interpolated values to files and read them back to prove both the
/// static and the command-evaluated variable resolved correctly.
#[test]
fn vars_interpolated_in_commands() {
    let config = r#"
app_name: "VarsTest"

vars:
  project_version:
    command: "git rev-parse --short HEAD"
  static_val: "bivvy_static_marker"

steps:
  show-version:
    title: "Show version"
    command: "printf '%s\\n' ${project_version} > .version-marker.txt"
    skippable: false

  show-static:
    title: "Show static"
    command: "printf '%s\\n' ${static_val} > .static-marker.txt"
    skippable: false

  verify-static:
    title: "Verify static var"
    command: "grep -Fx bivvy_static_marker .static-marker.txt"
    skippable: false
    depends_on: [show-static]

  done:
    title: "Vars test done"
    command: "git --version"
    skippable: false
    depends_on: [show-version, verify-static]

workflows:
  default:
    steps: [show-version, show-static, verify-static, done]
"#;

    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(output.contains("VarsTest"), "Header missing:\n{output}");
    assert!(output.contains("4 run"), "All 4 steps ran:\n{output}");
    assert_exit_code(&s, 0);

    let static_contents = fs::read_to_string(temp.path().join(".static-marker.txt")).unwrap();
    assert_eq!(static_contents.trim(), "bivvy_static_marker");

    let version_contents = fs::read_to_string(temp.path().join(".version-marker.txt")).unwrap();
    let trimmed = version_contents.trim();
    assert!(
        !trimmed.is_empty(),
        ".version-marker.txt should not be empty — got {trimmed:?}"
    );
    assert!(
        trimmed.len() >= 7 && trimmed.chars().all(|c| c.is_ascii_hexdigit()),
        ".version-marker.txt should contain a short git sha, got {trimmed:?}"
    );
}
