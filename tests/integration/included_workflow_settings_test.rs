//! End-to-end tests of which settings the steps of an included workflow run with.

use std::fs;
use std::path::Path;

use crate::reuse_project::{
    assert_ran, assert_reused, assert_satisfied, Case, ReuseProject, ALL_CASES,
};

const COUNTING_STEPS: &str = r#"
steps:
  included: {command: "{count:included}", input_files: ["src/**"]}
  own: {command: "{count:own}", input_files: ["src/**"]}
"#;

fn with_values(inner: &str, outer: &str, override_value: Option<&str>) -> String {
    let overrides = override_value
        .map(|value| {
            format!("    overrides: {{included: {{env: {{BIVVY_TEST_LEVEL: {value}}}}}}}\n")
        })
        .unwrap_or_default();
    format!(
        "{COUNTING_STEPS}
workflows:
  inner:
    steps: [included]
    env: {{BIVVY_TEST_LEVEL: {inner}}}
  default:
    steps: [workflow: inner, own]
    env: {{BIVVY_TEST_LEVEL: {outer}}}
{overrides}"
    )
}

#[test]
fn recorded_results_follow_the_env_of_the_workflow_that_writes_the_step() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &with_values("one", "one", None));
        let first = project.run(&[]);
        assert_ran(&first, "included", case);
        assert_ran(&first, "own", case);

        project.configure("", &with_values("one", "two", None));
        let outer_changed = project.run(&[]);
        assert_reused(&outer_changed, "included", case);
        assert_ran(&outer_changed, "own", case);

        project.configure("", &with_values("two", "two", None));
        let inner_changed = project.run(&[]);
        assert_ran(&inner_changed, "included", case);
        assert_reused(&inner_changed, "own", case);
    }
}

#[test]
fn recorded_results_follow_the_env_override_of_an_included_step() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &with_values("one", "one", None));
        project.run(&[]);

        project.configure("", &with_values("one", "one", Some("two")));
        let overridden = project.run(&[]);
        assert_ran(&overridden, "included", case);
        assert_reused(&overridden, "own", case);
        assert_reused(&project.run(&[]), "included", case);

        project.configure("", &with_values("one", "one", Some("three")));
        assert_ran(&project.run(&[]), "included", case);
        assert_eq!(project.count("included"), 3, "{case:?}");
        assert_eq!(project.count("own"), 1, "{case:?}");
    }
}

#[test]
fn override_env_hidden_by_the_shell_does_not_change_recorded_results() {
    for case in ALL_CASES {
        let shell = [("BIVVY_TEST_LEVEL", "shell")];
        let project = ReuseProject::new(case, "", &with_values("one", "one", Some("two")));
        assert_ran(&project.run_with_env(&[], &shell), "included", case);

        project.configure("", &with_values("one", "one", Some("three")));
        assert_reused(&project.run_with_env(&[], &shell), "included", case);
    }
}

fn checked_steps(case: Case, outer: &str) -> ReuseProject {
    let config = format!(
        r#"
steps:
  included: {{command: "{{count:included}}", check: {{type: presence, target: Cargo.toml, kind: file}}}}
  own: {{command: "{{count:own}}", check: {{type: presence, target: Cargo.toml, kind: file}}}}
workflows:
  inner:
    steps: [included]
  default:
    steps: [workflow: inner, own]
    {outer}
"#
    );
    ReuseProject::new(case, "", &config)
}

#[test]
fn force_all_in_a_workflow_leaves_included_steps_to_their_checks() {
    for case in ALL_CASES {
        let project = checked_steps(case, "force_all: true");
        let forced = project.run(&[]);
        assert_ran(&forced, "own", case);
        assert_satisfied(&forced, "included", case);

        let forced_by_flag = project.run(&["--force-all"]);
        assert_ran(&forced_by_flag, "own", case);
        assert_ran(&forced_by_flag, "included", case);
    }
}

#[test]
fn naming_an_included_step_in_force_runs_only_that_step() {
    for case in ALL_CASES {
        let report = checked_steps(case, "force: [included]").run(&[]);
        assert_ran(&report, "included", case);
        assert_satisfied(&report, "own", case);
    }
}

