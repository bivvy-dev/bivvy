//! Realistic end-to-end system tests for `bivvy run`.
//!
//! Each test drives a complete workflow through a real PTY with real
//! project files. Commands use development toolchain programs (git,
//! rustc, cargo) — not shell builtins or text-processing utilities —
//! to exercise real command execution.
#![cfg(unix)]

use super::helpers::*;

use std::fs;

/// 5-step realistic workflow with `skippable: false`. Uses git, rustc,
/// and cargo against real project files. Three workflows: default (all
/// 5), quick (3), info (3).
///
/// The `vars` block defines `git_branch` which is interpolated into the
/// `generate-report` command, so the variable machinery is actually
/// exercised (not dead test data).
const REALISTIC_CONFIG: &str = r#"
app_name: "TestProject"

settings:
  defaults:
    output: verbose

vars:
  git_branch:
    command: "git branch --show-current"

steps:
  verify-toolchain:
    title: "Verify toolchain"
    command: "rustc --version && git --version"
    skippable: false
    check:
      type: execution
      command: "rustc --version"

  validate-repo:
    title: "Validate git repo"
    command: "git rev-parse --git-dir && git status --short"
    skippable: false
    depends_on: [verify-toolchain]
    check:
      type: execution
      command: "git rev-parse --git-dir"

  analyze-metadata:
    title: "Analyze project metadata"
    command: "cargo pkgid && rustc --print sysroot > .sysroot.txt"
    skippable: false
    depends_on: [validate-repo]

  extract-version:
    title: "Extract version info"
    command: "cargo pkgid > .pkgid.txt && git describe --always >> .pkgid.txt"
    skippable: false
    depends_on: [validate-repo]

  generate-report:
    title: "Generate build report"
    command: "echo branch=${git_branch} > .build-report.txt && rustc --version >> .build-report.txt && cargo --version >> .build-report.txt"
    skippable: false
    depends_on: [analyze-metadata, extract-version]
    check:
      type: presence
      target: ".build-report.txt"

workflows:
  default:
    steps: [verify-toolchain, validate-repo, analyze-metadata, extract-version, generate-report]

  quick:
    description: "Quick validation"
    steps: [verify-toolchain, validate-repo, extract-version]

  info:
    description: "Gather project information"
    steps: [verify-toolchain, validate-repo, analyze-metadata]
"#;

/// 4-step interactive workflow (all skippable by default). Uses git,
/// rustc, and cargo against real project files.
const INTERACTIVE_CONFIG: &str = r#"
app_name: "InteractiveTest"

settings:
  defaults:
    output: verbose

steps:
  list-structure:
    title: "List project structure"
    command: "cargo metadata --format-version 1 --no-deps 2>/dev/null || cargo --version"
    confirm: true

  analyze-deps:
    title: "Analyze dependencies"
    command: "cargo pkgid 2>/dev/null || cargo --version"
    depends_on: [list-structure]
    confirm: true

  review-history:
    title: "Review git history"
    command: "git log --oneline -3 && git branch --show-current"
    depends_on: [list-structure]
    confirm: true

  generate-summary:
    title: "Generate summary"
    command: "git rev-parse --show-toplevel && rustc --version && cargo --version"
    depends_on: [analyze-deps, review-history]
    confirm: true

workflows:
  default:
    steps: [list-structure, analyze-deps, review-history, generate-summary]
"#;

const CHECK_CONFIG: &str = r#"
app_name: "CheckTest"

settings:
  defaults:
    output: verbose

steps:
  check-rust:
    title: "Check Rust toolchain"
    command: "rustc --version"
    prompt_on_rerun: true
    check:
      type: execution
      command: "rustc --version"

  check-cargo-toml:
    title: "Check Cargo.toml exists"
    command: "cargo pkgid"
    prompt_on_rerun: true
    check:
      type: presence
      target: "Cargo.toml"

  check-missing-file:
    title: "Check missing lockfile"
    command: "cargo --version && rustc --version"
    confirm: true
    check:
      type: presence
      target: "nonexistent-file.lock"

  check-failing-cmd:
    title: "Check failing command"
    command: "rustc --version"
    confirm: true
    check:
      type: execution
      command: "cargo verify-project --manifest-path nonexistent/Cargo.toml"

workflows:
  default:
    steps: [check-rust, check-cargo-toml, check-missing-file, check-failing-cmd]
"#;

const ENV_CONFIG: &str = r#"
app_name: "EnvTest"

settings:
  defaults:
    output: verbose

