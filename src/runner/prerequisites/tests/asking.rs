use super::*;

#[test]
fn satisfied_step_never_asks_to_install() {
    for parallel in [false, true] {
        for condition in [
            format!("satisfied_when: [{PRESENT}]"),
            format!("check: {PRESENT}"),
            format!("checks: [{PRESENT}]"),
        ] {
            for tool in ["demo", "manual", "daemon"] {
                let project = ToolProject::building_with(parallel, tool, &condition);

                let ran = project.run(Attempt::default());

                ran.assert_not_run_because("build", StepRunDecision::Satisfied);
                ran.assert_nothing_asked();
                assert_eq!(project.runs("built"), 0);
            }
        }
    }
}

#[test]
fn tool_only_the_command_needs_is_not_installed_for_a_valid_pass() {
    for parallel in [false, true] {
        for status in [system_version(), inactive(), stopped_service()] {
            let project = ToolProject::building_with(parallel, "demo", "");
            project.add("demo");
            assert_eq!(project.run(Attempt::default()).exit_code(), 0);

            let ran = project.run(Attempt {
                seen: vec![("demo", status)],
                ..Attempt::default()
            });

            ran.assert_not_run_because("build", StepRunDecision::ReusedRecordedResult);
            ran.assert_nothing_asked();
            assert!(!project.path("activated").exists());
            assert_eq!(project.runs("built"), 1);
        }
    }
}

#[test]
fn check_that_needs_the_missing_tool_still_asks() {
    for parallel in [false, true] {
        for field in ["check", "satisfied_when"] {
            let condition = match field {
                "check" => format!("check: {NEEDS_DEMO}"),
                _ => format!("satisfied_when: [{NEEDS_DEMO}]"),
            };
            let project = ToolProject::building_with(parallel, "demo", &condition);

            let ran = project.run(Attempt {
                answers: &[(INSTALL_DEMO, "no")],
                ..Attempt::default()
            });
            assert_eq!(ran.ui.prompts_shown(), [INSTALL_DEMO]);
            ran.assert_blocked("build", BlockReasonKind::RequirementNotMet, DECLINED);

            let ran = project.run(Attempt::default());
            assert_eq!(ran.ui.prompts_shown(), [INSTALL_DEMO]);
            ran.assert_not_run_because("build", StepRunDecision::Satisfied);
            assert_eq!(project.runs("built"), 0);
        }
    }
}

#[test]
fn check_only_needs_tool_when_its_evidence_is_required() {
    for parallel in [false, true] {
        let enough = ToolProject::building_with(
            parallel,
            "demo",
            &format!("check: {{type: any, checks: [{PRESENT}, {NEEDS_DEMO}]}}"),
        );
        let ran = enough.run(Attempt::default());
        ran.assert_not_run_because("build", StepRunDecision::Satisfied);
        ran.assert_nothing_asked();

        let required = ToolProject::building_with(
            parallel,
            "demo",
            &format!("check: {{type: all, checks: [{PRESENT}, {NEEDS_DEMO}]}}"),
        );
        let ran = required.run(Attempt::default());
        assert_eq!(ran.ui.prompts_shown(), [INSTALL_DEMO]);
        ran.assert_not_run_because("build", StepRunDecision::Satisfied);
        assert_eq!(required.runs("built"), 0);
    }
}

#[test]
fn declining_a_managed_version_uses_the_system_one() {
    for parallel in [false, true] {
        let project = ToolProject::building_with(parallel, "demo", "");

        let ran = project.run(Attempt {
            answers: &[("managed_install_demo", "no")],
            seen: vec![("demo", system_version())],
            ..Attempt::default()
        });

        assert_eq!(ran.exit_code(), 0);
        assert_eq!(ran.ui.prompts_shown(), ["managed_install_demo"]);
        assert_eq!(ran.ui.warnings(), ["System demo detected"]);
        assert_eq!(project.runs("built"), 1);
    }
}

#[test]
fn declining_a_step_still_exits_0() {
    for parallel in [false, true] {
        for (setting, question) in [
            ("confirm: true", "confirm_build"),
            ("sensitive: true", "sensitive_build"),
            ("auto_run: false", "autorun_build"),
        ] {
            let project = ToolProject::building_with(parallel, "demo", setting);

            let ran = project.run(Attempt {
                answers: &[(question, "no")],
                ..Attempt::default()
            });

            ran.assert_not_run_because("build", StepRunDecision::Skipped);
            assert_eq!(
                ran.step("build").skip_reason.as_deref(),
                Some("user_declined")
            );
            assert_eq!(ran.ui.prompts_shown(), [question]);
        }
    }
}

