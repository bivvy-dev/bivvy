use super::*;

#[test]
fn satisfied_step_with_explicit_precondition_keeps_precondition_semantics() {
    for parallel in [false, true] {
        let failing = ToolProject::building_with(
            parallel,
            "demo",
            &format!("check: {PRESENT}\nprecondition: {ABSENT}"),
        );
        let ran = failing.run(Attempt::default());
        assert_eq!(ran.exit_code(), 6);
        assert_eq!(
            ran.step("build").block_reason,
            Some(BlockReasonKind::PreconditionFailed)
        );
        ran.assert_nothing_asked();

        let passing = ToolProject::building_with(
            parallel,
            "demo",
            &format!("check: {PRESENT}\nprecondition: {PRESENT}"),
        );
        let ran = passing.run(Attempt::default());
        ran.assert_not_run_because("build", StepRunDecision::Satisfied);
        ran.assert_nothing_asked();
    }
}

#[test]
fn precondition_that_needs_the_missing_tool_asks_for_it() {
    for parallel in [false, true] {
        let project = ToolProject::building_with(
            parallel,
            "demo",
            &format!("check: {PRESENT}\nprecondition: {NEEDS_DEMO}"),
        );

        let ran = project.run(Attempt {
            answers: &[(INSTALL_DEMO, "no")],
            ..Attempt::default()
        });
        assert_eq!(ran.exit_code(), 6);
        ran.assert_blocked("build", BlockReasonKind::RequirementNotMet, DECLINED);

        let ran = project.run(Attempt::default());
        assert_eq!(ran.ui.prompts_shown(), [INSTALL_DEMO]);
        ran.assert_not_run_because("build", StepRunDecision::Satisfied);
        assert_eq!(project.runs("built"), 0);
    }
}

#[test]
fn precondition_that_fails_after_the_install_still_blocks() {
    for parallel in [false, true] {
        let project = ToolProject::building_with(
            parallel,
            "demo",
            "precondition: {type: execution, command: \"test -f 'FOLDER/demo' && test -f 'FOLDER/other'\"}",
        );

        let ran = project.run(Attempt::default());

        assert_eq!(ran.ui.prompts_shown(), [INSTALL_DEMO]);
        assert_eq!(ran.exit_code(), 6);
        assert_eq!(
            ran.step("build").block_reason,
            Some(BlockReasonKind::PreconditionFailed)
        );
        assert_eq!(project.runs("built"), 0);
    }
}
