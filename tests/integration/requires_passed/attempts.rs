//! Tests that required steps are checked at the start of every attempt.

use std::fs;
use std::process::Child;
use std::time::Duration;

use crate::reuse_project::{
    assert_ran, assert_reused, Case, Report, ReuseProject, ALL_CASES, CHANGED_SINCE, FOLDER_CASES,
    TREE_CASES,
};
use crate::support::{spawn_bivvy_run, wait_until, write_project};

use super::{
    assert_blocked, blocked_in_the_run, follow, no_valid_pass, BOTH, ONLY_LINT, TEST_NEEDS_LINT,
};

const WAIT: Duration = Duration::from_secs(30);

fn test_that_edits_an_input_and_fails_once() -> String {
    TEST_NEEDS_LINT.replacen(
        "command: \"{count:test}\"",
        r#"command: "{count:test}; if [ ! -f '{outside}tried' ]; then touch '{outside}tried'; printf 'edited' > src/lib.rs; exit 1; fi"
    retry: 1"#,
        1,
    )
}

#[test]
fn automatic_retry_is_blocked_when_the_failed_attempt_changed_an_input() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &test_that_edits_an_input_and_fails_once());

        let report = project.run(&[]);

        assert_eq!(
            report.reason("test"),
            blocked_in_the_run(
                "passed in this run, but its input files changed afterwards: src/lib.rs",
                BOTH
            ),
            "{case:?}"
        );
        assert_eq!(report.exit_code, Some(1), "{case:?}");
        let test = report.step("test");
        assert_eq!(test["decision"], "blocked", "{case:?}");
        assert_eq!(test["block_reason"], "required_steps_not_passed");
        assert_eq!(test["ran"], true, "{case:?}");
        assert_eq!(test["attempts"], 1, "{case:?}");
        assert_eq!(test["exit_code"], 1, "{case:?}");
        assert_eq!(project.count("lint"), 1, "{case:?}");
        assert_eq!(project.count("test"), 1, "{case:?}");

        assert_ran(&follow(&project, &report, "test"), "test", case);
    }
}

#[test]
fn automatic_retry_waits_for_a_stale_required_step_that_has_not_run_yet() {
    for case in ALL_CASES {
        let config = test_that_edits_an_input_and_fails_once()
            .replace("input_files:", "run_lock: true\n    input_files:");
        let project = ReuseProject::new(case, ONE_SLOT, &config);
        assert_ran(&project.run(&["--only", "lint"]), "lint", case);

        let report = project.run(&[]);

        assert_ran(&report, "lint", case);
        assert_ran(&report, "test", case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
        assert_eq!(project.count("test"), 2, "{case:?}");
        assert_reused(&project.run(&[]), "test", case);
    }
}

#[test]
fn change_by_the_dependents_precondition_is_noticed_beside_a_running_step() {
    let config = r#"
steps:
  lint:
    command: "{count:lint}"
    input_files: ["src/**"]
  slow:
    command: "i=0; while [ ! -f '{outside}edited' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done; sleep 1"
    input_files: ["docs/**"]
  test:
    command: "{count:test}"
    precondition: {type: execution, command: "printf 'edited' > src/lib.rs; touch '{outside}edited'"}
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, slow, test]
"#;
    for case in [FOLDER_CASES[1], TREE_CASES[1]] {
        let project = ReuseProject::new(case, "", config);

        let report = project.run(&[]);

        assert_blocked(
            &report,
            "test",
            &blocked_in_the_run(
                "passed in this run, but its input files changed afterwards: src/lib.rs",
                BOTH,
            ),
            case,
        );
        assert_eq!(report.step("slow")["decision"], "passed", "{case:?}");
        assert_eq!(project.count("test"), 0, "{case:?}");
    }
}

const ONE_SLOT: &str = "  run_slots:\n    budget: 1\n    wait_timeout: \"60s\"";

/// Another project's run that keeps the only run slot until the flag `release` is set.
struct SlotHolder<'p> {
    project: &'p ReuseProject,
    child: Child,
}