#[test]
fn env_override_of_a_required_step_keeps_its_pass_valid() {
    let config = with_values("one", "one", Some("two")).replace(
        r#"own: {command: "{count:own}""#,
        r#"own: {requires_passed: [included], command: "{count:own}""#,
    );
    assert!(config.contains("requires_passed"));
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &config);

        let first = project.run(&[]);
        assert_ran(&first, "included", case);
        assert_ran(&first, "own", case);

        let second = project.run(&[]);
        assert_reused(&second, "included", case);
        assert_reused(&second, "own", case);
    }
}

const SECRET: &str = "fake-secret-value";
const SECRET_STEPS: [&str; 6] = [
    "own_env",
    "own_file",
    "workflow_env",
    "workflow_file",
    "overridden",
    "failing",
];

fn project_with_secrets(case: Case) -> ReuseProject {
    let steps: String = SECRET_STEPS
        .iter()
        .map(|name| {
            let print = "printf '%s\\n' '${BIVVY_TEST_TOKEN}'";
            let end = match *name {
                "failing" => format!("{print} >&2; exit 1"),
                _ => print.to_string(),
            };
            let own_settings = match *name {
                "own_env" => format!("env: {{BIVVY_TEST_TOKEN: {SECRET}}}"),
                "own_file" => "env_file: .env.step".to_string(),
                _ => String::new(),
            };
            format!(
                "  {name}:\n    command: |-\n      {print} > '{{outside}}{name}'; {end}\n    {own_settings}\n"
            )
        })
        .collect();
    let config = format!(
        "steps:
{steps}
workflows:
  with_env:
    steps: [workflow_env, failing]
    env: {{BIVVY_TEST_TOKEN: {SECRET}}}
  with_file:
    steps: [workflow_file]
    env_file: .env.workflow
  default:
    steps: [own_env, own_file, overridden, workflow: with_file, workflow: with_env]
    overrides: {{overridden: {{env: {{BIVVY_TEST_TOKEN: {SECRET}}}}}}}
"
    );
    let project = ReuseProject::new(case, "", &config);
    for file in [".env.step", ".env.workflow"] {
        project.edit(file, &format!("BIVVY_TEST_TOKEN={SECRET}\n"));
    }
    project
}

fn text_of_files_in(folder: &Path) -> String {
    fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| {
            if path.is_dir() {
                text_of_files_in(&path)
            } else {
                String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned()
            }
        })
        .collect()
}

#[test]
fn secrets_reach_the_steps_and_are_neither_shown_nor_saved() {
    for case in ALL_CASES {
        let project = project_with_secrets(case);

        let report = project.run(&[]);

        for name in SECRET_STEPS {
            let received = fs::read_to_string(project.outside(name)).unwrap();
            assert!(received.trim_end() == SECRET, "{case:?} {name}");
            let step = report.step(name);
            assert!(step.to_string().contains("***"), "{case:?} {name}");
            assert!(!step.to_string().contains(SECRET), "{case:?} {name}");
        }
        assert!(!report.stderr.contains(SECRET), "{case:?}");
        let saved = text_of_files_in(&project.home);
        assert_eq!(
            saved.matches(r#""line":"***""#).count(),
            SECRET_STEPS.len(),
            "{case:?}"
        );
        assert!(!saved.contains(SECRET), "{case:?}");
    }
}

#[test]
fn secrets_are_not_saved_by_a_dry_run() {
    for case in ALL_CASES {
        let project = project_with_secrets(case);

        project.run(&["--dry-run"]);

        let saved = text_of_files_in(&project.home);
        assert!(saved.contains("Would run: printf"), "{case:?}");
        assert!(!saved.contains(SECRET), "{case:?}");
    }
}

#[test]
fn multi_line_secret_is_not_saved_when_a_step_prints_all_or_one_line_of_it() {
    const LINES: [&str; 2] = ["fake-first-line", "fake-second-line"];
    let config = format!(
        r#"
steps:
  prints: {{command: "printf '%s\\n' \"$BIVVY_TEST_TOKEN\"; printf '%s\\n' \"$BIVVY_TEST_TOKEN\" | tail -n 1", env: {{BIVVY_TEST_TOKEN: "{}"}}}}
workflows:
  default: {{steps: [prints]}}
"#,
        LINES.join("\\n")
    );
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &config);

        let report = project.run(&[]);

        assert_ran(&report, "prints", case);
        assert_eq!(report.step("prints")["output"]["stdout"], "***\n***\n");
        let saved = text_of_files_in(&project.home);
        assert_eq!(saved.matches(r#""line":"***""#).count(), 2, "{case:?}");
        for line in LINES {
            assert!(!saved.contains(line), "{case:?}");
        }
    }
}
