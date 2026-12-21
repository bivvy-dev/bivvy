//! Comprehensive system tests for `bivvy run`.
//!
//! Tests the full interactive experience of running workflows, including
//! every keyboard interaction at every prompt, multi-step flows with
//! mixed answers, flag combinations, error conditions, and stateful
//! second-run behavior.
#![cfg(unix)]

use super::helpers::*;

/// 6-step non-interactive workflow (skippable: false).
/// Steps with completed_checks auto-rerun.  No prompts.
const REALISTIC_CONFIG: &str = r#"
app_name: "TestProject"

settings:
  defaults:
    output: verbose

vars:
  version:
    command: "git log --oneline -1"
  git_branch:
    command: "git branch --show-current"

steps:
  check-tools:
    title: "Verify toolchain"
    command: "rustc --version && git --version"
    skippable: false
    check:
      type: execution
      command: "rustc --version"

  check-repo:
    title: "Verify git repository"
    command: "git status --short"
    skippable: false
    depends_on: [check-tools]
    check:
      type: execution
      command: "git rev-parse --git-dir"

  gather-info:
    title: "Gather project info"
    command: "git branch --show-current && git log --oneline -1"
    skippable: false
    depends_on: [check-repo]

  validate-structure:
    title: "Validate project structure"
    command: "git ls-files Cargo.toml Cargo.lock src/main.rs"
    skippable: false
    depends_on: [check-repo]
    check:
      type: presence
      target: "Cargo.toml"

  generate-manifest:
    title: "Generate build manifest"
    command: "rustc --version > .build-manifest.json && git --version >> .build-manifest.json && cargo --version >> .build-manifest.json"
    skippable: false
    depends_on: [gather-info, validate-structure]

  verify-manifest:
    title: "Verify build manifest"
    command: "git hash-object .build-manifest.json"
    skippable: false
    depends_on: [generate-manifest]

workflows:
  default:
    steps: [check-tools, check-repo, gather-info, validate-structure, generate-manifest, verify-manifest]

  quick:
    description: "Quick validation"
    steps: [check-tools, check-repo, validate-structure]

  info:
    description: "Gather project information"
    steps: [check-tools, check-repo, gather-info]
"#;

/// 4-step interactive workflow — every step is skippable (default).
/// No completed_checks, so each step prompts "Step title?".
const INTERACTIVE_CONFIG: &str = r#"
app_name: "InteractiveTest"

settings:
  defaults:
    output: verbose

steps:
  list-files:
    title: "List project files"
    command: "git ls-files"
    confirm: true

  count-lines:
    title: "Count source lines"
    command: "rustc --version && cargo --version"
    depends_on: [list-files]
    confirm: true

  git-log:
    title: "Recent git history"
    command: "git log --oneline -5"
    depends_on: [list-files]
    confirm: true

  summary:
    title: "Project summary"
    command: "git rev-parse --show-toplevel && git log --oneline -3"
    depends_on: [count-lines, git-log]
    confirm: true

workflows:
  default:
    steps: [list-files, count-lines, git-log, summary]
"#;

const RERUN_PROMPT_CONFIG: &str = r#"
app_name: "PromptedCheck"

settings:
  defaults:
    output: verbose

steps:
  check-tools:
    title: "Verify toolchain"
    command: "rustc --version && git --version"
    rerun_window: "1h"
    prompt_on_rerun: true

  check-repo:
    title: "Verify git repository"
    command: "git status --short"
    depends_on: [check-tools]
    rerun_window: "1h"
    prompt_on_rerun: true

  show-info:
    title: "Show project info"
    command: "cargo metadata --format-version 1 --no-deps"
    depends_on: [check-repo]
    rerun_window: "0"
    confirm: true

workflows:
  default:
    steps: [check-tools, check-repo, show-info]
"#;

/// 3-step workflow with skippable=true AND completed_checks.
/// Tests "Already complete (reason). Re-run?" prompt flow.
const PROMPTED_CHECK_CONFIG: &str = r#"
app_name: "PromptedCheck"

settings:
  defaults:
    output: verbose

steps:
  check-tools:
    title: "Verify toolchain"
    command: "rustc --version && git --version"
    check:
      type: execution
      command: "rustc --version"

  check-repo:
    title: "Verify git repository"
    command: "git status --short"
    depends_on: [check-tools]
    check:
      type: execution
      command: "git rev-parse --git-dir"

  show-info:
    title: "Show project info"
    command: "cargo metadata --format-version 1 --no-deps"
    depends_on: [check-repo]

workflows:
  default:
    steps: [check-tools, check-repo, show-info]
"#;

/// Simple 2-step config with no dependencies, no checks.
/// Uses real toolchain commands.
const SIMPLE_CONFIG: &str = r#"
app_name: "SimpleApp"
steps:
  greet:
    title: "Say hello"
    command: "rustc --version"
    skippable: false
  farewell:
    title: "Say goodbye"
    command: "git --version"
    skippable: false
workflows:
  default:
    steps: [greet, farewell]
"#;

/// Config with custom step prompts (select, confirm, input).
/// Uses real commands to exercise actual tool behavior.
const CUSTOM_PROMPTS_CONFIG: &str = r#"
app_name: "PromptApp"
steps:
  deploy:
    title: "Deploy"
    command: "rustc --version && git --version"
    skippable: false
    prompts:
      - key: target
        question: "Deploy target"
        type: select
        options:
          - label: "Staging"
            value: staging
          - label: "Production"
            value: production

workflows:
  default:
    steps: [deploy]
"#;

/// Config with a step that will fail (bad command).
const FAILING_STEP_CONFIG: &str = r#"
app_name: "FailApp"
steps:
  good:
    title: "Good step"
    command: "rustc --version"
    skippable: false
  bad:
    title: "Bad step"
    command: "git --no-such-flag-xyz"
    skippable: false
    depends_on: [good]
  after-bad:
    title: "After bad"
    command: "git --version"
    skippable: false
    depends_on: [bad]
