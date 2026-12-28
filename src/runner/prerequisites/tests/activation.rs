use super::*;

fn every_runner() -> impl Iterator<Item = (bool, Start)> {
    [false, true]
        .into_iter()
        .flat_map(|parallel| EVERY_START.map(|start| (parallel, start)))
}

#[test]
fn after_activation_recompute_fingerprint_and_independent_satisfaction() {
    for parallel in [false, true] {
        let recorded = ToolProject::building_with(parallel, "demo", "");
        recorded.add("demo");
        assert_eq!(recorded.run(Attempt::default()).exit_code(), 0);
        recorded.remove("demo");

        let ran = recorded.run(Attempt::default());
        assert_eq!(ran.ui.prompts_shown(), [INSTALL_DEMO]);
        ran.assert_not_run_because("build", StepRunDecision::ReusedRecordedResult);
        assert_eq!(recorded.runs("built"), 1);

        let checked = ToolProject::building_with(
            parallel,
            "demo",
            "check: {type: execution, command: \"test -f 'FOLDER/activated'\"}",
        );
        checked.add("demo");
        let ran = checked.run(Attempt {
            seen: vec![("demo", inactive())],
            ..Attempt::default()
        });
        ran.assert_not_run_because("build", StepRunDecision::Satisfied);
        ran.assert_nothing_asked();
        assert_eq!(checked.runs("built"), 0);
    }
}

#[test]
#[cfg(unix)]
fn activated_tool_is_found_by_checks_hooks_and_later_steps() {
    let config = r#"
steps:
  build:
    command: "TOOL >> 'FOLDER/built'"
    before: ["TOOL >> 'FOLDER/before'"]
    after: ["TOOL >> 'FOLDER/after'"]
    requires: [TOOL]
    precondition: {type: execution, command: TOOL}
    result_key: {commands: [TOOL]}
    checks:
      - {type: execution, command: TOOL}
      - {type: presence, target: TOOL, kind: binary}
      - {type: presence, kind: custom, command: TOOL}
      - {type: change, target: TOOL, kind: command}
  later:
    command: "TOOL >> 'FOLDER/later'"
    depends_on: [build]
    precondition: {type: execution, command: TOOL}
workflows:
  default:
    steps: [build, later]
"#
    .replace("TOOL", SHIMMED);
    for (parallel, start) in every_runner() {
        let project = ToolProject::new(parallel, &config);
        project.add_inactive_manager();
        let path_before = std::env::var_os("PATH");

        for expected_runs in [1, 1] {
            assert_eq!(project.activate_and_run(start, false), 0, "{start:?}");
            for output in ["built", "before", "after"] {
                assert_eq!(project.runs(output), expected_runs, "{start:?} {output}");
            }
        }
        assert!(project.runs("later") >= 1);
        assert_eq!(std::env::var_os("PATH"), path_before);
    }
}

#[test]
#[cfg(unix)]
fn tool_that_stays_inactive_blocks_once() {
    for (parallel, interactive) in [(false, false), (false, true), (true, false), (true, true)] {
        let project = ToolProject::building_with(parallel, SHIMMED, "");
        project.add_inactive_manager();
        let elsewhere = RequirementStatus::Inactive {
            manager: "rbenv".to_string(),
            binary_path: project.path("elsewhere").join(SHIMMED),
            activation_hint: "rbenv init".to_string(),
        };

        let ran = project.run_with(
            Attempt {
                interactive,
                seen: vec![(SHIMMED, elsewhere)],
                ..Attempt::default()
            },
            installer::default_context(),
        );

        ran.assert_blocked(
            "build",
            BlockReasonKind::RequirementNotMet,
            &format!("Blocked ({SHIMMED} is installed but not active in this shell). Next: Activate rbenv: rbenv init, then run bivvy again"),
        );
        assert_eq!(ran.exit_code(), 6);
        assert_eq!(project.runs("built"), 0);
    }
}

