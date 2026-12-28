use super::*;

#[test]
fn unrelated_steps_still_run() {
    for parallel in [false, true] {
        let project = ToolProject::new(parallel, &BUILD_AND_PACKAGE.replace("TOOL", "manual"));

        let result = project.run_as_library();

        assert!(!result.success);
        assert!(result.has_blocked_steps());
        let build = result.steps.iter().find(|step| step.name == "build");
        assert_eq!(build.unwrap().error.as_deref(), Some(MANUAL_MISSING));
        assert_eq!(project.runs("built"), 0);
        assert_eq!(project.runs("packaged"), 0);
        assert_eq!(project.runs("documented"), 1);
    }
}

#[test]
fn library_runners_only_need_the_tool_to_run_the_command() {
    for parallel in [false, true] {
        for tool in ["demo", "manual", "daemon"] {
            let project = ToolProject::building_with(parallel, tool, &format!("check: {PRESENT}"));

            let result = project.run_as_library();

            assert!(result.success);
            assert!(result.steps[0].skipped);
            assert_eq!(project.runs("built"), 0);
        }
    }
}

#[test]
fn library_runners_name_the_tool_a_precondition_needs() {
    for parallel in [false, true] {
        let project =
            ToolProject::building_with(parallel, "demo", &format!("precondition: {NEEDS_DEMO}"));

        let result = project.run_as_library();

        assert!(result.has_blocked_steps());
        assert_eq!(result.steps[0].error.as_deref(), Some(NOBODY_ASKED));
    }
}

#[test]
fn provided_tool_is_neither_asked_for_nor_blocked() {
    for parallel in [false, true] {
        for precondition in [String::new(), format!("precondition: {PRESENT}")] {
            let provided = || RunOptions {
                provided_requirements: ["demo".to_string()].into(),
                ..RunOptions::default()
            };
            let project = ToolProject::building_with(parallel, "demo", &precondition);
            let ran = project.run(Attempt {
                options: provided(),
                ..Attempt::default()
            });
            assert_eq!(ran.exit_code(), 0);
            ran.assert_nothing_asked();
            assert_eq!(project.runs("built"), 1);

            let project = ToolProject::building_with(parallel, "demo", &precondition);
            assert!(project.run_as_library_with(&provided()).success);
            assert_eq!(project.runs("built"), 1);
        }
    }
}

#[test]
fn library_run_that_is_only_blocked_exits_6() {
    let precondition = format!("precondition: {ABSENT}");
    for parallel in [false, true] {
        for field in [
            "requires: [manual]",
            &precondition,
            "requires_passed: [other]",
        ] {
            for (docs, exit_code) in [("git --version", 6), ("exit 3", 1)] {
                let project = ToolProject::new(
                    parallel,
                    &format!(
                        "steps:\n  other:\n    command: git --version\n  build:\n    command: git --version\n    {field}\n  docs:\n    command: {docs}\nworkflows:\n  default:\n    steps: [build, docs]\n"
                    ),
                );

                let result = project.run_as_library();

                assert_eq!(exit_code_for_workflow(&result), exit_code, "{field} {docs}");
            }
        }
    }
}
