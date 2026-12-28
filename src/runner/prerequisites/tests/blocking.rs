use super::*;

fn assert_blocks_dependents<'a>(
    tool: &str,
    attempt: impl Fn() -> Attempt<'a>,
    prompts: &[&str],
    reason: &str,
) {
    for parallel in [false, true] {
        let project = ToolProject::new(parallel, &BUILD_AND_PACKAGE.replace("TOOL", tool));

        let ran = project.run(attempt());

        assert_eq!(ran.exit_code(), 6);
        ran.assert_blocked("build", BlockReasonKind::RequirementNotMet, reason);
        ran.assert_blocked(
            "package",
            BlockReasonKind::DependencyUnsatisfied,
            "Blocked (dependency 'build' not satisfied)",
        );
        assert_eq!(ran.step("docs").decision, StepRunDecision::Passed);
        assert_eq!(ran.ui.prompts_shown(), prompts);
        assert_eq!(project.runs("built"), 0);
        assert_eq!(project.runs("packaged"), 0);
        assert_eq!(project.runs("documented"), 1);
    }
}

#[test]
fn declined_install_blocks_dependents_with_exit_6() {
    assert_blocks_dependents(
        "demo",
        || Attempt {
            answers: &[(INSTALL_DEMO, "no")],
            ..Attempt::default()
        },
        &[INSTALL_DEMO],
        DECLINED,
    );
}

#[test]
fn failed_install_blocks_dependents_with_exit_6() {
    assert_blocks_dependents(
        "demo",
        || Attempt {
            install: Install::Fails,
            ..Attempt::default()
        },
        &[INSTALL_DEMO],
        "Blocked (demo is missing: the install failed). Next: Get demo, then run bivvy again",
    );
}

#[test]
fn tool_still_missing_after_the_install_blocks_dependents_with_exit_6() {
    assert_blocks_dependents(
        "demo",
        || Attempt {
            install: Install::LeavesItMissing,
            ..Attempt::default()
        },
        &[INSTALL_DEMO],
        "Blocked (demo is still missing after the install). Next: open a new shell and run bivvy again. Install hint: Get demo",
    );
}

#[test]
fn install_without_a_network_blocks_dependents_with_exit_6() {
    assert_blocks_dependents(
        "demo",
        || Attempt {
            install: Install::HasNoNetwork,
            ..Attempt::default()
        },
        &[],
        "Blocked (demo is missing: the install needs a network, and there is none). Next: connect to a network and run bivvy again. Install hint: Get demo",
    );
}

#[test]
fn tool_without_an_installer_blocks_dependents_with_exit_6() {
    assert_blocks_dependents("manual", Attempt::default, &[], MANUAL_MISSING);
}

#[test]
fn stopped_service_blocks_dependents_with_exit_6() {
    assert_blocks_dependents(
        "daemon",
        Attempt::default,
        &[],
        "Blocked (daemon is not running). Next: Start the daemon, then run bivvy again",
    );
}

#[test]
fn install_question_that_cannot_be_asked_blocks_dependents_with_exit_6() {
    assert_blocks_dependents(
        "demo",
        || Attempt {
            failing_prompt: Some(INSTALL_DEMO),
            ..Attempt::default()
        },
        &[INSTALL_DEMO],
        NOBODY_ASKED,
    );
}

#[test]
fn start_question_that_cannot_be_asked_blocks_dependents_with_exit_6() {
    assert_blocks_dependents(
        "demo",
        || Attempt {
            failing_prompt: Some("start_demo"),
            seen: vec![("demo", stopped_service())],
            ..Attempt::default()
        },
        &["start_demo"],
        "Blocked (demo is not running). Next: Start demo, then run bivvy again",
    );
}

#[test]
fn missing_tool_blocks_dependents_when_nobody_can_be_asked() {
    assert_blocks_dependents(
        "demo",
        || Attempt {
            interactive: false,
            ..Attempt::default()
        },
        &[],
        NOBODY_ASKED,
    );
}

#[test]
fn inactive_tool_blocks_dependents_when_nobody_can_be_asked() {
    assert_blocks_dependents(
        "demo",
        || Attempt {
            interactive: false,
            seen: vec![("demo", inactive())],
            ..Attempt::default()
        },
        &[],
        "Blocked (demo is installed but not active in this shell). Next: Activate demoenv: demoenv init, then run bivvy again",
    );
}

#[test]
fn every_missing_tool_is_named() {
    for parallel in [false, true] {
        let project = ToolProject::building_with(parallel, "demo, manual", "");
        let expected = "Blocked (demo is missing: nobody can be asked about installing it; manual is missing: bivvy can't install it). Next: run bivvy in a terminal without --non-interactive. Install hint: Get demo. Also: Get manual, then run bivvy again";

        let ran = project.run(Attempt {
            interactive: false,
            ..Attempt::default()
        });

        ran.assert_blocked("build", BlockReasonKind::RequirementNotMet, expected);
        assert_eq!(ran.exit_code(), 6);
        assert_eq!(
            project.run_as_library().steps[0].error.as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn tools_without_a_question_are_named_beside_a_declined_one() {
    for parallel in [false, true] {
        let project = ToolProject::building_with(parallel, "demo, manual, daemon", "");

        let ran = project.run(Attempt {
            answers: &[(INSTALL_DEMO, "no")],
            ..Attempt::default()
        });

        assert_eq!(ran.ui.prompts_shown(), [INSTALL_DEMO]);
        ran.assert_blocked(
            "build",
            BlockReasonKind::RequirementNotMet,
            "Blocked (demo is missing: you declined the install; manual is missing: bivvy can't install it; daemon is not running). Next: Get demo, then run bivvy again. Also: Get manual, then run bivvy again. Also: Start the daemon, then run bivvy again",
        );
    }
}

#[test]
fn tool_is_looked_for_beside_a_running_step() {
    for (check, exit_code, decision) in [
        (ABSENT, 6, StepRunDecision::Blocked),
        (PRESENT, 0, StepRunDecision::Satisfied),
    ] {
        let project = ToolProject::new(
            true,
            &format!(
                r#"
steps:
  docs:
    command: "sleep 1; echo run >> 'FOLDER/documented'"
  build:
    command: "echo run >> 'FOLDER/built'"
    requires: [manual]
    check: {check}
workflows:
  default:
    steps: [docs, build]
"#
            ),
        );

        let ran = project.run(Attempt::default());

        assert_eq!(ran.exit_code(), exit_code);
        assert_eq!(ran.step("build").decision, decision);
        if decision == StepRunDecision::Blocked {
            assert_eq!(ran.reason("build"), MANUAL_MISSING);
        }
        ran.assert_nothing_asked();
        assert_eq!(project.runs("documented"), 1);
        assert_eq!(project.runs("built"), 0);
    }
}
