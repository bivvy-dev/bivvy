//! System tests for the questions around steps that need other steps to have passed.

use std::fs;
use std::path::Path;

use tempfile::TempDir;

use super::helpers::*;

fn project(parallel: bool, verify: &str, report: &str) -> TempDir {
    setup_project_with_git(&format!(
        r#"
app_name: "RequiredSteps"
settings:
  parallel: {parallel}
steps:
  verify:
    title: "Verify project"
    command: "git log --oneline --output=$(mktemp verified-XXXXXX)"
    input_files: ["src/**"]
{verify}
  report:
    title: "Write report"
    command: "git log --oneline --output=$(mktemp report-XXXXXX)"
    force: true
    requires_passed: [verify]
{report}
workflows:
  default:
    steps: [verify, report]
"#
    ))
}

fn files_starting_with(project: &Path, prefix: &str) -> usize {
    fs::read_dir(project)
        .unwrap()
        .filter(|entry| {
            let name = entry.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with(prefix)
        })
        .count()
}

fn assert_runs(project: &TempDir, verified: usize, reports: usize) {
    assert_eq!(files_starting_with(project.path(), "verified-"), verified);
    assert_eq!(files_starting_with(project.path(), "report-"), reports);
}

const DECLINED: &str = "required step 'verify' was not run because you declined it; run them together with: bivvy run --only verify,report)";

#[test]
fn declining_a_required_step_blocks_the_step_that_needs_it() {
    let check = "    check: {type: presence, target: Cargo.toml, kind: file}";
    for parallel in [false, true] {
        for (setting, question) in [
            ("confirm: true", "Verify project?"),
            ("sensitive: true", "Handles sensitive data. Continue?"),
            ("auto_run: false", "Run Verify project?"),
        ] {
            let temp = project(parallel, &format!("{check}\n    {setting}"), "");

            let mut s = spawn_bivvy(&["run"], temp.path());
            wait_and_answer(&s, question, KEY_N, "Decline the required step");
            let output = read_to_eof(&mut s);
            assert!(output.contains(DECLINED), "{output}");
            assert_exit_code(&s, 6);
            assert_runs(&temp, 0, 0);

            let mut s = spawn_bivvy(&["run", "--only", "verify,report"], temp.path());
            wait_and_answer(&s, question, KEY_Y, "Accept the required step");
            let output = read_to_eof(&mut s);
            assert!(output.contains("2 run"), "{output}");
            assert_exit_code(&s, 0);
            assert_runs(&temp, 1, 1);
        }
    }
}

#[test]
fn file_edited_while_the_dependent_asks_blocks_it() {
    let own_question = r#"    prompts:
      - {key: audience, question: "Who reads it", type: input, default: team}"#;
    for (parallel, report, question, answer) in [
        (false, "    confirm: true", "Write report?", KEY_Y),
        (true, "    confirm: true", "Write report?", KEY_Y),
        (false, own_question, "Who reads it", KEY_ENTER),
        (true, own_question, "Who reads it", KEY_ENTER),
    ] {
        let temp = project(parallel, "", report);

        let mut s = spawn_bivvy(&["run"], temp.path());
        wait_for(&s, question, "Ask before the dependent runs");
        fs::write(temp.path().join("src/main.rs"), "fn main() { }\n").unwrap();
        send_key(&s, answer);

        let output = read_to_eof(&mut s);
        assert!(
            output.contains("required step 'verify' passed in this run, but its input files changed afterwards: src/main.rs"),
            "{output}"
        );
        assert_exit_code(&s, 6);
        assert_runs(&temp, 1, 0);
    }
}

#[test]
fn required_step_outside_the_run_is_compared_with_its_default_answer() {
    let asks = r#"    before: ["git config demo.audience '${audience}'"]
    prompts:
      - {key: audience, question: "Who reads it", type: input, default: team}"#;
    for parallel in [false, true] {
        let temp = project(parallel, asks, "");
        run_bivvy_silently(
            temp.path(),
            &["run", "--non-interactive", "--only", "verify"],
        );

        let mut s =
            spawn_bivvy_with_timeout(&["run", "--only", "report"], temp.path(), SHORT_TIMEOUT);

        let output = read_to_eof(&mut s);
        assert!(!output.contains("Who reads it"), "{output}");
        assert!(output.contains("1 run"), "{output}");
        assert_exit_code(&s, 0);
        assert_runs(&temp, 1, 1);
    }
}

