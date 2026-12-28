//! System tests for the questions Bivvy asks before it reuses, forces or skips a step.

use std::fs;
use std::path::Path;

use tempfile::TempDir;

use super::helpers::*;

fn project(mode: &str, parallel: bool, step: &str) -> TempDir {
    let config = format!(
        r#"
app_name: "RerunPolicy"
settings:
  parallel: {parallel}
  state:
    mode: {mode}
steps:
  report:
    title: "Write report"
    command: "git log --oneline --output=$(mktemp report-XXXXXX)"
    input_files: ["src/**"]
{step}
workflows:
  default:
    steps: [report]
"#
    );
    setup_project_with_git(&config)
}

fn runs(project: &Path) -> usize {
    fs::read_dir(project)
        .unwrap()
        .filter(|entry| {
            let name = entry.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with("report-")
        })
        .count()
}

const RUN_WITHOUT_QUESTIONS: &[&str] = &["run", "--non-interactive"];

#[test]
fn interactive_prompt_policy_asks_before_reusing_a_local_pass() {
    for parallel in [false, true] {
        let temp = project("folder", parallel, "    prompt_on_rerun: true");
        run_bivvy_silently(temp.path(), RUN_WITHOUT_QUESTIONS);

        let mut s = spawn_bivvy(&["run"], temp.path());
        wait_and_answer(
            &s,
            "with the same inputs. Run again?",
            KEY_N,
            "Keep the recorded pass",
        );
        let output = read_to_eof(&mut s);
        assert!(output.contains("1 already satisfied"), "{output}");
        assert_exit_code(&s, 0);
        assert_eq!(runs(temp.path()), 1);

        let mut s = spawn_bivvy(&["run"], temp.path());
        wait_and_answer(
            &s,
            "with the same inputs. Run again?",
            KEY_Y,
            "Run the step again",
        );
        let output = read_to_eof(&mut s);
        assert!(output.contains("1 run"), "{output}");
        assert_exit_code(&s, 0);
        assert_eq!(runs(temp.path()), 2);
    }
}

#[test]
fn interactive_run_with_changed_inputs_does_not_ask() {
    for parallel in [false, true] {
        let temp = project("folder", parallel, "    prompt_on_rerun: true");
        run_bivvy_silently(temp.path(), RUN_WITHOUT_QUESTIONS);
        fs::write(temp.path().join("src/main.rs"), "fn main() { }\n").unwrap();

        let mut s = spawn_bivvy_with_timeout(&["run"], temp.path(), SHORT_TIMEOUT);

        let output = read_to_eof(&mut s);
        assert!(!output.contains("Run again?"), "{output}");
        assert!(output.contains("1 run"), "{output}");
        assert_exit_code(&s, 0);
        assert_eq!(runs(temp.path()), 2);
    }
}

#[test]
fn step_with_its_own_question_asks_and_runs_every_time() {
    let step = r#"    prompts:
      - {key: audience, question: "Who reads it", type: input, default: team}
    after: ["git config demo.audience '${audience}'"]"#;
    let temp = project("folder", false, step);

    for expected_runs in [1, 2] {
        let mut s = spawn_bivvy(&["run"], temp.path());
        wait_and_answer(&s, "Who reads it", KEY_ENTER, "Accept the default");
        let output = read_to_eof(&mut s);
        assert!(output.contains("1 run"), "{output}");
        assert_exit_code(&s, 0);
        assert_eq!(runs(temp.path()), expected_runs);
    }
}

#[test]
fn step_that_passes_after_retry_in_the_menu_is_recorded_as_a_pass() {
    for parallel in [false, true] {
        let temp = setup_project_with_git(&format!(
            r#"
app_name: "RetriedFailure"
settings:
  parallel: {parallel}
steps:
  verify:
    title: "Verify tag"
    command: "git rev-parse -q --verify refs/tags/tried || (git tag tried && git rev-parse -q --verify refs/tags/missing)"
    input_files: ["src/**"]
workflows:
  default:
    steps: [verify]
"#
        ));

        let mut s = spawn_bivvy(&["run"], temp.path());
        wait_and_answer(&s, "How do you want to proceed?", KEY_ENTER, "Retry");
        let output = read_to_eof(&mut s);
        assert!(output.contains("✓ verify"), "{output}");
        assert_exit_code(&s, 0);

        let results = saved_results(temp.path());
        let records = results["steps"]["verify"].as_object().unwrap();
        assert!(
            records.values().all(|record| record["result"] == "pass"),
            "{results}"
        );
        let last_runs = results["last_runs"]["verify"].as_object().unwrap();
        assert!(
            last_runs.values().all(|run| run["outcome"] == "pass"),
            "{results}"
        );

        let mut s = spawn_bivvy_with_timeout(&["run"], temp.path(), SHORT_TIMEOUT);
        let output = read_to_eof(&mut s);
        assert!(output.contains("1 already satisfied"), "{output}");
        assert_exit_code(&s, 0);
    }
}