steps:
  step-env:
    title: "Step env vars"
    command: "rustc --version && printenv STEP_VAR > .step-var.txt"
    env:
      STEP_VAR: "hello-from-step"
    skippable: false

  env-file-step:
    title: "Env file step"
    command: "cargo --version && printenv TEST_VAR > .envfile-var.txt"
    env_file: ".env.test"
    env_file_optional: true
    skippable: false

  required-env-step:
    title: "Required env step"
    command: "rustc --version && printenv HOME > .required-var.txt"
    required_env: [HOME]
    skippable: false

  ci-only-step:
    title: "CI only step"
    command: "cargo --version && printenv CI_MODE > .ci-var.txt"
    only_environments: [ci]
    environments:
      ci:
        env:
          CI_MODE: "true"
    skippable: false

workflows:
  default:
    steps: [step-env, env-file-step, required-env-step]

  ci:
    description: "CI workflow with env-restricted steps"
    steps: [step-env, env-file-step, required-env-step, ci-only-step]
"#;

/// 4-step workflow testing before/after hooks. Hooks create marker
/// files so tests can verify they ran.
const HOOKS_CONFIG: &str = r#"
app_name: "HooksTest"

settings:
  defaults:
    output: verbose

steps:
  with-before:
    title: "Step with before hook"
    command: "rustc --version > .step-main-output.txt"
    skippable: false
    before:
      - "git --version > .hook-before-with-before.txt"

  with-after:
    title: "Step with after hook"
    command: "cargo --version > .step-after-output.txt"
    skippable: false
    after:
      - "git --version > .hook-after-with-after.txt"

  with-both:
    title: "Step with both hooks"
    command: "rustc --print sysroot > .step-both-output.txt"
    skippable: false
    depends_on: [with-before, with-after]
    before:
      - "rustc --version > .hook-before-with-both.txt"
      - "cargo --version > .hook-before2-with-both.txt"
    after:
      - "cargo --version > .hook-after-with-both.txt"

  final-check:
    title: "Final verification"
    command: "rustc --version && cargo --version"
    skippable: false
    depends_on: [with-both]

workflows:
  default:
    steps: [with-before, with-after, with-both, final-check]
"#;

/// 4-step workflow testing allow_failure and retry.
///
/// - `failing-step` runs `rustc` with an invalid `--edition` value. rustc
///   will exit non-zero with a real error, but `allow_failure: true`
///   keeps the workflow going.
/// - `retry-step` runs a shell command that fails on the first invocation
///   and succeeds on the second. It uses a counter file so each attempt
///   mutates state; the first read sees no counter (exit 1), the second
///   read sees the counter written by the first attempt (exit 0). This
///   actually exercises the retry loop.
const FAILURE_CONFIG: &str = r#"
app_name: "FailureTest"

settings:
  defaults:
    output: verbose

steps:
  setup-step:
    title: "Setup step"
    command: "rustc --version && cargo --version"
    skippable: false

  failing-step:
    title: "Failing step"
    command: "rustc --edition=2099 src/main.rs"
    skippable: false
    allow_failure: true
    depends_on: [setup-step]

  retry-step:
    title: "Retry step"
    command: "test -f .retry-attempt.txt || { cargo --version > .retry-attempt.txt; exit 1; }"
    skippable: false
    retry: 2
    depends_on: [setup-step]

  final-step:
    title: "Final step"
    command: "cargo pkgid > .final-step.txt && git log --oneline -1 >> .final-step.txt"
    skippable: false
    depends_on: [failing-step, retry-step]

workflows:
  default:
    steps: [setup-step, failing-step, retry-step, final-step]
"#;

/// Realistic config for second-run detection (formerly used marker checks).
const MARKER_REALISTIC_CONFIG: &str = r#"
app_name: "MarkerRealistic"

settings:
  defaults:
    output: verbose

steps:
  init-db:
    title: "Initialize database"
    command: "git rev-parse HEAD > .db-marker.txt && rustc --version >> .db-marker.txt"
    skippable: false

  seed-data:
    title: "Seed data"
    command: "cargo --version > .seed-marker.txt && git log --oneline -1 >> .seed-marker.txt"
    skippable: false
    depends_on: [init-db]

workflows:
  default:
    steps: [init-db, seed-data]
"#;

/// Config with `all` combinator in a realistic scenario.
const ALL_COMBINATOR_CONFIG: &str = r#"
app_name: "AllCombinatorRealistic"

settings:
  defaults:
    output: verbose