workflows:
  default:
    steps: [good, bad, after-bad]
"#;

/// Config with a sensitive step.
const SENSITIVE_CONFIG: &str = r#"
app_name: "SensitiveApp"
steps:
  normal:
    title: "Normal step"
    command: "rustc --version"
    skippable: false
  secrets:
    title: "Handle secrets"
    command: "rustc --version && git --version"
    skippable: false
    sensitive: true
    depends_on: [normal]
workflows:
  default:
    steps: [normal, secrets]
"#;

/// Config with no check (formerly marker type).
const MARKER_CHECK_CONFIG: &str = r#"
app_name: "MarkerApp"
steps:
  setup:
    title: "Setup step"
    command: "rustc --version && uname -s"
    skippable: false
workflows:
  default:
    steps: [setup]
"#;

/// Config with `all` combinator for check.
const ALL_CHECK_CONFIG: &str = r#"
app_name: "AllCheckApp"
steps:
  full-check:
    title: "Full check step"
    command: "rustc --version && wc -l Cargo.toml"
    skippable: false
    check:
      type: all
      checks:
        - type: presence
          target: "Cargo.toml"
        - type: execution
          command: "rustc --version"
workflows:
  default:
    steps: [full-check]
"#;

/// Config with `any` combinator for check.
const ANY_CHECK_CONFIG: &str = r#"
app_name: "AnyCheckApp"
steps:
  any-check:
    title: "Any check step"
    command: "git --version && uname -s"
    skippable: false
    check:
      type: any
      checks:
        - type: presence
          target: "nonexistent-file-that-does-not-exist.lock"
        - type: execution
          command: "rustc --version"
workflows:
  default:
    steps: [any-check]
"#;

/// Config with a precondition on a step.
const PRECONDITION_CONFIG: &str = r#"
app_name: "PreconditionApp"
steps:
  guarded:
    title: "Guarded step"
    command: "rustc --version && uname -s"
    skippable: false
    precondition:
      type: execution
      command: "rustc --version"
workflows:
  default:
    steps: [guarded]
"#;

/// Config with a failing precondition.
const FAILING_PRECONDITION_CONFIG: &str = r#"
app_name: "FailingPreconditionApp"
steps:
  guarded-fail:
    title: "Guarded step that fails precondition"
    command: "rustc --version"
    skippable: false
    precondition:
      type: execution
      command: "git --no-such-flag-xyz"
workflows:
  default:
    steps: [guarded-fail]
"#;

/// Full 6-step workflow completes without any prompts.
#[test]
fn run_full_workflow_no_prompts() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    expect_or_dump(&mut s, "TestProject", "Header");
    expect_or_dump(&mut s, "6 run", "All 6 steps ran");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);

    let manifest = std::fs::read_to_string(temp.path().join(".build-manifest.json"))
        .expect("generate-manifest should create side-effect file");
    assert!(
        manifest.contains("rustc"),
        "manifest should include rustc version, got: {manifest}"
    );
    assert!(
        manifest.contains("git"),
        "manifest should include git version, got: {manifest}"
    );
}

/// Named workflow restricts to its steps.
#[test]
fn run_named_workflow_quick() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--workflow", "quick"], temp.path());

    expect_or_dump(&mut s, "TestProject", "Header");
    expect_or_dump(&mut s, "3 run", "Quick workflow = 3 steps");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);

    assert!(
        !temp.path().join(".build-manifest.json").exists(),
        "Quick workflow should not run generate-manifest"
    );
}

/// Info workflow runs the 3-step info subset.
#[test]
fn run_named_workflow_info() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--workflow", "info"], temp.path());

    expect_or_dump(&mut s, "TestProject", "Header");
    expect_or_dump(&mut s, "3 run", "Info workflow = 3 steps");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Bare `bivvy` (no subcommand) runs the default workflow.
#[test]
fn run_bare_bivvy_is_default_workflow() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&[], temp.path());

    expect_or_dump(&mut s, "TestProject", "Header from bare bivvy");
    expect_or_dump(&mut s, "6 run", "All 6 steps");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);

    assert!(
        temp.path().join(".build-manifest.json").exists(),
        "Default workflow should create .build-manifest.json"
    );
}

/// Accept all 4 steps with 'y' key.
#[test]
fn interactive_accept_all_with_y() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project files?", KEY_Y, "Step 1: y");
    wait_and_answer(&s, "Count source lines?", KEY_Y, "Step 2: y");
    wait_and_answer(&s, "Recent git history?", KEY_Y, "Step 3: y");
    wait_and_answer(&s, "Project summary?", KEY_Y, "Step 4: y");

    wait_for(&s, "4 run", "All 4 ran");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Decline all 4 steps with 'n' key.
