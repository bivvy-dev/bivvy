//! System tests for which steps of an included workflow ask a question.
#![cfg(unix)]

use tempfile::TempDir;

use super::helpers::*;

fn project(inner: &str, outer: &str) -> TempDir {
    setup_project_with_git(&format!(
        r#"
app_name: "IncludedQuestions"
steps:
  prepare:
    title: "Prepare release"
    command: "git status --short"
    confirm: true
  publish:
    title: "Publish notes"
    command: "git log --oneline"
    confirm: true
    depends_on: [prepare]
workflows:
  checks:
    steps: [prepare]
    {inner}
  default:
    steps: [{{ workflow: checks }}, publish]
    {outer}
"#
    ))
}

#[test]
fn non_interactive_workflow_still_asks_for_included_steps() {
    let temp = project("", "settings: { non_interactive: true }");

    let mut s = spawn_bivvy(&["run"], temp.path());
    wait_and_answer(&s, "Prepare release?", KEY_Y, "Ask for the included step");
    let output = read_to_eof(&mut s);

    assert!(!output.contains("Publish notes?"), "{output}");
    assert!(output.contains("2 run"), "{output}");
    assert_exit_code(&s, 0);
}

#[test]
fn override_stops_the_question_of_an_included_step() {
    let temp = project("", "overrides: { prepare: { non_interactive: true } }");

    let mut s = spawn_bivvy(&["run"], temp.path());
    expect_or_dump(&mut s, "Publish notes?", "Ask for the workflow's own step");
    send_key(&s, KEY_Y);
    let output = read_to_eof(&mut s);

    assert!(output.contains("2 run"), "{output}");
    assert_exit_code(&s, 0);
}

#[test]
fn auto_run_steps_leaves_included_steps_to_the_project_default() {
    let temp = setup_project_with_git(
        r#"
app_name: "IncludedQuestions"
settings:
  defaults:
    auto_run: false
steps:
  prepare:
    title: "Prepare release"
    command: "git status --short"
  publish:
    title: "Publish notes"
    command: "git log --oneline"
    depends_on: [prepare]
workflows:
  checks:
    steps: [prepare]
  default:
    steps: [{ workflow: checks }, publish]
    auto_run_steps: true
"#,
    );

    let mut s = spawn_bivvy(&["run"], temp.path());
    wait_and_answer(
        &s,
        "Run Prepare release?",
        KEY_Y,
        "Ask for the included step",
    );
    let output = read_to_eof(&mut s);

    assert!(!output.contains("Run Publish notes?"), "{output}");
    assert!(output.contains("2 run"), "{output}");
    assert_exit_code(&s, 0);
}

#[test]
fn non_interactive_flag_stops_the_questions_of_included_steps() {
    let temp = project("settings: { non_interactive: false }", "");

    let mut s = spawn_bivvy(&["run", "--non-interactive"], temp.path());
    let output = read_to_eof(&mut s);

    assert!(!output.contains("Prepare release?"), "{output}");
    assert!(!output.contains("Publish notes?"), "{output}");
    assert!(output.contains("2 run"), "{output}");
    assert_exit_code(&s, 0);
}