#[test]
fn tree_mode_reuses_a_pass_without_asking() {
    for parallel in [false, true] {
        let temp = project("tree", parallel, "    prompt_on_rerun: true");
        run_bivvy_silently(temp.path(), RUN_WITHOUT_QUESTIONS);

        let mut s = spawn_bivvy_with_timeout(&["run"], temp.path(), SHORT_TIMEOUT);

        let output = read_to_eof(&mut s);
        assert!(!output.contains("Run again?"), "{output}");
        assert!(output.contains("1 already satisfied"), "{output}");
        assert_exit_code(&s, 0);
        assert_eq!(runs(temp.path()), 1);
    }
}

#[test]
fn step_force_still_asks_for_confirm_and_sensitive() {
    for (mode, parallel) in [
        ("folder", false),
        ("folder", true),
        ("tree", false),
        ("tree", true),
    ] {
        for (setting, question) in [
            ("confirm: true", "Write report?"),
            ("sensitive: true", "Handles sensitive data. Continue?"),
        ] {
            let temp = project(mode, parallel, &format!("    force: true\n    {setting}"));

            let mut s = spawn_bivvy(&["run"], temp.path());
            wait_and_answer(&s, question, KEY_N, "Decline the forced step");
            let output = read_to_eof(&mut s);
            assert!(output.contains("Skipped"), "{output}");
            assert_exit_code(&s, 0);
            assert_eq!(runs(temp.path()), 0, "{setting}");

            let mut s = spawn_bivvy(&["run"], temp.path());
            wait_and_answer(&s, question, KEY_Y, "Accept the forced step");
            let output = read_to_eof(&mut s);
            assert!(output.contains("1 run"), "{output}");
            assert_exit_code(&s, 0);
            assert_eq!(runs(temp.path()), 1, "{setting}");
        }
    }
}

#[test]
fn cli_force_does_not_ask_for_confirm() {
    for flags in [["run", "--force=report"], ["run", "--force-all"]] {
        let temp = project("folder", false, "    confirm: true");

        let mut s = spawn_bivvy_with_timeout(&flags, temp.path(), SHORT_TIMEOUT);

        let output = read_to_eof(&mut s);
        assert!(!output.contains("Write report?"), "{output}");
        assert!(output.contains("1 run"), "{output}");
        assert_exit_code(&s, 0);
        assert_eq!(runs(temp.path()), 1);
    }
}

#[test]
fn failure_skipped_from_the_menu_is_not_a_pass() {
    let config = |mode: &str, parallel: bool| {
        format!(
            r#"
app_name: "SkippedFailure"
settings:
  parallel: {parallel}
  state:
    mode: {mode}
steps:
  verify:
    title: "Verify marker"
    command: "git ls-files --error-unmatch marker.txt"
    input_files: ["src/**"]
workflows:
  default:
    steps: [verify]
"#
        )
    };
    for (mode, parallel) in [
        ("folder", false),
        ("folder", true),
        ("tree", false),
        ("tree", true),
    ] {
        let temp = setup_project_with_git(&config(mode, parallel));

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
        assert!(output.contains("✗ verify"), "{output}");
        assert_exit_code(&s, 0);

        let output = bivvy_assert_cmd(temp.path())
            .args(["run", "--non-interactive", "--json"])
            .output()
            .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(1), "{report}");
        assert_eq!(report["steps"][0]["ran"], true, "{report}");
        assert_eq!(report["steps"][0]["decision"], "failed", "{report}");

        let results = saved_results(temp.path());
        let records = results["steps"]["verify"].as_object().unwrap();
        assert_eq!(records.len(), 1, "{results}");
        assert!(
            records.values().all(|record| record["result"] == "fail"),
            "{results}"
        );
    }
}

fn change_source(project: &Path) {
    fs::write(project.join("src/main.rs"), "fn main() { }\n").unwrap();
}