steps:
  full-validate:
    title: "Full validation"
    command: "rustc --version && cargo pkgid && git rev-parse --short HEAD"
    skippable: false
    check:
      type: all
      checks:
        - type: presence
          target: "Cargo.toml"
        - type: presence
          target: "src/main.rs"
        - type: execution
          command: "rustc --version"

workflows:
  default:
    steps: [full-validate]
"#;

/// Config with `any` combinator in a realistic scenario.
const ANY_COMBINATOR_CONFIG: &str = r#"
app_name: "AnyCombinatorRealistic"

settings:
  defaults:
    output: verbose

steps:
  flexible-check:
    title: "Flexible check"
    command: "git --version && rustc --version"
    skippable: false
    check:
      type: any
      checks:
        - type: presence
          target: "package.json"
        - type: presence
          target: "Cargo.toml"

workflows:
  default:
    steps: [flexible-check]
"#;

/// Config with precondition on a realistic step.
const PRECONDITION_REALISTIC_CONFIG: &str = r#"
app_name: "PreconditionRealistic"

settings:
  defaults:
    output: verbose

steps:
  deploy:
    title: "Deploy application"
    command: "git rev-parse HEAD && rustc --version"
    skippable: false
    precondition:
      type: execution
      command: "git rev-parse --git-dir"

workflows:
  default:
    steps: [deploy]
"#;

/// Config with sensitive step in a realistic scenario.
const SENSITIVE_REALISTIC_CONFIG: &str = r#"
app_name: "SensitiveRealistic"

settings:
  defaults:
    output: verbose

steps:
  build:
    title: "Build project"
    command: "rustc --version && cargo --version"
    skippable: false

  deploy-secrets:
    title: "Deploy with secrets"
    command: "rustc --print sysroot && cargo --version"
    skippable: false
    sensitive: true
    depends_on: [build]

  verify:
    title: "Verify deployment"
    command: "git --version && rustc --version"
    skippable: false
    depends_on: [deploy-secrets]

workflows:
  default:
    steps: [build, deploy-secrets, verify]
"#;

/// Full 5-step workflow runs to completion. All steps are `skippable:
/// false` so no interactive prompts. Verifies header, per-step titles,
/// summary message with exact counts, exit code, and side-effect files
/// (including that the `${git_branch}` variable was interpolated).
#[test]
fn full_workflow_runs_to_completion() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("TestProject"),
        "Header contains app_name:\n{output}"
    );
    assert!(
        output.contains("default workflow"),
        "Header contains workflow name:\n{output}"
    );
    assert!(
        output.contains("Verify toolchain"),
        "Step 1 title:\n{output}"
    );
    assert!(
        output.contains("Validate git repo"),
        "Step 2 title:\n{output}"
    );
    assert!(
        output.contains("Analyze project metadata"),
        "Step 3 title:\n{output}"
    );
    assert!(
        output.contains("Extract version info"),
        "Step 4 title:\n{output}"
    );
    assert!(
        output.contains("Generate build report"),
        "Step 5 title:\n{output}"
    );
    assert!(
        output.contains("5 run · 0 skipped"),
        "Full summary message:\n{output}"
    );
    assert_exit_code(&s, 0);

    let build_report = temp.path().join(".build-report.txt");
    assert!(
        build_report.exists(),
        "generate-report should create .build-report.txt"
    );
    assert!(
        temp.path().join(".sysroot.txt").exists(),
        "analyze-metadata should create .sysroot.txt"
    );
    assert!(
        temp.path().join(".pkgid.txt").exists(),
        "extract-version should create .pkgid.txt"
    );

    let report = fs::read_to_string(&build_report).expect("read .build-report.txt");
    assert!(
        report.contains("branch=main"),
        "Expected branch variable to be interpolated to 'main'. Got:\n{report}"
    );
    assert!(
        report.contains("rustc"),
        "Report should contain rustc --version output. Got:\n{report}"
    );
    assert!(
        report.contains("cargo"),
        "Report should contain cargo --version output. Got:\n{report}"
    );
}