impl<'p> SlotHolder<'p> {
    fn start(project: &'p ReuseProject) -> Self {
        let folder = project.outside("holder");
        write_project(
            &folder,
            &format!(
                "app_name: holder\nsettings:\n{ONE_SLOT}\nsteps:\n  hold:\n    command: \"touch '{holding}'; i=0; while [ ! -f '{release}' ] && [ $i -lt 1200 ]; do sleep 0.05; i=$((i+1)); done\"\nworkflows:\n  default:\n    steps: [hold]\n",
                holding = project.outside("holding").display(),
                release = project.outside("release").display(),
            ),
        );
        let args = ["run", "--non-interactive"];
        let holder = Self {
            project,
            child: spawn_bivvy_run(&folder, &project.home, &args),
        };
        wait_until(WAIT, "the slot to be held", || {
            project.outside("holding").exists()
        });
        holder
    }
}

impl Drop for SlotHolder<'_> {
    fn drop(&mut self) {
        let _ = fs::write(self.project.outside("release"), "");
        let _ = self.child.wait();
    }
}

fn is_waiting_for_a_slot(project: &ReuseProject) -> bool {
    fs::read_dir(project.home.join(".bivvy/logs"))
        .into_iter()
        .flatten()
        .filter_map(|entry| fs::read_to_string(entry.unwrap().path()).ok())
        .any(|log| log.contains("step_waiting"))
}

fn run_test_after(project: &ReuseProject, change: impl FnOnce()) -> Report {
    let holder = SlotHolder::start(project);
    let run = spawn_bivvy_run(
        &project.root,
        &project.home,
        &["run", "--non-interactive", "--json", "--only", "test"],
    );
    wait_until(WAIT, "the dependent to wait for a slot", || {
        is_waiting_for_a_slot(project)
    });
    change();
    drop(holder);
    Report::from_output(&run.wait_with_output().unwrap())
}

#[test]
fn change_while_the_dependent_waits_for_a_slot_blocks_it() {
    let config = TEST_NEEDS_LINT.replacen(
        "command: \"{count:lint}\"",
        "command: \"{count:lint}; mkdir -p dist; touch dist/report.txt\"\n    check: {type: presence, target: dist/report.txt, kind: file}",
        1,
    );
    type Change = fn(&ReuseProject);
    let edit: Change = |project| project.edit("src/lib.rs", "pub fn second() {}\n");
    let delete: Change = |project| {
        fs::remove_file(project.root.join("dist/report.txt")).unwrap();
    };
    let deleted = "check failed: \u{2717} dist/report.txt not found";
    let force_lint = "bivvy run --only lint --force lint";
    let blocked_after = |case: Case, change: Change, cause: &str, command: &str| {
        let project = ReuseProject::new(case, ONE_SLOT, &config);
        assert_ran(&project.run(&["--only", "lint"]), "lint", case);

        let report = run_test_after(&project, || change(&project));

        assert_blocked(
            &report,
            "test",
            &no_valid_pass("lint", cause, command),
            case,
        );
        assert_eq!(project.count("test"), 0, "{case:?}");
        let last_runs = &project.saved_results()["last_runs"];
        assert!(last_runs["test"].is_null(), "{case:?}: {last_runs}");

        follow(&project, &report, "test");
        assert_ran(&project.run(&["--only", "test"]), "test", case);
    };
    for case in ALL_CASES {
        blocked_after(case, edit, CHANGED_SINCE, force_lint);
        blocked_after(case, delete, deleted, ONLY_LINT);
    }
}

#[test]
fn dependent_that_waited_for_a_slot_runs_when_nothing_changed() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, ONE_SLOT, TEST_NEEDS_LINT);
        assert_ran(&project.run(&["--only", "lint"]), "lint", case);

        let report = run_test_after(&project, || ());

        assert_ran(&report, "test", case);
        assert_eq!(project.count("lint"), 1, "{case:?}");
    }
}