fn git_tag(project: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("tag")
        .args(args)
        .current_dir(project)
        .env("HOME", project_test_home(project))
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn file_edited_while_a_failure_menu_is_open_is_noticed() {
    for parallel in [false, true] {
        let temp = setup_project_with_git(&format!(
            r#"
app_name: "SkippedAfterEdit"
settings:
  parallel: {parallel}
steps:
  verify:
    title: "Verify tag"
    command: "git rev-parse -q --verify refs/tags/released"
    force: true
  report:
    title: "Write report"
    command: "git log --oneline --output=$(mktemp report-XXXXXX)"
    input_files: ["src/**"]
    depends_on: [verify]
workflows:
  default:
    steps: [verify, report]
"#
        ));
        git_tag(temp.path(), &["released"]);
        run_bivvy_silently(temp.path(), RUN_WITHOUT_QUESTIONS);
        assert_eq!(runs(temp.path()), 1);
        git_tag(temp.path(), &["-d", "released"]);

        let mut s = spawn_bivvy(&["run"], temp.path());
        wait_for(&s, "How do you want to proceed?", "Open the failure menu");
        change_source(temp.path());
        send_keys(&s, ARROW_DOWN);
        std::thread::sleep(std::time::Duration::from_millis(100));
        send_key(&s, KEY_ENTER);

        let output = read_to_eof(&mut s);
        assert!(output.contains("✓ report"), "{output}");
        assert_exit_code(&s, 0);
        assert_eq!(runs(temp.path()), 2);
    }
}

#[test]
fn file_edited_while_a_question_is_open_counts_for_the_step_that_asked() {
    let own_question = r#"    prompts:
      - {key: audience, question: "Who reads it", type: input, default: team}"#;
    for (parallel, step, question, answer) in [
        (false, "    confirm: true", "Write report?", KEY_Y),
        (true, "    confirm: true", "Write report?", KEY_Y),
        (false, own_question, "Who reads it", KEY_ENTER),
        (true, own_question, "Who reads it", KEY_ENTER),
    ] {
        let temp = project("folder", parallel, step);

        let mut s = spawn_bivvy(&["run"], temp.path());
        wait_for(&s, question, "Ask before running");
        change_source(temp.path());
        send_key(&s, answer);
        let output = read_to_eof(&mut s);
        assert!(output.contains("1 run"), "{output}");
        assert_exit_code(&s, 0);
        assert_eq!(runs(temp.path()), 1);

        let mut s = spawn_bivvy_with_timeout(&["run"], temp.path(), SHORT_TIMEOUT);
        let output = read_to_eof(&mut s);
        assert!(output.contains("1 already satisfied"), "{output}");
        assert_exit_code(&s, 0);
        assert_eq!(runs(temp.path()), 1);
    }
}

#[test]
fn file_edited_while_a_declined_question_is_open_is_noticed() {
    for parallel in [false, true] {
        let temp = setup_project_with_git(&format!(
            r#"
app_name: "DeclinedQuestion"
settings:
  parallel: {parallel}
  max_parallel: 1
steps:
  ask:
    title: "Ask first"
    command: "git status"
    input_files: ["src/**"]
    prompt_on_rerun: true
  report:
    title: "Write report"
    command: "git log --oneline --output=$(mktemp report-XXXXXX)"
    input_files: ["src/**"]
    depends_on: [ask]
workflows:
  default:
    steps: [ask, report]
"#
        ));
        run_bivvy_silently(temp.path(), RUN_WITHOUT_QUESTIONS);
        assert_eq!(runs(temp.path()), 1);

        let mut s = spawn_bivvy(&["run"], temp.path());
        wait_for(&s, "with the same inputs. Run again?", "Ask to run again");
        change_source(temp.path());
        send_key(&s, KEY_N);

        let output = read_to_eof(&mut s);
        assert!(output.contains("✓ report"), "{output}");
        assert_exit_code(&s, 0);
        assert_eq!(runs(temp.path()), 2);
    }
}

fn saved_results(project: &Path) -> serde_json::Value {
    let state = project_test_home(project).join(".bivvy");
    let file = ["projects", "repos"]
        .iter()
        .filter_map(|scope| fs::read_dir(state.join(scope)).ok())
        .flatten()
        .map(|entry| entry.unwrap().path().join("step-results.json"))
        .find(|path| path.exists())
        .expect("step-results.json was not saved");
    serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap()
}