#[test]
#[cfg(unix)]
fn built_in_tool_of_an_inactive_manager_is_activated() {
    for (requirement, manager, tool, folder) in [
        ("node", "volta", "node", "volta/bin"),
        ("ruby", "rbenv", "ruby", "rbenv/shims"),
        ("python", "pyenv", "python3", "pyenv/shims"),
        ("bundler", "rbenv", "bundle", "rbenv/shims"),
        ("brew", "homebrew", "brew", "homebrew/bin"),
    ] {
        for (parallel, start) in every_runner() {
            let project = ToolProject::new(
                parallel,
                &format!(
                    "steps:\n  build:\n    command: \"{tool} >> 'FOLDER/built'\"\n    requires: [{requirement}]\nworkflows:\n  default:\n    steps: [build]\n"
                ),
            );
            if manager != "homebrew" {
                project.add_program(&format!("{manager}/bin/{manager}"));
            }
            project.add_program(&format!("{folder}/{tool}"));

            assert_eq!(project.activate_and_run(start, true), 0, "{start:?} {tool}");
            assert_eq!(project.runs("built"), 1);
        }
    }
}

#[test]
#[cfg(unix)]
fn step_starts_when_the_check_of_a_required_step_needs_the_activated_tool() {
    let config = r#"
steps:
  lint:
    command: "TOOL >> 'FOLDER/linted'"
    input_files: [input.txt]
    requires: [TOOL]
    check: {type: execution, command: TOOL}
  test:
    command: "echo run >> 'FOLDER/tested'"
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, test]
"#
    .replace("TOOL", SHIMMED);
    for (parallel, start) in every_runner() {
        let project = ToolProject::new(parallel, &config);
        project.add_inactive_manager();

        assert_eq!(project.activate_and_run(start, false), 0, "{start:?}");
        assert_eq!(project.runs("linted"), 1);
        assert_eq!(project.runs("tested"), 1);
    }
}

#[test]
fn tools_of_required_steps_are_checked_again_after_an_install() {
    let config = r#"
steps:
  setup:
    command: "echo run >> 'FOLDER/set-up'"
    input_files: [input.txt]
    requires: [demo]
  lint:
    command: "echo run >> 'FOLDER/linted'"
    input_files: [linted.txt]
    requires_passed: [setup]
  test:
    command: "echo run >> 'FOLDER/tested'"
    requires: [demo]
    requires_passed: [lint]
workflows:
  default:
    steps: [setup, lint, test]
"#;
    for parallel in [false, true] {
        let project = ToolProject::new(parallel, config);
        project.add("demo");
        assert_eq!(project.run(Attempt::default()).exit_code(), 0);
        project.remove("demo");
        let demo = project.path("demo");
        let input_of_lint = project.path("project/linted.txt");
        let installer = InstallerContext {
            run_command: Box::new(move |_| {
                fs::write(&input_of_lint, "changed").is_ok() && fs::write(&demo, "").is_ok()
            }),
            ..project.installer(Install::Works)
        };
        let attempt = Attempt {
            options: RunOptions {
                only: ["test".to_string()].into(),
                ..RunOptions::default()
            },
            ..Attempt::default()
        };

        let ran = project.run_with(attempt, installer);

        assert_eq!(ran.ui.prompts_shown(), [INSTALL_DEMO]);
        let reason = ran.reason("test");
        assert!(
            reason.ends_with("run it with: bivvy run --only lint)"),
            "{reason}"
        );
        assert_eq!(ran.exit_code(), 6);
        assert_eq!(project.runs("tested"), 1);
    }
}

#[test]
#[cfg(unix)]
fn library_dry_run_does_not_activate_a_tool() {
    for parallel in [false, true] {
        let project = ToolProject::building_with(parallel, SHIMMED, "");
        project.add_inactive_manager();
        let dry_run = RunOptions {
            dry_run: true,
            ..RunOptions::default()
        };

        assert!(project.run_as_library_with(&dry_run).success);

        assert!(!project.path("activated").exists());
        assert_eq!(project.runs("built"), 0);
    }
}