#[test]
fn confirmed_step_is_asked_once_before_the_install() {
    for parallel in [false, true] {
        for (setting, question) in [
            ("confirm: true", "confirm_build"),
            ("sensitive: true", "sensitive_build"),
            ("auto_run: false", "autorun_build"),
            ("force: true\nconfirm: true", "confirm_build"),
        ] {
            let project = ToolProject::building_with(parallel, "demo", setting);

            let ran = project.run(Attempt {
                answers: &[(question, "yes")],
                ..Attempt::default()
            });

            assert_eq!(ran.ui.prompts_shown(), [question, INSTALL_DEMO]);
            assert_eq!(ran.exit_code(), 0);
            assert_eq!(project.runs("built"), 1);
        }
    }
}

#[test]
fn forced_step_still_asks_to_install() {
    for parallel in [false, true] {
        let project =
            ToolProject::building_with(parallel, "demo", &format!("check: {PRESENT}\nforce: true"));

        let ran = project.run(Attempt {
            answers: &[(INSTALL_DEMO, "no")],
            ..Attempt::default()
        });
        ran.assert_blocked("build", BlockReasonKind::RequirementNotMet, DECLINED);

        let ran = project.run(Attempt::default());
        assert_eq!(ran.exit_code(), 0);
        assert_eq!(project.runs("built"), 1);
    }
}

#[test]
fn step_that_is_not_satisfied_after_the_install_runs() {
    for parallel in [false, true] {
        let project = ToolProject::building_with(parallel, "demo", &format!("check: {ABSENT}"));

        let ran = project.run(Attempt::default());

        assert_eq!(ran.ui.prompts_shown(), [INSTALL_DEMO]);
        assert_eq!(ran.step("build").decision, StepRunDecision::Passed);
        assert_eq!(project.runs("built"), 1);
    }
}

#[test]
fn dry_run_does_not_offer_to_install() {
    for parallel in [false, true] {
        let project = ToolProject::building_with(parallel, "demo", "");

        let ran = project.run(Attempt {
            options: RunOptions {
                dry_run: true,
                ..RunOptions::default()
            },
            ..Attempt::default()
        });

        ran.assert_not_run_because("build", StepRunDecision::DryRun);
        ran.assert_nothing_asked();
        assert!(!project.path("demo").exists());
    }
}

#[test]
fn declining_to_run_again_does_not_look_for_the_tool() {
    for parallel in [false, true] {
        let project = ToolProject::building_with(parallel, "demo", "prompt_on_rerun: true");
        project.add("demo");
        assert_eq!(project.run(Attempt::default()).exit_code(), 0);

        let ran = project.run(Attempt {
            answers: &[("rerun_build", "no")],
            seen: vec![("demo", system_version())],
            ..Attempt::default()
        });

        assert_eq!(ran.ui.prompts_shown(), ["rerun_build"]);
        assert!(ran.ui.warnings().is_empty(), "{:?}", ran.ui.warnings());
        assert_eq!(ran.exit_code(), 0);
        assert_eq!(project.runs("built"), 1);
    }
}

#[test]
fn install_question_waits_for_running_steps() {
    let project = ToolProject::new(
        true,
        r#"
steps:
  slow:
    command: "sleep 1; echo run >> 'FOLDER/slowed'"
  build:
    command: "echo run >> 'FOLDER/built'"
    requires: [demo]
workflows:
  default:
    steps: [slow, build]
"#,
    );
    let slowed = project.path("slowed");
    let demo = project.path("demo");
    let slow_was_done = Arc::new(Mutex::new(Vec::new()));
    let noted = Arc::clone(&slow_was_done);
    let installer = InstallerContext {
        run_command: Box::new(move |_| {
            noted.lock().unwrap().push(slowed.exists());
            fs::write(&demo, "").is_ok()
        }),
        ..project.installer(Install::Works)
    };

    let ran = project.run_with(Attempt::default(), installer);

    assert_eq!(ran.exit_code(), 0);
    assert_eq!(*slow_was_done.lock().unwrap(), [true]);
    assert_eq!(project.runs("built"), 1);
}

#[test]
fn another_question_after_an_activation_is_still_asked() {
    for parallel in [false, true] {
        for (answer, expected_runs) in [("no", 1), ("yes", 2)] {
            let project = ToolProject::building_with(
                parallel,
                "demo",
                "sensitive: true\nprompt_on_rerun: true\nresult_key: {commands: [\"test -f 'FOLDER/activated' && echo active || echo inactive\"]}",
            );
            project.add("demo");
            assert_eq!(project.run(Attempt::default()).exit_code(), 0);

            let ran = project.run(Attempt {
                answers: &[("rerun_build", "yes"), ("sensitive_build", answer)],
                seen: vec![("demo", inactive())],
                ..Attempt::default()
            });

            assert_eq!(ran.ui.prompts_shown(), ["rerun_build", "sensitive_build"]);
            assert_eq!(ran.exit_code(), 0);
            assert_eq!(project.runs("built"), expected_runs);
        }
    }
}
