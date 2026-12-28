//! Tests for what bivvy says about why a step ran, or why it did not have to.

use crate::reuse_project::{
    assert_ran, assert_ran_because, one_step, Case, ReuseProject, ALL_CASES, CHANGED_SINCE,
};

const STAMP: &str = "command: \"{count:stamp}; wc -l < '{outside}stamp.count' > stamp.txt\"";

#[test]
fn reason_names_the_files_a_step_changed_while_it_ran() {
    let many = "command: \"{count:stamp}; for name in a b c d e; do wc -l < '{outside}stamp.count' > $name.txt; done\"";
    for case in ALL_CASES {
        for (fields, files) in [
            (STAMP, "stamp.txt"),
            (many, "a.txt, b.txt, c.txt and 2 more"),
        ] {
            let project = ReuseProject::new(case, "", &one_step("stamp", fields));
            assert_ran(&project.run(&[]), "stamp", case);

            let reason = format!("inputs changed during the last run in this folder: {files}");
            assert_ran_because(&project.run(&[]), "stamp", &reason, case);
        }
    }
}

const LINT_AND_STAMP: &str = r#"
steps:
  lint:
    command: "{count:lint}"
  stamp:
    command: "{count:stamp}; wc -l < '{outside}stamp.count' > stamp.txt"
    depends_on: [lint]
workflows:
  default:
    steps: [lint, stamp]
"#;

#[test]
fn reason_says_that_another_step_changed_the_inputs() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", LINT_AND_STAMP);
        assert_ran(&project.run(&[]), "lint", case);

        assert_ran_because(&project.run(&[]), "lint", CHANGED_SINCE, case);
    }
}

fn printed(project: &ReuseProject, args: &[&str]) -> String {
    let (_, printed) = project.bivvy(&[&["run", "--non-interactive"], args].concat());
    printed
}

fn assert_reason_follows_header(printed: &str, reason: &str) {
    let mut lines = printed.lines();
    let header = lines
        .by_ref()
        .find(|line| line.starts_with("[1/1] lint"))
        .unwrap_or_else(|| panic!("{printed}"));
    assert_eq!(
        lines.next(),
        Some(format!("      Reason: {reason}").as_str()),
        "{header}: {printed}"
    );
}

const LINT_THAT_CAN_FAIL: &str =
    "command: \"{count:lint}; test ! -f '{outside}fail'\"\ninput_files: [\"src/**\"]\nretry: 1";

#[test]
fn verbose_flag_shows_once_why_a_step_ran() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &one_step("lint", LINT_THAT_CAN_FAIL));

        let first = printed(&project, &["--verbose"]);
        assert_reason_follows_header(&first, "no recorded result for the current inputs");

        project.edit("src/lib.rs", "pub fn second() {}\n");
        let changed = printed(&project, &["--verbose"]);
        assert_reason_follows_header(&changed, CHANGED_SINCE);

        project.set_flag("fail");
        let failed = printed(&project, &["--verbose", "--force", "lint"]);
        assert_reason_follows_header(&failed, "forced");
        assert_eq!(failed.matches("Reason:").count(), 1, "{case:?}: {failed}");
    }
}

#[test]
fn runs_without_the_verbose_flag_show_no_reason() {
    for case in ALL_CASES {
        for (settings, args) in [
            ("", &[][..]),
            ("  defaults:\n    output: verbose", &[]),
            ("", &["--quiet"]),
            ("", &["--quiet", "--verbose"]),
        ] {
            let config = one_step("lint", LINT_THAT_CAN_FAIL);
            let project = ReuseProject::new(case, settings, &config);

            let printed = printed(&project, args);

            assert_eq!(project.count("lint"), 1, "{case:?} {args:?}: {printed}");
            assert!(
                !printed.contains("Reason:"),
                "{case:?} {settings:?} {args:?}: {printed}"
            );
        }
    }
}

#[test]
fn steps_that_do_not_run_show_no_reason() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &one_step("lint", LINT_THAT_CAN_FAIL));

        let preview = printed(&project, &["--verbose", "--dry-run"]);
        assert!(!preview.contains("Reason:"), "{case:?}: {preview}");
        assert_eq!(project.count("lint"), 0, "{case:?}");

        assert_ran(&project.run(&[]), "lint", case);
        let skipped = printed(&project, &["--verbose"]);
        assert!(!skipped.contains("Reason:"), "{case:?}: {skipped}");
        assert_eq!(project.count("lint"), 1, "{case:?}");
    }
}

#[test]
fn verbose_flag_shows_a_long_reason_in_full() {
    let folder = "a-folder-with-a-long-name/".repeat(5);
    let fields = format!(
        "command: \"{{count:lint}}\"\ncheck: {{type: presence, target: {folder}, kind: file}}"
    );
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &one_step("lint", &fields));

        let printed = printed(&project, &["--verbose"]);

        let reason = format!("check failed: \u{2717} {folder} not found");
        assert_reason_follows_header(&printed, &reason);
    }
}

fn summary_after_a_pass(case: Case, fields: &str) -> String {
    let project = ReuseProject::new(case, "", &one_step("lint", fields));
    assert_ran(&project.run(&[]), "lint", case);
    project.run_as_text()
}

#[test]
fn summary_tells_a_recorded_pass_from_a_check() {
    let command = "command: \"{count:lint}; touch '{outside}done'\"\ninput_files: [\"src/**\"]";
    for case in ALL_CASES {
        let recorded = summary_after_a_pass(case, command);
        assert!(
            recorded.contains("Already passed (seconds ago with the same inputs)"),
            "{recorded}"
        );
        assert!(!recorded.contains("Check passed"), "{recorded}");

        let presence = "{type: presence, target: '{outside}done', kind: file}";
        let checked = summary_after_a_pass(case, &format!("{command}\ncheck: {presence}"));
        assert!(checked.contains("Check passed ("), "{checked}");
        assert!(!checked.contains("Already passed"), "{checked}");

        let fields = format!("{command}\nsatisfied_when: [{presence}]");
        let satisfied = summary_after_a_pass(case, &fields);
        assert!(satisfied.contains("Already satisfied ("), "{satisfied}");
        assert!(!satisfied.contains("Check passed"), "{satisfied}");
    }
}