/// A project where `second` reads the state of `lint`, then waits in the check of `slow` until
/// `third` has made `lint` run and has run `last_change`.
fn project_with_a_late_request(case: Case, last_change: &str) -> ReuseProject {
    let project = ReuseProject::new(
        case,
        "",
        &format!(
            r#"
steps:
  lint:
    command: "{{count:lint}}"
    input_files: ["src/**"]
  slow:
    command: "git status"
    input_files: ["docs/**"]
    check: {{type: execution, command: "test ! -f '{{outside}}edited' || {{ touch '{{outside}}checking'; i=0; while [ ! -f '{{outside}}third' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done; }}"}}
  second:
    command: "{{count:second}}"
    precondition: {{type: execution, command: "printf 'edited' > src/lib.rs; touch '{{outside}}edited'"}}
    requires_passed: [lint, slow]
  pause:
    command: "i=0; while [ ! -f '{{outside}}checking' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done"
    force: true
  third:
    command: "{{count:third}}; {last_change}; touch '{{outside}}third'"
    depends_on: [pause]
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, slow, second, pause, third]
"#
        ),
    );
    assert_ran(&project.run(&["--step", "lint,slow"]), "lint", case);
    project
}

#[test]
fn late_request_does_not_run_a_required_step_twice() {
    for case in [FOLDER_CASES[1], TREE_CASES[1]] {
        let project = project_with_a_late_request(case, "printf 'edited again' > src/lib.rs");

        let report = project.run(&[]);

        assert_blocked(
            &report,
            "second",
            &blocked_in_the_run(
                "passed in this run, but its input files changed afterwards: src/lib.rs",
                "bivvy run --only lint,second",
            ),
            case,
        );
        assert_eq!(report.step("lint")["decision"], "passed", "{case:?}");
        assert_eq!(report.step("third")["decision"], "passed", "{case:?}");
        assert_eq!(project.count("lint"), 2, "{case:?}");
        assert_eq!(project.count("second"), 0, "{case:?}");
    }
}

#[test]
fn late_request_for_a_step_that_passed_meanwhile_reports_that_it_ran() {
    for case in [FOLDER_CASES[1], TREE_CASES[1]] {
        let project = project_with_a_late_request(case, "git status");

        let report = project.run(&[]);

        for step in ["lint", "second", "third"] {
            assert_ran(&report, step, case);
        }
        assert_eq!(project.count("lint"), 2, "{case:?}");
        assert_eq!(project.count("second"), 1, "{case:?}");
    }
}

/// Steps where `second` looks at `lint` after its first attempt failed and before its second
/// attempt starts, because the checks of `slow`, `base` and `last` wait for each other.
const LOOK_BETWEEN_ATTEMPTS: &str = r#"
steps:
  base:
    command: "git status"
    input_files: ["docs/**"]
    check: {type: execution, command: "test ! -f '{outside}tried' || { touch '{outside}retrying'; i=0; while [ ! -f '{outside}looked' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done; }"}
  lint:
    command: "{count:lint}; if [ -f '{outside}edited' ] && [ ! -f '{outside}tried' ]; then touch '{outside}tried'; exit 1; fi"
    input_files: ["src/**"]
    retry: 1
    requires_passed: [base]
  slow:
    command: "git status"
    input_files: ["docs/**"]
    check: {type: execution, command: "test ! -f '{outside}edited' || { touch '{outside}checking'; i=0; while [ ! -f '{outside}retrying' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done; }"}
  last:
    command: "git status"
    input_files: ["docs/**"]
    check: {type: execution, command: "test ! -f '{outside}retrying' || touch '{outside}looked'"}
  second:
    command: "{count:second}"
    precondition: {type: execution, command: "test -f '{outside}edited' || { printf 'edited' > src/lib.rs; touch '{outside}edited'; }"}
    requires_passed: [slow, lint, last]
  pause:
    command: "i=0; while [ ! -f '{outside}checking' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done"
    force: true
  third:
    command: "{count:third}"
    depends_on: [pause]
    requires_passed: [lint]
workflows:
  default:
    steps: [base, lint, slow, last, second, pause, third]
"#;

#[test]
fn dependent_waits_while_a_late_required_step_is_between_two_attempts() {
    for case in [FOLDER_CASES[1], TREE_CASES[1]] {
        let project = ReuseProject::new(case, "", LOOK_BETWEEN_ATTEMPTS);
        assert_ran(
            &project.run(&["--step", "base,lint,slow,last"]),
            "lint",
            case,
        );

        let report = project.run(&[]);

        for step in ["lint", "second", "third"] {
            assert_ran(&report, step, case);
        }
        assert_eq!(report.step("lint")["attempts"], 2, "{case:?}");
        assert_eq!(project.count("lint"), 3, "{case:?}");
        assert_eq!(project.count("second"), 1, "{case:?}");
    }
}