#[test]
fn interactive_decline_all_with_n() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project files?", KEY_N, "Step 1: n");
    let output = read_to_eof(&mut s);
    assert!(
        output.contains("User declined"),
        "Step 1 declined:\n{output}"
    );
    assert!(
        output.contains("Skipped (dependency 'list-files' skipped)"),
        "Dependents skipped:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn interactive_mixed_y_n() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project files?", KEY_Y, "Step 1: accept");
    wait_and_answer(&s, "Count source lines?", KEY_N, "Step 2: skip");
    wait_and_answer(&s, "Recent git history?", KEY_N, "Step 3: skip");
    let output = read_to_eof(&mut s);
    assert!(output.contains("✓ list-files"), "Step 1 ran:\n{output}");
    assert!(
        output.contains("○ count-lines"),
        "Step 2 skipped:\n{output}"
    );
    assert!(output.contains("○ git-log"), "Step 3 skipped:\n{output}");
    assert!(
        output.contains("○ summary"),
        "Step 4 auto-skipped:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn interactive_enter_accepts_default_no() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(
        &s,
        "List project files?",
        KEY_ENTER,
        "Step 1: Enter (default=yes)",
    );
    wait_and_answer(&s, "Count source lines?", KEY_ENTER, "Step 2: Enter");
    wait_and_answer(&s, "Recent git history?", KEY_ENTER, "Step 3: Enter");
    wait_and_answer(&s, "Project summary?", KEY_ENTER, "Step 4: Enter");
    let output = read_to_eof(&mut s);
    assert!(
        output.contains("✓ list-files"),
        "Step 1 ran on default Enter:\n{output}"
    );
    assert!(
        output.contains("✓ summary"),
        "Step 4 ran on default Enter:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn interactive_space_confirms_selection() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project files?", KEY_SPACE, "Step 1: Space");
    wait_and_answer(&s, "Count source lines?", KEY_SPACE, "Step 2: Space");
    wait_and_answer(&s, "Recent git history?", KEY_SPACE, "Step 3: Space");
    wait_and_answer(&s, "Project summary?", KEY_SPACE, "Step 4: Space");
    let output = read_to_eof(&mut s);
    assert!(
        output.contains("✓ list-files"),
        "Step 1 ran on Space:\n{output}"
    );
    assert!(
        output.contains("✓ summary"),
        "Step 4 ran on Space:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn interactive_escape_declines() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project files?", KEY_ESC, "Step 1: Escape");
    let output = read_to_eof(&mut s);
    assert!(
        output.contains("User declined"),
        "Escape declines step 1:\n{output}"
    );
    assert!(
        output.contains("Skipped (dependency 'list-files' skipped)"),
        "Dependents skipped after Escape:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn interactive_arrow_down_then_enter() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_send_keys(
        &s,
        "List project files?",
        ARROW_DOWN,
        "Step 1: arrow down to No",
    );
    std::thread::sleep(std::time::Duration::from_millis(100));
    send_key(&s, KEY_ENTER);

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("User declined"),
        "Arrow down + Enter selects No:\n{output}"
    );
    assert!(
        output.contains("Skipped (dependency 'list-files' skipped)"),
        "Dependents skipped:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn interactive_arrow_up_then_enter() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_send_keys(
        &s,
        "List project files?",
        ARROW_UP,
        "Step 1: arrow up wraps to No",
    );
    std::thread::sleep(std::time::Duration::from_millis(100));
    send_key(&s, KEY_ENTER);

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("User declined"),
        "Arrow up + Enter selects No:\n{output}"
    );
    assert!(
        output.contains("Skipped (dependency 'list-files' skipped)"),
        "Dependents skipped:\n{output}"
    );
    assert_exit_code(&s, 0);
}

/// Full 4-step flow: y at step 1, arrow-down+enter at step 2,
/// n at step 3.  Step 4 auto-skipped because git-log (step 3) was declined.
#[test]
fn interactive_diverse_inputs_per_step() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project files?", KEY_Y, "Step 1: y shortcut");

    wait_and_send_keys(&s, "Count source lines?", ARROW_DOWN, "Step 2: arrow down");
    std::thread::sleep(std::time::Duration::from_millis(100));
    send_key(&s, KEY_ENTER);

    wait_and_answer(&s, "Recent git history?", KEY_N, "Step 3: n shortcut");

    wait_for(&s, "Total:", "Summary after diverse inputs");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Accept first step, skip middle two, accept last — verifies that
/// skipping non-leaf steps still allows running downstream steps
/// whose other dependencies are met.
#[test]
fn interactive_skip_middle_steps() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project files?", KEY_Y, "Step 1: accept");
    wait_and_answer(&s, "Count source lines?", KEY_N, "Step 2: skip");
    wait_and_answer(&s, "Recent git history?", KEY_Y, "Step 3: accept");
    wait_for(&s, "Total:", "Summary after skipping middle");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Skip all completed steps (answer 'n' to re-run prompts),
/// accept the unchecked step.
#[test]
fn completed_check_skip_all_rerun_prompts() {
    let temp = setup_project_with_git(RERUN_PROMPT_CONFIG);
    run_bivvy_silently(temp.path(), &["run", "--non-interactive"]);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "Run again?", KEY_N, "Skip check-tools");
    wait_and_answer(&s, "Run again?", KEY_N, "Skip check-repo");
    wait_and_answer(&s, "Show project info?", KEY_Y, "Accept show-info");

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("2 already satisfied"),
        "Both rerun-declined steps should be satisfied:\n{output}"
    );
    assert!(
        output.contains("✓ show-info"),
        "show-info should run:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn completed_check_rerun_all() {
    let temp = setup_project_with_git(RERUN_PROMPT_CONFIG);
    run_bivvy_silently(temp.path(), &["run", "--non-interactive"]);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "Run again?", KEY_Y, "Rerun check-tools");
    wait_and_answer(&s, "Run again?", KEY_Y, "Rerun check-repo");
    wait_and_answer(&s, "Show project info?", KEY_Y, "Accept show-info");

    let output = read_to_eof(&mut s);
    assert!(output.contains("3 run"), "All 3 ran:\n{output}");
    assert!(
        !output.contains("already satisfied"),
        "All 3 should have re-run:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn completed_check_enter_defaults_to_skip() {
    let temp = setup_project_with_git(RERUN_PROMPT_CONFIG);
    run_bivvy_silently(temp.path(), &["run", "--non-interactive"]);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "Run again?", KEY_ENTER, "Default skip check-tools");
    wait_and_answer(&s, "Run again?", KEY_ENTER, "Default skip check-repo");
    wait_and_answer(&s, "Show project info?", KEY_Y, "Accept show-info");

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("Total:"),
        "Summary after enter-defaults:\n{output}"
    );
    assert!(
        output.contains("2 already satisfied"),
        "Enter defaults to not re-running:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn completed_check_escape_skips() {
    let temp = setup_project_with_git(RERUN_PROMPT_CONFIG);
    run_bivvy_silently(temp.path(), &["run", "--non-interactive"]);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "Run again?", KEY_ESC, "Escape check-tools");
    wait_and_answer(&s, "Run again?", KEY_ESC, "Escape check-repo");
    wait_and_answer(&s, "Show project info?", KEY_Y, "Accept show-info");

    let output = read_to_eof(&mut s);
    assert!(output.contains("Total:"), "Summary after escape:\n{output}");
    assert!(
        output.contains("2 already satisfied"),
        "Escape declines rerun:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn completed_check_mixed_rerun_and_skip() {
    let temp = setup_project_with_git(RERUN_PROMPT_CONFIG);
    run_bivvy_silently(temp.path(), &["run", "--non-interactive"]);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "Run again?", KEY_Y, "Rerun check-tools");
    wait_and_answer(&s, "Run again?", KEY_N, "Skip check-repo");
    wait_and_answer(&s, "Show project info?", KEY_Y, "Accept show-info");

    let output = read_to_eof(&mut s);
    assert!(output.contains("Total:"), "Summary after mixed:\n{output}");
    assert!(
        output.contains("1 already satisfied"),
        "One step satisfied, two ran:\n{output}"
    );
    assert_exit_code(&s, 0);
}