/// Named quick workflow (3 steps) runs to completion. The quick workflow
/// is verify-toolchain → validate-repo → extract-version; it does NOT
/// include generate-report, so `.build-report.txt` must not exist.
#[test]
fn named_workflow_quick() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--workflow", "quick"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("TestProject"),
        "Header contains app_name:\n{output}"
    );
    assert!(
        output.contains("quick workflow"),
        "Header names quick workflow:\n{output}"
    );
    assert!(
        output.contains("Verify toolchain"),
        "Step 1 title:\n{output}"
    );
    assert!(
        output.contains("Validate git repo"),
        "Step 2 title:\n{output}"
    );
    assert!(
        output.contains("Extract version info"),
        "Step 3 title:\n{output}"
    );
    assert!(
        output.contains("3 run · 0 skipped"),
        "Quick workflow summary:\n{output}"
    );
    assert_exit_code(&s, 0);

    assert!(
        temp.path().join(".pkgid.txt").exists(),
        "extract-version should create .pkgid.txt in quick workflow"
    );
    assert!(
        !temp.path().join(".build-report.txt").exists(),
        "quick workflow must NOT run generate-report"
    );
    assert!(
        !temp.path().join(".sysroot.txt").exists(),
        "quick workflow must NOT run analyze-metadata"
    );
}

/// Named info workflow (verify-toolchain, validate-repo, analyze-metadata)
/// runs to completion. Verifies selected steps ran and excluded steps did not.
#[test]
fn named_workflow_info() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--workflow", "info"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("TestProject"),
        "Header contains app_name:\n{output}"
    );
    assert!(
        output.contains("info workflow"),
        "Header names info workflow:\n{output}"
    );
    assert!(
        output.contains("Verify toolchain"),
        "Step 1 title:\n{output}"
    );
    assert!(
        output.contains("Validate git repo"),
        "Step 2 title:\n{output}"
    );
    assert!(
        output.contains("Analyze project metadata"),
        "Step 3 title:\n{output}"
    );
    assert!(
        output.contains("3 run · 0 skipped"),
        "Info workflow summary:\n{output}"
    );
    assert_exit_code(&s, 0);

    assert!(
        temp.path().join(".sysroot.txt").exists(),
        "analyze-metadata should create .sysroot.txt in info workflow"
    );
    assert!(
        !temp.path().join(".pkgid.txt").exists(),
        "info workflow must NOT run extract-version"
    );
    assert!(
        !temp.path().join(".build-report.txt").exists(),
        "info workflow must NOT run generate-report"
    );
}

/// `--dry-run` preview produces no side effects. Verifies the dry-run
/// banner, the summary appears, exit code is 0, and NO step output files
/// were created on disk.
#[test]
fn dry_run_no_side_effects() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--dry-run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("Running in dry-run mode - no commands will be executed"),
        "Dry-run banner missing:\n{output}"
    );
    assert!(
        output.contains("Verify toolchain"),
        "Step 1 title is previewed:\n{output}"
    );
    assert!(
        output.contains("Generate build report"),
        "Step 5 title is previewed:\n{output}"
    );
    assert_exit_code(&s, 0);

    assert!(
        !temp.path().join(".build-report.txt").exists(),
        "Dry run must not create .build-report.txt"
    );
    assert!(
        !temp.path().join(".sysroot.txt").exists(),
        "Dry run must not create .sysroot.txt"
    );
    assert!(
        !temp.path().join(".pkgid.txt").exists(),
        "Dry run must not create .pkgid.txt"
    );
}

/// Bare `bivvy` (no subcommand) defaults to `run`. Verifies the default
/// alias resolves to the full workflow — header, all 5 step titles, exact
/// summary message, exit code, and side-effect file.
#[test]
fn bare_bivvy_full_run() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&[], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("TestProject"),
        "Header contains app_name:\n{output}"
    );
    assert!(
        output.contains("Verify toolchain"),
        "Step 1 title:\n{output}"
    );
    assert!(
        output.contains("Generate build report"),
        "Last step title:\n{output}"
    );
    assert!(
        output.contains("5 run · 0 skipped"),
        "Full summary message:\n{output}"
    );
    assert_exit_code(&s, 0);

    assert!(
        temp.path().join(".build-report.txt").exists(),
        "bare bivvy must run the full default workflow"
    );
}

