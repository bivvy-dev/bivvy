//! Tests that count how often Bivvy looks for the tools of a step.

use std::collections::HashSet;

use super::*;

const PACKAGE_NEEDS_BUILD: &str = r#"
steps:
  build:
    command: "echo run >> 'FOLDER/built'"
    requires: [counted]
    check: {type: presence, target: input.txt, kind: file}
  package:
    command: "echo run >> 'FOLDER/packaged'"
    requires_passed: [build]
workflows:
  default:
    steps: [build, package]
"#;

impl ToolProject {
    fn run_from(&self, start: Start, options: RunOptions) -> WorkflowResult {
        if start == Start::Library {
            return self.run_as_library_with(&options);
        }
        let ran = self.run(Attempt {
            interactive: start == Start::Interactive,
            options,
            ..Attempt::default()
        });
        ran.assert_nothing_asked();
        ran.result
    }

    fn lookups(&self) -> usize {
        self.runs("lookups")
    }
}

fn for_every_runner(act: impl Fn(Start, bool, &str)) {
    for start in EVERY_START {
        for parallel in [false, true] {
            act(start, parallel, &format!("{start:?} parallel={parallel}"));
        }
    }
}

fn dry_run() -> RunOptions {
    RunOptions {
        dry_run: true,
        ..RunOptions::default()
    }
}

#[test]
fn step_satisfied_by_its_own_conditions_looks_for_no_tool() {
    for_every_runner(|start, parallel, context| {
        for conditions in [
            format!("check: {PRESENT}"),
            format!("satisfied_when: [{PRESENT}]"),
        ] {
            let project = ToolProject::building_with(parallel, "counted", &conditions);
            for options in [RunOptions::default(), dry_run()] {
                let result = project.run_from(start, options);

                assert!(result.success, "{context} {conditions}");
                assert_eq!(project.runs("built"), 0, "{context} {conditions}");
                assert_eq!(project.lookups(), 0, "{context} {conditions}");
            }
        }
    });
}

#[test]
fn step_that_runs_or_reuses_a_result_looks_for_its_tool_once_in_each_run() {
    for_every_runner(|start, parallel, context| {
        let project = ToolProject::building_with(parallel, "counted", "");

        for lookups in [1, 2] {
            assert!(project.run_from(start, RunOptions::default()).success);
            assert_eq!(project.runs("built"), 1, "{context}");
            assert_eq!(project.lookups(), lookups, "{context}");
        }
    });
}

#[test]
fn step_with_a_failing_check_looks_for_its_tool_once() {
    for_every_runner(|start, parallel, context| {
        let project = ToolProject::building_with(parallel, "counted", &format!("check: {ABSENT}"));

        assert!(project.run_from(start, RunOptions::default()).success);

        assert_eq!(project.runs("built"), 1, "{context}");
        assert_eq!(project.lookups(), 1, "{context}");
    });
}

#[test]
fn step_that_another_one_needs_looks_for_its_tool_although_its_check_passes() {
    for_every_runner(|start, parallel, context| {
        let project = ToolProject::new(parallel, PACKAGE_NEEDS_BUILD);

        assert!(project.run_from(start, RunOptions::default()).success);

        assert_eq!(project.runs("built"), 1, "{context}");
        assert_eq!(project.runs("packaged"), 1, "{context}");
        assert_eq!(project.lookups(), 1, "{context}");
    });
}

#[test]
fn dry_run_of_the_command_line_looks_for_no_tool_of_a_step_in_the_run() {
    for start in [Start::Interactive, Start::NonInteractive] {
        for parallel in [false, true] {
            let context = format!("{start:?} parallel={parallel}");
            let build = ToolProject::building_with(parallel, "counted", "");
            let build_and_package = ToolProject::new(parallel, PACKAGE_NEEDS_BUILD);

            for project in [build, build_and_package] {
                assert!(project.run_from(start, dry_run()).success, "{context}");
                assert_eq!(project.runs("built"), 0, "{context}");
                assert_eq!(project.lookups(), 0, "{context}");
            }
        }
    }
}

#[test]
fn library_dry_run_looks_for_a_tool_only_to_compare_recorded_results() {
    for parallel in [false, true] {
        let project = ToolProject::building_with(parallel, "counted", "");

        assert!(project.run_as_library_with(&dry_run()).success);

        assert_eq!(project.runs("built"), 0, "parallel={parallel}");
        assert_eq!(project.lookups(), 1, "parallel={parallel}");
    }
}

#[test]
fn dry_run_looks_for_the_tool_of_a_needed_step_outside_the_run() {
    for_every_runner(|start, parallel, context| {
        let project = ToolProject::new(parallel, PACKAGE_NEEDS_BUILD);

        let result = project.run_from(
            start,
            RunOptions {
                only: HashSet::from(["package".to_string()]),
                ..dry_run()
            },
        );

        assert!(result.has_blocked_steps, "{context}");
        assert_eq!(project.lookups(), 1, "{context}");
    });
}