#[test]
fn keeping_a_valid_pass_does_not_block_the_step_that_needs_it() {
    for parallel in [false, true] {
        let temp = project(parallel, "    prompt_on_rerun: true", "");
        run_bivvy_silently(temp.path(), &["run", "--non-interactive"]);

        let mut s = spawn_bivvy(&["run"], temp.path());
        wait_and_answer(
            &s,
            "with the same inputs. Run again?",
            KEY_N,
            "Keep the recorded pass",
        );
        let output = read_to_eof(&mut s);
        assert!(output.contains("✓ report"), "{output}");
        assert_exit_code(&s, 0);
        assert_runs(&temp, 1, 2);
    }
}

#[test]
fn required_step_that_asks_without_a_default_unblocks_when_run_together() {
    let asks = r#"    before: ["git config demo.audience '${audience}'"]
    prompts:
      - {key: audience, question: "Who reads it", type: input}"#;
    for parallel in [false, true] {
        let temp = project(parallel, asks, "");

        let mut s =
            spawn_bivvy_with_timeout(&["run", "--only", "report"], temp.path(), SHORT_TIMEOUT);
        let output = read_to_eof(&mut s);
        assert!(
            output.contains("required step 'verify' asks for 'audience', which has no default answer; run them together and answer with: bivvy run --only verify,report"),
            "{output}"
        );
        assert_exit_code(&s, 6);

        let mut s = spawn_bivvy(&["run", "--only", "verify,report"], temp.path());
        wait_and_send_line(&s, "Who reads it", "team\r", "Answer the question");
        let output = read_to_eof(&mut s);
        assert!(output.contains("2 run"), "{output}");
        assert_exit_code(&s, 0);
        assert_runs(&temp, 1, 1);
    }
}

fn project_with_a_failing_required_step(parallel: bool) -> TempDir {
    setup_project_with_git(&format!(
        r#"
app_name: "FailingRequiredStep"
settings:
  parallel: {parallel}
steps:
  verify:
    title: "Verify tag"
    command: "git rev-parse -q --verify refs/tags/tried || (git tag tried && git rev-parse -q --verify refs/tags/missing)"
    input_files: ["src/**"]
  report:
    title: "Write report"
    command: "git log --oneline --output=$(mktemp report-XXXXXX)"
    requires_passed: [verify]
workflows:
  default:
    steps: [verify, report]
"#
    ))
}

#[test]
fn file_edited_before_a_retry_from_the_failure_menu_blocks_it() {
    for parallel in [false, true] {
        let temp = setup_project_with_git(&format!(
            r#"
app_name: "RetriedDependent"
settings:
  parallel: {parallel}
steps:
  verify:
    title: "Verify project"
    command: "git log --oneline --output=$(mktemp verified-XXXXXX)"
    input_files: ["src/**"]
  report:
    title: "Write report"
    command: "git log --oneline --output=$(mktemp report-XXXXXX); git rev-parse -q --verify refs/tags/missing"
    requires_passed: [verify]
workflows:
  default:
    steps: [verify, report]
"#
        ));

        let mut s = spawn_bivvy(&["run"], temp.path());
        wait_for(&s, "How do you want to proceed?", "Open the failure menu");
        fs::write(temp.path().join("src/main.rs"), "fn main() { }\n").unwrap();
        send_key(&s, KEY_ENTER);

        let output = read_to_eof(&mut s);
        assert!(
            output.contains("required step 'verify' passed in this run, but its input files changed afterwards: src/main.rs; run them together with: bivvy run --only verify,report"),
            "{output}"
        );
        assert_exit_code(&s, 1);
        assert_runs(&temp, 1, 1);
    }
}

#[test]
fn required_step_skipped_in_the_failure_menu_blocks_and_a_passing_retry_does_not() {
    for parallel in [false, true] {
        let temp = project_with_a_failing_required_step(parallel);
        let mut s = spawn_bivvy(&["run"], temp.path());
        wait_and_send_keys(
            &s,
            "How do you want to proceed?",
            ARROW_DOWN,
            "Move to Skip",
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
        send_key(&s, KEY_ENTER);
        let output = read_to_eof(&mut s);
        assert!(
            output.contains("required step 'verify' failed in this run and has to be fixed first; run them together with: bivvy run --only verify,report"),
            "{output}"
        );
        assert_exit_code(&s, 1);
        assert_runs(&temp, 0, 0);

        let temp = project_with_a_failing_required_step(parallel);
        let mut s = spawn_bivvy(&["run"], temp.path());
        wait_and_answer(&s, "How do you want to proceed?", KEY_ENTER, "Retry");
        let output = read_to_eof(&mut s);
        assert!(output.contains("✓ report"), "{output}");
        assert_exit_code(&s, 0);
        assert_runs(&temp, 0, 1);
    }
}