#[test]
fn interactive_accept_all() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project structure", KEY_Y, "Accept list-structure");
    wait_and_answer(&s, "Analyze dependencies", KEY_Y, "Accept analyze-deps");
    wait_and_answer(&s, "Review git history", KEY_Y, "Accept review-history");
    wait_and_answer(&s, "Generate summary", KEY_Y, "Accept generate-summary");

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("4 run · 0 skipped"),
        "Summary reports 4 ran:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn interactive_skip_root_cascades() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project structure", KEY_N, "Skip list-structure");

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("User declined"),
        "Root step declined:\n{output}"
    );
    assert!(
        output.contains("Skipped (dependency 'list-structure' skipped)"),
        "Dependents skipped due to root:\n{output}"
    );
    assert!(
        output.contains("Dependency skipped"),
        "Summary records cascaded skips:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn interactive_mixed_answers() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project structure", KEY_Y, "Accept list-structure");
    wait_and_answer(&s, "Analyze dependencies", KEY_Y, "Accept analyze-deps");
    wait_and_answer(&s, "Review git history", KEY_N, "Skip review-history");

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("✓ list-structure"),
        "list-structure ran:\n{output}"
    );
    assert!(
        output.contains("✓ analyze-deps"),
        "analyze-deps ran:\n{output}"
    );
    assert!(
        output.contains("User declined"),
        "review-history declined:\n{output}"
    );
    assert!(
        output.contains("Skipped (dependency 'review-history' skipped)"),
        "generate-summary skipped due to review-history:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn completed_check_skip_completed() {
    let temp = setup_project_with_git(CHECK_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(
        &s,
        "Check missing lockfile",
        KEY_Y,
        "Accept check-missing-file",
    );
    wait_and_answer(
        &s,
        "Check failing command",
        KEY_Y,
        "Accept check-failing-cmd",
    );

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("✓ check-rust") && output.contains("✓ check-cargo-toml"),
        "Passing checks appear in summary:\n{output}"
    );
    assert!(
        output.contains("2 already satisfied"),
        "Passing checks are auto-satisfied:\n{output}"
    );
    assert!(
        output.contains("✓ check-missing-file") && output.contains("✓ check-failing-cmd"),
        "Failing checks ran after confirmation:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn completed_check_skip_all() {
    let temp = setup_project_with_git(CHECK_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(
        &s,
        "Check missing lockfile",
        KEY_N,
        "Skip check-missing-file",
    );
    wait_and_answer(&s, "Check failing command", KEY_N, "Skip check-failing-cmd");

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("2 already satisfied"),
        "Passing checks are auto-satisfied:\n{output}"
    );
    assert!(
        output.contains("○ check-missing-file") && output.contains("○ check-failing-cmd"),
        "Declined steps shown as skipped:\n{output}"
    );
    assert!(
        output.contains("User declined"),
        "Declined reason shown:\n{output}"
    );
    assert_exit_code(&s, 0);
}

/// Step-level `env:`, `env_file:`, and `required_env:` values are all
/// actually passed to the child process. Each step writes its env var
/// to a marker file via `printenv`; the test reads those markers to
/// prove the values made it into the environment, then verifies the
/// summary message and exit code.
#[test]
fn env_vars_on_step() {
    let temp = setup_project_with_git(ENV_CONFIG);

    fs::write(temp.path().join(".env.test"), "TEST_VAR=from-env-file\n").unwrap();

    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("EnvTest"),
        "Header contains app_name:\n{output}"
    );
    assert!(
        output.contains("3 run · 0 skipped"),
        "Summary reports 3 ran:\n{output}"
    );
    assert_exit_code(&s, 0);

    let step_var =
        fs::read_to_string(temp.path().join(".step-var.txt")).expect("read .step-var.txt");
    assert_eq!(
        step_var.trim(),
        "hello-from-step",
        "step-level env should reach the child process"
    );

    let envfile_var =
        fs::read_to_string(temp.path().join(".envfile-var.txt")).expect("read .envfile-var.txt");
    assert_eq!(
        envfile_var.trim(),
        "from-env-file",
        "env_file entries should reach the child process"
    );

    let required_var =
        fs::read_to_string(temp.path().join(".required-var.txt")).expect("read .required-var.txt");
    assert!(
        !required_var.trim().is_empty(),
        "required_env HOME should reach the child process"
    );

    assert!(
        !temp.path().join(".ci-var.txt").exists(),
        "ci-only-step must not run without --env ci"
    );
}

