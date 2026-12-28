//! Tests for steps that need other steps to have passed (`requires_passed`).

use std::path::Path;

use crate::reuse_project::{Case, Report, ReuseProject};

mod advice;
#[cfg(unix)]
mod attempts;
mod config_errors;
mod recorded_passes;
mod runs_in_the_same_run;

const ONLY_LINT: &str = "bivvy run --only lint";

const STEP_LINT: &str = "bivvy run --step lint";

const FORCE_LINT: &str = "bivvy run --only lint --force lint";

const BOTH: &str = "bivvy run --only lint,test";

const TEST_NEEDS_LINT: &str = r#"
steps:
  lint:
    command: "{count:lint}"
    input_files: ["src/**"]
  test:
    command: "{count:test}"
    input_files: ["src/**"]
    requires_passed: [lint]
workflows:
  default:
    steps: [test, lint]
  release:
    steps: [test]
"#;

fn no_valid_pass(step: &str, cause: &str, command: &str) -> String {
    format!("Blocked (required step '{step}' has no valid pass: {cause}; run it with: {command})")
}

fn blocked_in_the_run(cause: &str, command: &str) -> String {
    format!("Blocked (required step 'lint' {cause}; run them together with: {command})")
}

/// Run the command the block message of `step` ends with.
fn follow(project: &ReuseProject, report: &Report, step: &str) -> Report {
    follow_in(project, &project.root, report, step)
}

fn follow_in(project: &ReuseProject, folder: &Path, report: &Report, step: &str) -> Report {
    let (_, command) = report
        .reason(step)
        .rsplit_once(" with: bivvy run ")
        .unwrap();
    let args: Vec<&str> = command.trim_end_matches(')').split(' ').collect();
    let followed = project.run_in(folder, &args, &[]);
    assert_eq!(followed.exit_code, Some(0), "{args:?}: {}", followed.stderr);
    followed
}

fn assert_blocked(report: &Report, step: &str, reason: &str, case: Case) {
    assert_eq!(report.reason(step), reason, "{case:?}");
    assert_eq!(report.step(step)["decision"], "blocked", "{case:?}");
    assert_eq!(report.step(step)["ran"], false, "{case:?}");
    assert_eq!(
        report.step(step)["block_reason"],
        "required_steps_not_passed",
        "{case:?}"
    );
    assert_eq!(report.exit_code, Some(6), "{case:?}: {}", report.stderr);
}

/// A project where `test` needs `lint`, and `between` runs after `lint` and before `test`.
fn project_with_a_step_between(case: Case, lint: &str, between: &str) -> ReuseProject {
    let lint: String = lint
        .trim_matches('\n')
        .lines()
        .map(|line| format!("    {line}\n"))
        .collect();
    ReuseProject::new(
        case,
        "",
        &format!(
            r#"
steps:
  lint:
{lint}  between:
    command: "{between}"
    force: true
    depends_on: [lint]
  test:
    command: "{{count:test}}"
    force: true
    depends_on: [between]
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, between, test]
"#
        ),
    )
}

const LINT_WITH_OUTPUT: &str = r#"
command: "{count:lint}; mkdir -p dist; touch dist/report.txt"
input_files: ["src/**"]
check: {type: presence, target: dist/report.txt, kind: file}
"#;

const COUNTED_LINT: &str = r#"
command: "{count:lint}"
input_files: ["src/**"]
"#;
