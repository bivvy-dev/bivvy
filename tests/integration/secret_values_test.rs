//! Tests that values of variables and prompts with secret names are never shown or saved.

use std::fs;

use crate::reuse_project::{Case, Report, ReuseProject, ALL_CASES};

const SECRET: &str = "swordfish-0451";

const STEPS: &str = r#"
steps:
  watch:
    command: "{count:watch}; printf 'sent %s\n' '${api_token}'"
    input_files: ["src/**"]
    check: {type: change, kind: command, target: "cat src/lib.rs; echo ${api_token}"}
  unreadable:
    command: "git --version"
    check: {type: change, kind: command, target: "echo ${api_token}; exit 3"}
  checked:
    command: "git --version"
    check: {type: execution, command: "test -n '${api_token}'"}
  present:
    command: "git --version"
    check: {type: presence, command: "test -n '${api_token}'"}
  stale:
    command: "git --version"
    checks:
      - {type: execution, name: fresh, command: "test '${api_token}' = other"}
  referring:
    command: "git --version"
    satisfied_when: [{ref: stale.fresh}]
  guarded:
    command: "echo ${api_token}"
    precondition: {type: execution, command: "test '${api_token}' = other"}
  failing:
    command: "echo 'refused ${api_token}' >&2; exit 3"
  hooked:
    command: "git --version"
    before: ["echo 'hook ${api_token}' >&2; exit 4"]
  finished:
    command: "git --version"
    after: ["echo 'hook ${api_token}' >&2; exit 4"]
    after_always: true
  dependent:
    command: "git --version"
    requires_passed: [stale]
workflows:
  default:
    steps: [watch, unreadable, checked, present, stale, referring, guarded, failing, hooked, finished, dependent]
"#;

fn project_with_a_secret_var(case: Case) -> ReuseProject {
    let config = format!("vars:\n  api_token: {{command: \"cat '{{outside}}token'\"}}\n{STEPS}");
    let project = ReuseProject::new(case, "", &config);
    fs::write(project.outside("token"), SECRET).unwrap();
    project
}

fn assert_hidden(text: &str, context: &str) {
    if let Some(position) = text.find(SECRET) {
        let start = text[..position].rfind('\n').map_or(0, |start| start + 1);
        let end = text[position..]
            .find('\n')
            .map_or(text.len(), |end| position + end);
        panic!("{context}: {}", &text[start..end]);
    }
}

fn assert_hidden_everywhere(project: &ReuseProject, context: &str) {
    for args in [
        &["run", "--non-interactive"][..],
        &["run", "--non-interactive", "--verbose"],
        &["run", "--non-interactive", "--json"],
        &["run", "--non-interactive", "--json", "--force-all"],
        &["run", "--non-interactive", "--dry-run"],
        &["run", "--non-interactive", "--json", "--dry-run"],
        &["last"],
        &["last", "--json"],
        &["history", "--detail"],
        &["status", "--verbose"],
    ] {
        let (_, printed) = project.bivvy(args);
        assert_hidden(&printed, &format!("{context} {args:?}"));
    }
    assert_hidden(&project.saved_text(), &format!("{context}: saved files"));
}

fn report_with_failures(project: &ReuseProject) -> Report {
    let report = project.run(&[]);
    assert_eq!(report.exit_code, Some(1), "{}", report.stderr);
    report
}

#[test]
fn secret_vars_are_never_shown_or_saved() {
    for case in ALL_CASES {
        let project = project_with_a_secret_var(case);

        let report = report_with_failures(&project);
        assert_eq!(
            report.step("watch")["output"]["stdout"],
            "sent ***\n",
            "{case:?}"
        );
        assert_eq!(report.step("guarded")["command"], "echo ***");
        let blocked = report.reason("guarded");
        assert!(blocked.contains("${api_token}"), "{case:?}: {blocked}");
        assert_eq!(report.step("failing")["output"]["stderr"], "refused ***\n");
        assert!(report.reason("hooked").contains("[REDACTED]"), "{case:?}");

        assert_hidden_everywhere(&project, &format!("{case:?}"));
        let saved = project.saved_text();
        assert!(
            saved.contains("target: cat src/lib.rs; echo ${api_token}"),
            "{case:?}"
        );
        assert!(saved.contains("baseline_established"), "{case:?}");
    }
}

#[test]
fn secret_that_changes_makes_its_change_check_run_the_step() {
    for case in ALL_CASES {
        let project = project_with_a_secret_var(case);
        report_with_failures(&project);
        assert_eq!(report_with_failures(&project).step("watch")["ran"], false);

        fs::write(project.outside("token"), "another-0451").unwrap();

        assert_eq!(report_with_failures(&project).step("watch")["ran"], true);
        assert_eq!(project.count("watch"), 2, "{case:?}");
    }
}

#[test]
fn secret_prompt_answers_are_never_shown_or_saved() {
    for case in ALL_CASES {
        let prompt = format!(
            "    prompts:\n      - {{key: api_token, question: Token, type: input, default: {SECRET}}}\n    input_files: [\"src/**\"]\n"
        );
        let config = STEPS.replacen("    input_files: [\"src/**\"]\n", &prompt, 1);
        assert_ne!(config, STEPS);
        let project = ReuseProject::new(case, "", &config);

        let report = report_with_failures(&project);
        assert_eq!(
            report.step("watch")["output"]["stdout"],
            "sent ***\n",
            "{case:?}"
        );

        assert_hidden_everywhere(&project, &format!("{case:?}"));
    }
}

#[test]
fn vars_named_in_secret_env_are_hidden() {
    for case in ALL_CASES {
        let config = format!("vars:\n  passphrase: {SECRET}\n{STEPS}")
            .replace("${api_token}", "${passphrase}");
        let project = ReuseProject::new(case, "  secret_env: [passphrase]", &config);

        report_with_failures(&project);

        assert_hidden_everywhere(&project, &format!("{case:?}"));
    }
}