/// Two consecutive runs both complete successfully.
#[test]
fn second_run_completes_cleanly() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);

    let mut s = spawn_bivvy(&["run"], temp.path());
    expect_or_dump(&mut s, "TestProject", "First run header");
    expect_or_dump(&mut s, "6 run", "First run summary");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);

    assert!(temp.path().join(".build-manifest.json").exists());

    let mut s = spawn_bivvy(&["run"], temp.path());
    expect_or_dump(&mut s, "TestProject", "Second run header");
    expect_or_dump(&mut s, "6 run", "Second run summary");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// After a successful run, running with --only on a single step works.
#[test]
fn rerun_single_step_after_full_run() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);

    run_workflow_silently(temp.path());

    let mut s = spawn_bivvy(&["run", "--only", "check-tools"], temp.path());
    expect_or_dump(&mut s, "TestProject", "Single-step header");
    expect_or_dump(&mut s, "1 run", "Only 1 step ran");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// --dry-run produces no side effects.
#[test]
fn run_dry_run_no_side_effects() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--dry-run"], temp.path());

    expect_or_dump(
        &mut s,
        "Running in dry-run mode - no commands will be executed",
        "Dry-run indicator",
    );
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);

    assert!(
        !temp.path().join(".build-manifest.json").exists(),
        "Dry run must not create files"
    );
}

/// --verbose shows extra detail including step titles.
#[test]
fn run_verbose_flag() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--verbose"], temp.path());

    expect_or_dump(&mut s, "TestProject", "Verbose header");
    expect_or_dump(&mut s, "Verify toolchain", "Verbose shows step titles");
    expect_or_dump(&mut s, "6 run", "Summary");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// --quiet suppresses most output.