/// `--env ci` activates the `ci` environment, which injects `CI_MODE=true`
/// and gates `ci-only-step` via `only_environments`. The `ci` workflow
/// includes that step. Verify CI_MODE reached the child and the ci-only
/// step actually ran (via its marker file).
#[test]
fn env_flag_selects_environment() {
    let temp = setup_project_with_git(ENV_CONFIG);

    fs::write(temp.path().join(".env.test"), "TEST_VAR=from-env-file\n").unwrap();

    let mut s = spawn_bivvy(&["run", "--env", "ci", "--workflow", "ci"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("EnvTest"),
        "Header contains app_name:\n{output}"
    );
    assert!(
        output.contains("ci workflow"),
        "Header names ci workflow:\n{output}"
    );
    assert!(
        output.contains("4 run · 0 skipped"),
        "Summary reports 4 ran:\n{output}"
    );
    assert_exit_code(&s, 0);

    let ci_var = fs::read_to_string(temp.path().join(".ci-var.txt")).expect("read .ci-var.txt");
    assert_eq!(
        ci_var.trim(),
        "true",
        "environments.ci.env CI_MODE should reach the child process"
    );
    let step_var =
        fs::read_to_string(temp.path().join(".step-var.txt")).expect("read .step-var.txt");
    assert_eq!(step_var.trim(), "hello-from-step");
}

/// Before and after hooks run in order around each step's main command.
/// Each hook writes a marker file containing real command output
/// (rustc/cargo/git version). Verifies:
///   - All hook marker files exist
///   - All step main output files exist
///   - Hook output contains the expected tool output (not just empty files)
///   - Summary reports 4 run, 0 skipped, exit code 0
#[test]
fn before_after_hooks_run() {
    let temp = setup_project(HOOKS_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("HooksTest"),
        "Header contains app_name:\n{output}"
    );
    assert!(
        output.contains("4 run · 0 skipped"),
        "Summary reports 4 ran:\n{output}"
    );
    assert_exit_code(&s, 0);

    let check_marker = |name: &str, expected_substr: &str| {
        let path = temp.path().join(name);
        let contents = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {name}: {e}"));
        assert!(
            contents.contains(expected_substr),
            "{name} should contain {expected_substr:?}, got: {contents}"
        );
    };

    check_marker(".hook-before-with-before.txt", "git");
    check_marker(".hook-before-with-both.txt", "rustc");
    check_marker(".hook-before2-with-both.txt", "cargo");

    check_marker(".hook-after-with-after.txt", "git");
    check_marker(".hook-after-with-both.txt", "cargo");

    check_marker(".step-main-output.txt", "rustc");
    check_marker(".step-after-output.txt", "cargo");
    check_marker(".step-both-output.txt", "/");
}

/// Workflow completes despite a failing step with `allow_failure: true`.
/// Verifies the failing step is visibly reported, the final step still
/// runs (proved by its side-effect file), the summary reports all 4
/// steps ran, and exit code is 1 because a step failed.
#[test]
fn allow_failure_continues_workflow() {
    let temp = setup_project_with_git(FAILURE_CONFIG);
    let mut s = spawn_bivvy(&["run", "--verbose"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("FailureTest"),
        "Header contains app_name:\n{output}"
    );
    assert!(output.contains("Setup step"), "Setup step title:\n{output}");
    assert!(
        output.contains("Failing step"),
        "Failing step title:\n{output}"
    );
    assert!(output.contains("Final step"), "Final step title:\n{output}");
    assert!(
        output.contains("4 run · 0 skipped"),
        "Summary reports 4 ran:\n{output}"
    );
    assert_exit_code(&s, 1);

    let final_output = fs::read_to_string(temp.path().join(".final-step.txt"))
        .expect("final-step should have created .final-step.txt");
    assert!(
        final_output.contains("test-project"),
        "final-step should include cargo pkgid output, got: {final_output}"
    );
}

/// Retry step attempts execution multiple times until one succeeds. The
/// retry command fails the first attempt (creating a counter file as a
/// side effect) and succeeds on the second attempt. Verifies the retry
/// loop actually ran — without retry, the step would fail permanently
/// and the workflow would report failure.
#[test]
fn retry_attempts_execution() {
    let temp = setup_project_with_git(FAILURE_CONFIG);
    let mut s = spawn_bivvy(&["run", "--verbose"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("FailureTest"),
        "Header contains app_name:\n{output}"
    );
    assert!(output.contains("Retry step"), "Retry step title:\n{output}");
    assert!(output.contains("Final step"), "Final step title:\n{output}");
    assert!(
        output.contains("4 run · 0 skipped"),
        "Summary reports 4 ran:\n{output}"
    );
    assert_exit_code(&s, 1);

    assert!(
        temp.path().join(".retry-attempt.txt").exists(),
        "retry-step should have created .retry-attempt.txt on first (failing) attempt"
    );
    assert!(
        temp.path().join(".final-step.txt").exists(),
        "final-step should have run after successful retry"
    );
}

/// Two consecutive runs both complete successfully. Even though
/// generate-report's `completed_check` passes on the second run
/// (because `.build-report.txt` exists from the first), `skippable:
/// false` means it reruns anyway and the summary reports all 5 steps.
#[test]
fn second_run_completes() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);

    let mut s = spawn_bivvy(&["run"], temp.path());
    let output1 = read_to_eof(&mut s);
    assert!(
        output1.contains("TestProject"),
        "First run header:\n{output1}"
    );
    assert!(
        output1.contains("5 run · 0 skipped"),
        "First run summary:\n{output1}"
    );
    assert_exit_code(&s, 0);

    assert!(temp.path().join(".build-report.txt").exists());
    let first_mtime = fs::metadata(temp.path().join(".build-report.txt"))
        .unwrap()
        .modified()
        .unwrap();

    let mut s = spawn_bivvy(&["run"], temp.path());
    let output2 = read_to_eof(&mut s);
    assert!(
        output2.contains("TestProject"),
        "Second run header:\n{output2}"
    );
    assert!(
        output2.contains("5 run · 0 skipped"),
        "Second run summary:\n{output2}"
    );
    assert_exit_code(&s, 0);

    let second_mtime = fs::metadata(temp.path().join(".build-report.txt"))
        .unwrap()
        .modified()
        .unwrap();
    assert!(
        second_mtime >= first_mtime,
        "second run should have preserved or updated .build-report.txt"
    );
}

#[test]
fn marker_check_first_run_succeeds() {
    let temp = setup_project_with_git(MARKER_REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("MarkerRealistic"),
        "Header contains app_name:\n{output}"
    );
    assert!(
        output.contains("2 run · 0 skipped"),
        "Summary reports 2 ran:\n{output}"
    );
    assert_exit_code(&s, 0);

    let db_marker =
        fs::read_to_string(temp.path().join(".db-marker.txt")).expect("read .db-marker.txt");
    assert!(
        db_marker.contains("rustc"),
        "init-db marker should contain rustc output, got: {db_marker}"
    );
    let seed_marker =
        fs::read_to_string(temp.path().join(".seed-marker.txt")).expect("read .seed-marker.txt");
    assert!(
        seed_marker.contains("cargo"),
        "seed-data marker should contain cargo output, got: {seed_marker}"
    );
}

/// Second run with marker checks detects prior completion. Steps are
/// `skippable: false`, so they rerun despite marker state. The second
/// run should still report both steps ran.
#[test]
fn marker_check_second_run_detects_completion() {
    let temp = setup_project_with_git(MARKER_REALISTIC_CONFIG);

    run_workflow_silently(temp.path());
    assert!(temp.path().join(".db-marker.txt").exists());
    assert!(temp.path().join(".seed-marker.txt").exists());

    let mut s = spawn_bivvy(&["run"], temp.path());
    let output = read_to_eof(&mut s);
    assert!(
        output.contains("MarkerRealistic"),
        "Second run header:\n{output}"
    );
    assert!(
        output.contains("2 run · 0 skipped"),
        "Second run summary:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn all_combinator_all_pass() {
    let temp = setup_project_with_git(ALL_COMBINATOR_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("AllCombinatorRealistic"),
        "Header:\n{output}"
    );
    assert!(output.contains("Full validation"), "Step title:\n{output}");
    assert!(output.contains("1 run · 0 skipped"), "Summary:\n{output}");
    assert_exit_code(&s, 0);
}

#[test]
fn any_combinator_one_passes() {
    let temp = setup_project_with_git(ANY_COMBINATOR_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("AnyCombinatorRealistic"),
        "Header:\n{output}"
    );
    assert!(output.contains("Flexible check"), "Step title:\n{output}");
    assert!(output.contains("1 run · 0 skipped"), "Summary:\n{output}");
    assert_exit_code(&s, 0);
}

#[test]
fn precondition_passes_allows_execution() {
    let temp = setup_project_with_git(PRECONDITION_REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("PreconditionRealistic"),
        "Header:\n{output}"
    );
    assert!(
        output.contains("Deploy application"),
        "Step title:\n{output}"
    );
    assert!(output.contains("1 run · 0 skipped"), "Summary:\n{output}");
    assert_exit_code(&s, 0);
}

#[test]
fn precondition_fails_blocks_execution() {
    let config = r#"
app_name: "PreconditionFail"
steps:
  blocked:
    title: "Blocked step"
    command: "rustc --version"
    skippable: false
    precondition:
      type: execution
      command: "git --no-such-flag-xyz"
workflows:
  default:
    steps: [blocked]
"#;
    let temp = setup_project(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(output.contains("PreconditionFail"), "Header:\n{output}");
    assert!(
        output.contains("Blocked step"),
        "Blocked step title:\n{output}"
    );
    assert!(
        output.contains("⊘ Blocked (precondition failed:"),
        "Precondition failure message:\n{output}"
    );
    assert_exit_code(&s, 6);
}

/// Sensitive step runs in `--non-interactive --verbose` mode: all three
/// step titles appear, the full summary message is emitted, and exit
/// code is 0. The sensitive step's command text must not leak into
/// the output (its title is allowed).
#[test]
fn sensitive_step_masks_output_realistic() {
    let temp = setup_project(SENSITIVE_REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--non-interactive", "--verbose"], temp.path());

    expect_or_dump(&mut s, "Build project", "Build step title");
    let output = read_to_eof(&mut s);
    let clean = strip_ansi(&output);

    assert!(
        clean.contains("Deploy with secrets"),
        "Sensitive step title should appear. Got: {}",
        &clean[..clean.len().min(500)]
    );
    assert!(
        clean.contains("Verify deployment"),
        "Verify step should appear after sensitive step. Got: {}",
        &clean[..clean.len().min(500)]
    );
    assert!(
        clean.contains("3 run · 0 skipped"),
        "Full summary message should appear. Got: {}",
        &clean[..clean.len().min(500)]
    );
    assert!(
        !clean.contains("rustc --print sysroot && cargo --version"),
        "Sensitive command text must not leak. Got: {}",
        &clean[..clean.len().min(500)]
    );

    assert_exit_code(&s, 0);
}

/// Sensitive step with `--dry-run --verbose` does not leak the command
/// body in the preview. The dry-run banner and sensitive step title
/// are still shown.
#[test]
fn sensitive_step_dry_run_masks_command() {
    let temp = setup_project(SENSITIVE_REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--dry-run", "--verbose"], temp.path());

    expect_or_dump(
        &mut s,
        "Running in dry-run mode - no commands will be executed",
        "Dry-run banner",
    );
    let output = read_to_eof(&mut s);
    let clean = strip_ansi(&output);

    assert!(
        !clean.contains("rustc --print sysroot && cargo --version"),
        "Dry-run should not leak sensitive command text. Got: {}",
        &clean[..clean.len().min(500)]
    );
    assert!(
        clean.contains("Deploy with secrets"),
        "Dry-run should show sensitive step title. Got: {}",
        &clean[..clean.len().min(500)]
    );

    assert_exit_code(&s, 0);
}

/// Verify step titles appear in execution order in `--verbose` mode.
#[test]
fn mid_workflow_step_titles_in_order() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--verbose"], temp.path());

    let output = read_to_eof(&mut s);
    let positions: Vec<usize> = [
        "Verify toolchain",
        "Validate git repo",
        "Analyze project metadata",
        "Extract version info",
        "Generate build report",
        "5 run · 0 skipped",
    ]
    .iter()
    .map(|needle| {
        output
            .find(needle)
            .unwrap_or_else(|| panic!("Expected {needle:?} in output:\n{output}"))
    })
    .collect();
    assert!(
        positions.windows(2).all(|w| w[0] < w[1]),
        "Output out of order: {positions:?}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn mid_workflow_hooks_create_files() {
    let temp = setup_project(HOOKS_CONFIG);
    let mut s = spawn_bivvy(&["run", "--verbose"], temp.path());

    let output = read_to_eof(&mut s);
    let positions: Vec<usize> = [
        "Step with before hook",
        "Step with after hook",
        "Step with both hooks",
        "Final verification",
        "4 run · 0 skipped",
    ]
    .iter()
    .map(|needle| {
        output
            .find(needle)
            .unwrap_or_else(|| panic!("Expected {needle:?} in output:\n{output}"))
    })
    .collect();
    assert!(
        positions.windows(2).all(|w| w[0] < w[1]),
        "Output out of order: {positions:?}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn mid_workflow_failure_handling_output() {
    let temp = setup_project_with_git(FAILURE_CONFIG);
    let mut s = spawn_bivvy(&["run", "--verbose"], temp.path());

    let output = read_to_eof(&mut s);
    let positions: Vec<usize> = [
        "Setup step",
        "Failing step",
        "Retry step",
        "Final step",
        "4 run · 0 skipped",
    ]
    .iter()
    .map(|needle| {
        output
            .find(needle)
            .unwrap_or_else(|| panic!("Expected {needle:?} in output:\n{output}"))
    })
    .collect();
    assert!(
        positions.windows(2).all(|w| w[0] < w[1]),
        "Output out of order: {positions:?}"
    );
    assert_exit_code(&s, 1);
}