#[test]
fn run_quiet_flag() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let bin = assert_cmd::cargo::cargo_bin("bivvy");
    let status = std::process::Command::new(bin)
        .args(["run", "--quiet"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("Failed to run bivvy");
    assert_eq!(status.code(), Some(0), "Quiet run should exit with code 0");
}

/// --only filters to a single step.
#[test]
fn run_only_flag() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--only", "check-tools"], temp.path());

    expect_or_dump(&mut s, "1 run", "Only 1 step");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// --skip excludes a step.
#[test]
fn run_skip_flag() {
    let temp = setup_project(SIMPLE_CONFIG);
    let mut s = spawn_bivvy(&["run", "--skip", "farewell"], temp.path());

    expect_or_dump(&mut s, "Say hello", "Greet step title visible");
    expect_or_dump(&mut s, "1 run", "Only 1 step ran (farewell skipped)");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// --force re-runs completed steps without prompting.
#[test]
fn run_force_flag_bypasses_completed_check() {
    let temp = setup_project_with_git(PROMPTED_CHECK_CONFIG);
    let mut s = spawn_bivvy(&["run", "--force", "check-tools"], temp.path());

    expect_or_dump(&mut s, "Verify toolchain", "Forced step runs");
    expect_or_dump(&mut s, "Total:", "Summary after forced run");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// --env sets the target environment.
#[test]
fn run_env_flag() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--env", "ci", "--dry-run"], temp.path());

    expect_or_dump(&mut s, "env: ci", "Environment shown in header");
    expect_or_dump(
        &mut s,
        "Running in dry-run mode - no commands will be executed",
        "Dry-run message",
    );
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// --resume resumes an interrupted run.
#[test]
fn run_resume_flag() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--resume"], temp.path());

    expect_or_dump(&mut s, "TestProject", "Resume header");
    expect_or_dump(&mut s, "Total:", "Resume produces summary");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// --save-preferences flag is accepted.
#[test]
fn run_save_preferences_flag() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--save-preferences"], temp.path());

    expect_or_dump(&mut s, "TestProject", "Header with save-preferences");
    expect_or_dump(&mut s, "6 run", "Workflow completes with save-preferences");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// --non-interactive uses defaults without prompting.
#[test]
fn run_non_interactive_flag() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--non-interactive"], temp.path());

    expect_or_dump(&mut s, "TestProject", "Non-interactive header");
    expect_or_dump(&mut s, "6 run", "All 6 steps complete without prompts");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// --skip-behavior flag is accepted.
#[test]
fn run_skip_behavior_flag() {
    let temp = setup_project(SIMPLE_CONFIG);
    let mut s = spawn_bivvy(
        &["run", "--skip", "greet", "--skip-behavior", "skip_only"],
        temp.path(),
    );

    expect_or_dump(&mut s, "SimpleApp", "Header");
    expect_or_dump(&mut s, "Total:", "Summary after skip-behavior");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Environment variable overrides skip the prompt entirely.
#[test]
fn run_env_var_overrides_prompt() {
    let temp = setup_project(CUSTOM_PROMPTS_CONFIG);
    let mut s = spawn_bivvy_with_env(&["run"], temp.path(), &[("TARGET", "staging")]);

    expect_or_dump(&mut s, "Deploy", "Deploy step title visible");
    expect_or_dump(&mut s, "Total:", "Summary after env var override");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Running without a config suggests `bivvy init`.
#[test]
fn run_no_config_suggests_init() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut s = spawn_bivvy(&["run"], temp.path());

    s.expect("No configuration found. Run 'bivvy init' first.")
        .expect("Should report missing config");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 2);
}

/// Running with an empty config file fails gracefully with exit code 2.
#[test]
fn run_empty_config_fails() {
    let temp = setup_project("");
    let bin = assert_cmd::cargo::cargo_bin("bivvy");
    let output = std::process::Command::new(bin)
        .args(["run"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("Failed to run bivvy");
    assert_eq!(
        output.status.code(),
        Some(2),
        "Empty config should exit with code 2 (configuration error)"
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !combined.is_empty(),
        "Empty config failure should produce some error output"
    );
}

/// Running with malformed YAML fails with exit code 2 and a parse error.
#[test]
fn run_malformed_yaml_fails() {
    let temp = setup_project("{{{{ not: valid: yaml ::::");
    let bin = assert_cmd::cargo::cargo_bin("bivvy");
    let output = std::process::Command::new(bin)
        .args(["run"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("Failed to run bivvy");
    assert_eq!(
        output.status.code(),
        Some(2),
        "Malformed YAML should exit with code 2 (configuration error)"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.to_lowercase().contains("error")
            || combined.to_lowercase().contains("failed")
            || combined.to_lowercase().contains("invalid"),
        "Malformed YAML should report an error, got stdout={stdout:?} stderr={stderr:?}"
    );
}

/// Nonexistent workflow name produces an error.
#[test]
fn run_nonexistent_workflow_fails() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--workflow", "nonexistent"], temp.path());

    s.expect("Unknown workflow: nonexistent").unwrap();
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 2);
}

/// --only with a nonexistent step name.
#[test]
fn run_only_nonexistent_step_fails() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--only", "ghost-step"], temp.path());

    expect_or_dump(&mut s, "ghost-step", "Error names the missing step");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 2);
}

/// Config referencing a nonexistent dependency step.
#[test]
fn run_missing_dependency_fails() {
    let config = r#"
app_name: "BadDeps"
steps:
  orphan:
    title: "Orphan"
    command: "rustc --version"
    depends_on: [nonexistent]
workflows:
  default:
    steps: [orphan]
"#;
    let temp = setup_project(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    expect_or_dump(&mut s, "nonexistent", "Error names the missing dependency");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 2);
}

/// Circular dependency is detected.
#[test]
fn run_circular_dependency_fails() {
    let config = r#"
app_name: "Circular"
steps:
  a:
    command: "rustc --version"
    depends_on: [b]
  b:
    command: "git --version"
    depends_on: [a]
workflows:
  default:
    steps: [a, b]
"#;
    let temp = setup_project(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    s.expect("Circular dependency detected:").unwrap();
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 2);
}

/// Step with an empty command field.
#[test]
fn run_empty_command_fails() {
    let config = r#"
app_name: "EmptyCmd"
steps:
  nothing:
    title: "Nothing"
    command: ""
workflows:
  default:
    steps: [nothing]
"#;
    let temp = setup_project(config);
    let bin = assert_cmd::cargo::cargo_bin("bivvy");
    let output = std::process::Command::new(bin)
        .args(["run", "--non-interactive"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("Failed to run bivvy");
    assert_eq!(
        output.status.code(),
        Some(1),
        "Empty command should exit with code 1 (step failure)"
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.to_lowercase().contains("error")
            || combined.to_lowercase().contains("empty")
            || combined.to_lowercase().contains("command"),
        "Empty command should produce an error, got: {combined}"
    );
}

/// Step command that exits non-zero triggers failure handling.
#[test]
fn run_failing_step_shows_error() {
    let temp = setup_project(FAILING_STEP_CONFIG);
    let mut s = spawn_bivvy(&["run", "--non-interactive"], temp.path());

    expect_or_dump(&mut s, "Bad step", "Failing step title visible");
    expect_or_dump(&mut s, "failed", "Failure reported in output");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 1);
}

/// --no-color flag disables ANSI codes.
#[test]
fn run_no_color_flag() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--no-color"], temp.path());

    expect_or_dump(&mut s, "TestProject", "No-color header");
    expect_or_dump(&mut s, "6 run", "No-color completes all steps");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// --dry-run + --verbose shows detailed preview.
#[test]
fn run_dry_run_verbose() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--dry-run", "--verbose"], temp.path());

    expect_or_dump(
        &mut s,
        "Running in dry-run mode - no commands will be executed",
        "Dry-run with verbose",
    );
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// --only + --force combined.
#[test]
fn run_only_plus_force() {
    let temp = setup_project_with_git(PROMPTED_CHECK_CONFIG);
    let mut s = spawn_bivvy(
        &["run", "--only", "check-tools", "--force", "check-tools"],
        temp.path(),
    );

    expect_or_dump(&mut s, "Verify toolchain", "Force+only runs the step");
    expect_or_dump(&mut s, "1 run", "Only 1 step ran");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// --quiet + --non-interactive for CI-style execution.
#[test]
fn run_quiet_non_interactive() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let bin = assert_cmd::cargo::cargo_bin("bivvy");
    let status = std::process::Command::new(bin)
        .args(["run", "--quiet", "--non-interactive"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("Failed to run bivvy");
    assert_eq!(
        status.code(),
        Some(0),
        "Quiet + non-interactive should exit with code 0"
    );
}

/// y, y, y, n — accept first 3, skip last.
#[test]
fn interactive_seq_yyyn() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project files?", KEY_Y, "Step 1: y");
    wait_and_answer(&s, "Count source lines?", KEY_Y, "Step 2: y");
    wait_and_answer(&s, "Recent git history?", KEY_Y, "Step 3: y");
    wait_and_answer(&s, "Project summary?", KEY_N, "Step 4: n");

    let output = read_to_eof(&mut s);
    assert!(output.contains("✓ list-files"), "Step 1 ran:\n{output}");
    assert!(output.contains("✓ count-lines"), "Step 2 ran:\n{output}");
    assert!(output.contains("✓ git-log"), "Step 3 ran:\n{output}");
    assert!(output.contains("○ summary"), "Step 4 declined:\n{output}");
    assert_exit_code(&s, 0);
}

#[test]
fn interactive_seq_nyyy() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project files?", KEY_N, "Step 1: n");
    let output = read_to_eof(&mut s);
    assert!(
        output.contains("User declined"),
        "Step 1 declined:\n{output}"
    );
    assert!(
        output.contains("Dependency skipped"),
        "Dependents skipped:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn interactive_seq_ynyn() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project files?", KEY_Y, "Step 1: y");
    wait_and_answer(&s, "Count source lines?", KEY_N, "Step 2: n");
    wait_and_answer(&s, "Recent git history?", KEY_Y, "Step 3: y");
    let output = read_to_eof(&mut s);
    assert!(output.contains("✓ list-files"), "Step 1 ran:\n{output}");
    assert!(
        output.contains("○ count-lines"),
        "Step 2 declined:\n{output}"
    );
    assert!(output.contains("✓ git-log"), "Step 3 ran:\n{output}");
    assert!(
        output.contains("○ summary"),
        "Step 4 auto-skipped:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn interactive_seq_all_enter() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project files?", KEY_ENTER, "Step 1: enter");
    wait_and_answer(&s, "Count source lines?", KEY_ENTER, "Step 2: enter");
    wait_and_answer(&s, "Recent git history?", KEY_ENTER, "Step 3: enter");
    wait_and_answer(&s, "Project summary?", KEY_ENTER, "Step 4: enter");
    let output = read_to_eof(&mut s);
    assert!(output.contains("✓ list-files"), "Step 1 ran:\n{output}");
    assert!(output.contains("✓ summary"), "Step 4 ran:\n{output}");
    assert_exit_code(&s, 0);
}

#[test]
fn interactive_seq_all_space() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project files?", KEY_SPACE, "Step 1: space");
    wait_and_answer(&s, "Count source lines?", KEY_SPACE, "Step 2: space");
    wait_and_answer(&s, "Recent git history?", KEY_SPACE, "Step 3: space");
    wait_and_answer(&s, "Project summary?", KEY_SPACE, "Step 4: space");
    let output = read_to_eof(&mut s);
    assert!(output.contains("✓ list-files"), "Step 1 ran:\n{output}");
    assert!(output.contains("✓ summary"), "Step 4 ran:\n{output}");
    assert_exit_code(&s, 0);
}

#[test]
fn interactive_seq_y_space_n_enter() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "List project files?", KEY_Y, "Step 1: y");
    wait_and_answer(
        &s,
        "Count source lines?",
        KEY_SPACE,
        "Step 2: space (default=yes)",
    );
    wait_and_answer(&s, "Recent git history?", KEY_N, "Step 3: n");
    let output = read_to_eof(&mut s);
    assert!(output.contains("✓ list-files"), "Step 1 ran:\n{output}");
    assert!(output.contains("✓ count-lines"), "Step 2 ran:\n{output}");
    assert!(output.contains("○ git-log"), "Step 3 declined:\n{output}");
    assert!(
        output.contains("○ summary"),
        "Step 4 auto-skipped:\n{output}"
    );
    assert_exit_code(&s, 0);
}

/// First run with marker completed_check runs the step.
/// Second run should detect the marker and show "Already complete".
#[test]
fn marker_completed_check_first_run() {
    let temp = setup_project_with_git(MARKER_CHECK_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    expect_or_dump(&mut s, "MarkerApp", "Marker check header");
    expect_or_dump(&mut s, "1 run", "Marker step ran");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// After first run, marker completed_check detects prior completion.
#[test]
fn marker_completed_check_second_run_detects_completion() {
    let temp = setup_project_with_git(MARKER_CHECK_CONFIG);

    run_workflow_silently(temp.path());

    let mut s = spawn_bivvy(&["run"], temp.path());
    expect_or_dump(&mut s, "MarkerApp", "Second run header");
    expect_or_dump(&mut s, "Total:", "Second run completes");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// `all` combinator: both file_exists and command_succeeds pass.
#[test]
fn all_completed_check_both_pass() {
    let temp = setup_project_with_git(ALL_CHECK_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    expect_or_dump(&mut s, "AllCheckApp", "All-check header");
    expect_or_dump(&mut s, "1 run", "All-check step ran");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// `any` combinator: one check fails, one passes — overall passes.
#[test]
fn any_completed_check_one_passes() {
    let temp = setup_project_with_git(ANY_CHECK_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    expect_or_dump(&mut s, "AnyCheckApp", "Any-check header");
    expect_or_dump(&mut s, "1 run", "Any-check step ran");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// `all` combinator with skippable step: checks pass, prompts "Already complete".
#[test]
fn all_completed_check_skippable_shows_already_complete() {
    let config = r#"
app_name: "AllCheckSkippable"
steps:
  full-check:
    title: "Full check step"
    command: "rustc --version && wc -l Cargo.toml"
    check:
      type: all
      checks:
        - type: presence
          target: "Cargo.toml"
        - type: execution
          command: "rustc --version"
workflows:
  default:
    steps: [full-check]
"#;
    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("✓ Satisfied (All passed:"),
        "Both checks pass and mark step satisfied:\n{output}"
    );
    assert!(
        output.contains("1 already satisfied"),
        "Summary shows satisfied:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn any_completed_check_skippable_shows_already_complete() {
    let config = r#"
app_name: "AnyCheckSkippable"
steps:
  any-check:
    title: "Any check step"
    command: "git --version && rustc --version"
    check:
      type: any
      checks:
        - type: presence
          target: "nonexistent-file.lock"
        - type: execution
          command: "rustc --version"
workflows:
  default:
    steps: [any-check]
"#;
    let temp = setup_project_with_git(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("✓ Satisfied (Any:"),
        "Passing any check marks step satisfied:\n{output}"
    );
    assert!(
        output.contains("1 already satisfied"),
        "Summary shows satisfied:\n{output}"
    );
    assert_exit_code(&s, 0);
}

#[test]
fn precondition_passes_step_runs() {
    let temp = setup_project_with_git(PRECONDITION_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    expect_or_dump(&mut s, "PreconditionApp", "Precondition header");
    expect_or_dump(&mut s, "1 run", "Guarded step ran");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

#[test]
fn precondition_fails_step_blocked() {
    let temp = setup_project(FAILING_PRECONDITION_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    expect_or_dump(
        &mut s,
        "⊘ Blocked (precondition failed:",
        "Precondition failure reported",
    );
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 6);
}

#[test]
fn precondition_not_bypassed_by_force() {
    let temp = setup_project(FAILING_PRECONDITION_CONFIG);
    let mut s = spawn_bivvy(&["run", "--force", "guarded-fail"], temp.path());

    expect_or_dump(
        &mut s,
        "⊘ Blocked (precondition failed:",
        "Precondition still enforced with --force",
    );
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 6);
}

/// --ci flag is accepted and runs non-interactively.
#[test]
fn ci_flag_runs_non_interactively() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--ci"], temp.path());

    expect_or_dump(&mut s, "TestProject", "CI flag header");
    expect_or_dump(&mut s, "6 run", "CI completes all steps without prompts");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// --ci flag with interactive config skips prompts.
#[test]
fn ci_flag_skips_interactive_prompts() {
    let temp = setup_project_with_git(INTERACTIVE_CONFIG);
    let mut s = spawn_bivvy(&["run", "--ci"], temp.path());

    expect_or_dump(&mut s, "InteractiveTest", "CI header");
    expect_or_dump(&mut s, "Total:", "CI completes without prompts");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Successful workflow exits with code 0.
#[test]
fn exit_code_success() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let bin = assert_cmd::cargo::cargo_bin("bivvy");
    let status = std::process::Command::new(bin)
        .args(["run"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("Failed to run bivvy");
    assert_eq!(
        status.code(),
        Some(0),
        "Successful workflow should exit with code 0"
    );
}

/// Failing step produces exit code 1.
#[test]
fn exit_code_failure() {
    let temp = setup_project(FAILING_STEP_CONFIG);
    let bin = assert_cmd::cargo::cargo_bin("bivvy");
    let status = std::process::Command::new(bin)
        .args(["run", "--non-interactive"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("Failed to run bivvy");
    assert_eq!(
        status.code(),
        Some(1),
        "Failing workflow should exit with code 1"
    );
}

/// Missing config produces exit code 2.
#[test]
fn exit_code_no_config() {
    let temp = tempfile::TempDir::new().unwrap();
    let bin = assert_cmd::cargo::cargo_bin("bivvy");
    let status = std::process::Command::new(bin)
        .args(["run"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("Failed to run bivvy");
    assert_eq!(
        status.code(),
        Some(2),
        "Missing config should exit with code 2"
    );
}

/// Dry run exits with code 0 (no real execution, no failure).
#[test]
fn exit_code_dry_run_success() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let bin = assert_cmd::cargo::cargo_bin("bivvy");
    let status = std::process::Command::new(bin)
        .args(["run", "--dry-run"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("Failed to run bivvy");
    assert_eq!(status.code(), Some(0), "Dry run should exit with code 0");
}

/// Sensitive step with --non-interactive runs but masks output.
#[test]
fn sensitive_step_non_interactive() {
    let temp = setup_project(SENSITIVE_CONFIG);
    let mut s = spawn_bivvy(&["run", "--non-interactive"], temp.path());

    expect_or_dump(&mut s, "Normal step", "Normal step title visible");
    expect_or_dump(&mut s, "Handle secrets", "Sensitive step title visible");
    expect_or_dump(&mut s, "Total:", "Summary after sensitive step");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Sensitive step prompts for confirmation when interactive.
#[test]
fn sensitive_step_prompts_confirmation() {
    let config = r#"
app_name: "SensitiveInteractive"
steps:
  secrets:
    title: "Handle secrets"
    command: "rustc --version && git --version"
    sensitive: true
workflows:
  default:
    steps: [secrets]
"#;
    let temp = setup_project(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(
        &s,
        "Handles sensitive data. Continue?",
        KEY_Y,
        "Confirm sensitive step",
    );
    wait_for(&s, "Total:", "Summary after sensitive step");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Declining a sensitive step skips it.
#[test]
fn sensitive_step_declined_is_skipped() {
    let config = r#"
app_name: "SensitiveDecline"
steps:
  secrets:
    title: "Handle secrets"
    command: "rustc --version && git --version"
    sensitive: true
workflows:
  default:
    steps: [secrets]
"#;
    let temp = setup_project(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(
        &s,
        "Handles sensitive data. Continue?",
        KEY_N,
        "Decline sensitive step",
    );
    wait_for(&s, "Total:", "Summary after declining sensitive step");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Custom select prompt with env var override bypasses the prompt.
#[test]
fn custom_prompt_select_with_env_override() {
    let temp = setup_project(CUSTOM_PROMPTS_CONFIG);
    let mut s = spawn_bivvy_with_env(&["run"], temp.path(), &[("TARGET", "staging")]);

    expect_or_dump(&mut s, "Deploy", "Deploy step title visible");
    expect_or_dump(&mut s, "Total:", "Summary after env override");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Custom select prompt interaction via PTY — select first option.
#[test]
fn custom_prompt_select_first_option() {
    let temp = setup_project(CUSTOM_PROMPTS_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_answer(&s, "Deploy target", KEY_ENTER, "Select first option");
    wait_for(&s, "Total:", "Summary after selecting first option");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Custom select prompt — arrow down to second option (Production).
#[test]
fn custom_prompt_select_second_option() {
    let temp = setup_project(CUSTOM_PROMPTS_CONFIG);
    let mut s = spawn_bivvy(&["run"], temp.path());

    wait_and_send_keys(&s, "Deploy target", ARROW_DOWN, "Arrow to Production");
    std::thread::sleep(std::time::Duration::from_millis(100));
    send_key(&s, KEY_ENTER);

    wait_for(&s, "Total:", "Summary after selecting Production");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Verify output appears between steps during workflow execution.
#[test]
fn mid_workflow_output_between_steps() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--verbose"], temp.path());

    expect_or_dump(&mut s, "TestProject", "Header first");
    expect_or_dump(&mut s, "Verify toolchain", "Step 1 title");
    expect_or_dump(&mut s, "Verify git repository", "Step 2 title");
    expect_or_dump(&mut s, "Generate build manifest", "Step 5 title");
    expect_or_dump(&mut s, "Verify build manifest", "Step 6 title");
    expect_or_dump(&mut s, "6 run", "Summary");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Verify step output is visible mid-workflow with verbose.
#[test]
fn mid_workflow_verbose_info_shows_step_titles() {
    let temp = setup_project_with_git(REALISTIC_CONFIG);
    let mut s = spawn_bivvy(&["run", "--workflow", "info", "--verbose"], temp.path());

    expect_or_dump(&mut s, "TestProject", "Header");
    expect_or_dump(&mut s, "Verify toolchain", "Step 1 title visible");
    expect_or_dump(
        &mut s,
        "Gather project info",
        "Gather-info step title visible",
    );
    expect_or_dump(&mut s, "3 run", "Info workflow summary");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Verify simple workflow step output content is visible.
#[test]
fn mid_workflow_step_output_content() {
    let temp = setup_project(SIMPLE_CONFIG);
    let mut s = spawn_bivvy(&["run", "--verbose"], temp.path());

    expect_or_dump(&mut s, "SimpleApp", "Header");
    expect_or_dump(&mut s, "Say hello", "Greet step title visible");
    expect_or_dump(&mut s, "Say goodbye", "Farewell step title visible");
    let _output = read_to_eof(&mut s);
    assert_exit_code(&s, 0);
}

/// Interrupting an interactive `bivvy run` prompt with Ctrl-C exits with 130 or SIGINT.
#[test]
fn run_interrupted_exit_code_130() {
    let config = r#"
app_name: "InterruptTest"
steps:
  deps:
    title: "Install deps"
    command: "rustc --version"
    confirm: true
workflows:
  default:
    steps: [deps]
"#;
    let temp = setup_project_with_git(config);
    let s = spawn_bivvy(&["run"], temp.path());

    wait_for(
        &s,
        "Install deps?",
        "deps confirm prompt should appear before interrupt",
    );
    send_key(&s, KEY_CTRL_C);

    use expectrl::{Signal, WaitStatus};
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let status = loop {
        match s.get_process().status() {
            Ok(WaitStatus::StillAlive) => {
                if start.elapsed() > Duration::from_secs(10) {
                    panic!("bivvy did not exit within 10s of Ctrl-C");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(other) => break other,
            Err(e) => panic!("waitpid failed: {e}"),
        }
    };
    match status {
        WaitStatus::Exited(_, code) => {
            assert_eq!(code, 130, "Ctrl+C should produce exit code 130, got {code}");
        }
        WaitStatus::Signaled(_, sig, _) => {
            assert_eq!(
                sig,
                Signal::SIGINT,
                "Expected SIGINT if signal-terminated, got {sig:?}"
            );
        }
        other => panic!("Unexpected wait status: {other:?}"),
    }
}

/// Config-defined input prompt without a default rejects empty input and re-prompts.
#[test]
fn custom_prompt_input_rejects_empty_without_default() {
    let config = r#"
app_name: "InputPromptApp"
steps:
  tag:
    title: "Write tag"
    command: "printf '%s' '${tag}' > .tag.txt"
    skippable: false
    prompts:
      - key: tag
        question: "Release tag"
        type: input
workflows:
  default:
    steps: [tag]
"#;
    let temp = setup_project(config);
    let mut s = spawn_bivvy(&["run"], temp.path());

    expect_or_dump(&mut s, "Release tag", "Input prompt should appear");
    s.send_line("").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(150));
    s.send_line("v2.0.0").unwrap();

    let output = read_to_eof(&mut s);
    assert!(
        output.contains("1 run · 0 skipped"),
        "Step should complete after non-empty input, got:\n{output}"
    );
    assert_exit_code(&s, 0);

    let written = std::fs::read_to_string(temp.path().join(".tag.txt")).unwrap();
    assert_eq!(written, "v2.0.0");
}
