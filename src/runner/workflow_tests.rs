use super::*;
use crate::config::interpolation::InterpolationContext;
use crate::config::schema::StepOverride;
use crate::config::BivvyConfig;
use crate::logging::EventBus;
use crate::runner::display::MockWorkflowDisplay;
use crate::state::SatisfactionCache;
use crate::steps::{
    ResolvedBehavior, ResolvedEnvironmentVars, ResolvedExecution, ResolvedHooks, ResolvedOutput,
    ResolvedScoping, ResolvedStep,
};
use crate::ui::MockUI;
use std::collections::HashMap;
use std::fs;
use std::time::Duration;
use tempfile::TempDir;

fn make_step(name: &str, command: &str, depends_on: Vec<String>) -> ResolvedStep {
    ResolvedStep {
        name: name.to_string(),
        title: name.to_string(),
        description: None,
        depends_on,
        requires: vec![],
        inputs: HashMap::new(),
        satisfied_when: vec![],
        execution: ResolvedExecution {
            command: command.to_string(),
            ..Default::default()
        },
        env_vars: ResolvedEnvironmentVars::default(),
        behavior: ResolvedBehavior::default(),
        hooks: ResolvedHooks::default(),
        output: ResolvedOutput::default(),
        scoping: ResolvedScoping::default(),
    }
}

#[test]
fn workflow_result_aborted_defaults_false() {
    let result = WorkflowResult {
        workflow: "default".to_string(),
        steps: vec![],
        skipped: vec![],
        duration: Duration::from_secs(0),
        success: true,
        aborted: false,
        cancelled: false,
        cancel_lock_ids: vec![],
        step_reports: vec![],
        has_blocked_steps: false,
    };
    assert!(!result.aborted);
}

#[test]
fn run_workflow_in_order() {
    let temp = TempDir::new().unwrap();
    let order_file = temp.path().join("order.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [first, second]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "first".to_string(),
        make_step(
            "first",
            &format!("echo first >> {}", order_file.display()),
            vec![],
        ),
    );
    steps.insert(
        "second".to_string(),
        make_step(
            "second",
            &format!("echo second >> {}", order_file.display()),
            vec!["first".to_string()],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(result.success);

    let content = fs::read_to_string(&order_file).unwrap();
    let lines: Vec<_> = content.lines().map(|l| l.trim()).collect();
    assert_eq!(lines, vec!["first", "second"]);
}

#[test]
fn run_workflow_with_skip() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [first, second]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "first".to_string(),
        make_step("first", "echo first", vec![]),
    );
    steps.insert(
        "second".to_string(),
        make_step("second", "echo second", vec!["first".to_string()]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);

    let options = RunOptions {
        skip: {
            let mut s = HashSet::new();
            s.insert("first".to_string());
            s
        },
        skip_behavior: SkipBehavior::SkipWithDependents,
        ..Default::default()
    };

    let ctx = InterpolationContext::new();
    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(result.skipped.contains(&"first".to_string()));
    assert!(result.skipped.contains(&"second".to_string()));
}

#[test]
fn dry_run_does_not_execute() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("ran.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [test]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "test".to_string(),
        make_step("test", &format!("touch {}", marker.display()), vec![]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);

    let options = RunOptions {
        dry_run: true,
        ..Default::default()
    };

    let ctx = InterpolationContext::new();
    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(result.success);
    assert!(!marker.exists());
}

#[test]
fn run_with_progress_emits_events() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [step_a]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "step_a".to_string(),
        make_step("step_a", "echo hello", vec![]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut events = Vec::new();
    let result = runner
        .run_with_progress(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            None,
            None,
            |progress| match &progress {
                RunProgress::StepStarting { name, .. } => {
                    events.push(format!("start:{}", name));
                }
                RunProgress::StepFinished { name, .. } => {
                    events.push(format!("finish:{}", name));
                }
                RunProgress::StepSkipped { name } => {
                    events.push(format!("skip:{}", name));
                }
            },
        )
        .unwrap();

    assert!(result.success);
    assert_eq!(events, vec!["start:step_a", "finish:step_a"]);
}

#[test]
fn run_with_progress_reports_skips() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [first, second]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "first".to_string(),
        make_step("first", "echo first", vec![]),
    );
    steps.insert(
        "second".to_string(),
        make_step("second", "echo second", vec!["first".to_string()]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions {
        skip: {
            let mut s = HashSet::new();
            s.insert("first".to_string());
            s
        },
        skip_behavior: SkipBehavior::SkipWithDependents,
        ..Default::default()
    };

    let ctx = InterpolationContext::new();
    let mut skipped_names = Vec::new();
    runner
        .run_with_progress(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            None,
            None,
            |progress| {
                if let RunProgress::StepSkipped { name } = progress {
                    skipped_names.push(name.to_string());
                }
            },
        )
        .unwrap();

    assert!(skipped_names.contains(&"first".to_string()));
    assert!(skipped_names.contains(&"second".to_string()));
}

#[test]
fn build_graph_validates_workflow() {
    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [missing]
        "#,
    )
    .unwrap();

    let steps = HashMap::new();
    let runner = WorkflowRunner::new(&config, steps);

    let result = runner.build_graph("default");
    assert!(result.is_err());
}

fn make_step_with_check(
    name: &str,
    command: &str,
    check: Option<crate::checks::Check>,
) -> ResolvedStep {
    ResolvedStep {
        name: name.to_string(),
        title: name.to_string(),
        description: None,
        depends_on: vec![],
        requires: vec![],
        inputs: HashMap::new(),
        satisfied_when: vec![],
        execution: ResolvedExecution {
            command: command.to_string(),
            check,
            ..Default::default()
        },
        env_vars: ResolvedEnvironmentVars::default(),
        behavior: ResolvedBehavior::default(),
        hooks: ResolvedHooks::default(),
        output: ResolvedOutput::default(),
        scoping: ResolvedScoping::default(),
    }
}

#[test]
fn run_with_ui_executes_simple_step() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("ran.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [hello]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "hello".to_string(),
        make_step("hello", &format!("touch {}", marker.display()), vec![]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_default_prompt_response("yes");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert_eq!(result.steps.len(), 1);
    assert!(!result.steps[0].skipped);
    // Verify the command actually ran
    assert!(
        marker.exists(),
        "step command should have created marker file"
    );
}

#[test]
fn run_with_ui_interactive_no_check_auto_runs() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [hello]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "hello".to_string(),
        make_step("hello", "echo hello", vec![]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // Steps with no checks auto-run without prompting
    assert!(ui.prompts_shown().is_empty());
    assert_eq!(result.steps.len(), 1);
    assert!(!result.steps[0].skipped);
}

#[test]
fn run_with_ui_incomplete_check_auto_runs() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("ran.txt");
    // Don't create marker.txt — so the check will NOT pass

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [install]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "install".to_string(),
        make_step_with_check(
            "install",
            &format!("touch {}", marker.display()),
            Some(crate::checks::Check::Presence {
                name: None,
                target: Some("marker.txt".to_string()),
                kind: Some(crate::checks::PresenceKind::File),
                command: None,
            }),
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // Unsatisfied steps auto-run without prompting
    assert!(ui.prompts_shown().is_empty());
    // Verify command actually ran
    assert!(marker.exists(), "step should run when check does not pass");
}

#[test]
fn run_with_ui_auto_skips_when_satisfied() {
    let temp = TempDir::new().unwrap();
    // Create the file so the check passes
    fs::write(temp.path().join("marker.txt"), "done").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [install]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "install".to_string(),
        make_step_with_check(
            "install",
            "echo installed",
            Some(crate::checks::Check::Presence {
                name: None,
                target: Some("marker.txt".to_string()),
                kind: Some(crate::checks::PresenceKind::File),
                command: None,
            }),
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // Satisfied steps auto-skip without prompting
    assert!(ui.prompts_shown().is_empty());
    // Step should be check-passed (not skipped) since check succeeded
    assert_eq!(result.steps.len(), 1);
    assert!(!result.steps[0].skipped);
    assert!(result.steps[0].check_result.is_some());
}

#[test]
fn run_with_ui_force_reruns_satisfied_step() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("marker.txt"), "done").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [install]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "install".to_string(),
        make_step_with_check(
            "install",
            "echo reinstalled",
            Some(crate::checks::Check::Presence {
                name: None,
                target: Some("marker.txt".to_string()),
                kind: Some(crate::checks::PresenceKind::File),
                command: None,
            }),
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let mut options = RunOptions::default();
    options.force.insert("install".to_string());
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // No prompts — force bypasses satisfaction and auto-runs
    assert!(ui.prompts_shown().is_empty());
    // Step should have run (not skipped)
    assert_eq!(result.steps.len(), 1);
    assert!(!result.steps[0].skipped);
}

#[test]
fn run_with_ui_force_all_reruns_every_satisfied_step() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("a.marker"), "done").unwrap();
    fs::write(temp.path().join("b.marker"), "done").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [step_a, step_b]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "step_a".to_string(),
        make_step_with_check(
            "step_a",
            "echo a",
            Some(crate::checks::Check::Presence {
                name: None,
                target: Some("a.marker".to_string()),
                kind: Some(crate::checks::PresenceKind::File),
                command: None,
            }),
        ),
    );
    steps.insert(
        "step_b".to_string(),
        make_step_with_check(
            "step_b",
            "echo b",
            Some(crate::checks::Check::Presence {
                name: None,
                target: Some("b.marker".to_string()),
                kind: Some(crate::checks::PresenceKind::File),
                command: None,
            }),
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions {
        force_all: true,
        ..RunOptions::default()
    };
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_force_all_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert!(ui.prompts_shown().is_empty());
    assert_eq!(result.steps.len(), 2);
    // Both steps ran despite their checks passing.
    assert!(!result.steps[0].skipped);
    assert!(!result.steps[1].skipped);
}

#[test]
fn run_with_ui_step_level_force_reruns_satisfied_step() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("marker.txt"), "done").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [migrate]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    let mut step = make_step_with_check(
        "migrate",
        "echo migrating",
        Some(crate::checks::Check::Presence {
            name: None,
            target: Some("marker.txt".to_string()),
            kind: Some(crate::checks::PresenceKind::File),
            command: None,
        }),
    );
    step.behavior.force = true;
    steps.insert("migrate".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_step_force_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // Step ran despite the check passing.
    assert_eq!(result.steps.len(), 1);
    assert!(!result.steps[0].skipped);
}

#[test]
fn run_options_should_force_returns_true_for_named_step() {
    let mut options = RunOptions::default();
    options.force.insert("install".to_string());
    assert!(options.should_force("install"));
    assert!(!options.should_force("build"));
}

#[test]
fn workflow_force_all_in_yaml_reruns_every_satisfied_step() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("a.marker"), "done").unwrap();
    fs::write(temp.path().join("b.marker"), "done").unwrap();

    // Workflow declares force_all: true. After merge_force_directives, this
    // should land in RunOptions.force_all and the runner should bypass checks.
    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [step_a, step_b]
                force_all: true
        "#,
    )
    .unwrap();

    let args = crate::cli::args::RunArgs {
        workflow: "default".to_string(),
        ..Default::default()
    };
    let (force, force_all) =
        crate::cli::commands::run::merge_force_directives(&args, config.workflows.get("default"));
    assert!(force_all, "workflow.force_all should propagate");
    assert!(force.is_empty());

    let mut steps = HashMap::new();
    steps.insert(
        "step_a".to_string(),
        make_step_with_check(
            "step_a",
            "echo a",
            Some(crate::checks::Check::Presence {
                name: None,
                target: Some("a.marker".to_string()),
                kind: Some(crate::checks::PresenceKind::File),
                command: None,
            }),
        ),
    );
    steps.insert(
        "step_b".to_string(),
        make_step_with_check(
            "step_b",
            "echo b",
            Some(crate::checks::Check::Presence {
                name: None,
                target: Some("b.marker".to_string()),
                kind: Some(crate::checks::PresenceKind::File),
                command: None,
            }),
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions {
        force,
        force_all,
        ..RunOptions::default()
    };
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_workflow_force_all_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert_eq!(result.steps.len(), 2);
    assert!(!result.steps[0].skipped);
    assert!(!result.steps[1].skipped);
}

#[test]
fn workflow_force_list_in_yaml_reruns_only_listed_steps() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("install.marker"), "done").unwrap();
    fs::write(temp.path().join("build.marker"), "done").unwrap();

    // Workflow declares force: [build]. After merging, only "build" is
    // forced — "install" still skips when its check passes.
    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [install, build]
                force: [build]
        "#,
    )
    .unwrap();

    let args = crate::cli::args::RunArgs {
        workflow: "default".to_string(),
        ..Default::default()
    };
    let (force, force_all) =
        crate::cli::commands::run::merge_force_directives(&args, config.workflows.get("default"));
    assert!(!force_all);
    assert!(force.contains("build"));
    assert!(!force.contains("install"));

    let mut steps = HashMap::new();
    steps.insert(
        "install".to_string(),
        make_step_with_check(
            "install",
            "echo install",
            Some(crate::checks::Check::Presence {
                name: None,
                target: Some("install.marker".to_string()),
                kind: Some(crate::checks::PresenceKind::File),
                command: None,
            }),
        ),
    );
    steps.insert(
        "build".to_string(),
        make_step_with_check(
            "build",
            "echo build",
            Some(crate::checks::Check::Presence {
                name: None,
                target: Some("build.marker".to_string()),
                kind: Some(crate::checks::PresenceKind::File),
                command: None,
            }),
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions {
        force,
        force_all,
        ..RunOptions::default()
    };
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_workflow_force_list_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert_eq!(result.steps.len(), 2);

    // "install" should be check-passed (check satisfied, step not forced)
    // — that path produces a result with check_result populated and the
    // command never ran.
    let install_result = result.steps.iter().find(|s| s.name == "install").unwrap();
    assert!(install_result.check_result.is_some());
    assert!(install_result.exit_code.is_none());

    // "build" should have run (forced via workflow.force list).
    let build_result = result.steps.iter().find(|s| s.name == "build").unwrap();
    assert!(build_result.check_result.is_none());
    assert!(build_result.exit_code.is_some());
}

#[test]
fn run_options_should_force_returns_true_for_every_step_when_force_all() {
    let options = RunOptions {
        force_all: true,
        ..RunOptions::default()
    };
    assert!(options.should_force("anything"));
    assert!(options.should_force("else"));
}

#[test]
fn run_with_ui_silent_skip_when_not_interactive() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("marker.txt"), "done").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [install]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "install".to_string(),
        make_step_with_check(
            "install",
            "echo installed",
            Some(crate::checks::Check::Presence {
                name: None,
                target: Some("marker.txt".to_string()),
                kind: Some(crate::checks::PresenceKind::File),
                command: None,
            }),
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    // Not interactive — should silently skip

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // No prompts should have been shown
    assert!(ui.prompts_shown().is_empty());
    // Step should be check-passed (not skipped)
    assert_eq!(result.steps.len(), 1);
    assert!(!result.steps[0].skipped);
    assert!(result.steps[0].check_result.is_some());
}

#[test]
fn run_with_ui_silent_skip_when_prompt_on_rerun_false() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("marker.txt"), "done").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [install]
        "#,
    )
    .unwrap();

    let mut step = make_step_with_check(
        "install",
        "echo installed",
        Some(crate::checks::Check::Presence {
            name: None,
            target: Some("marker.txt".to_string()),
            kind: Some(crate::checks::PresenceKind::File),
            command: None,
        }),
    );
    step.behavior.prompt_on_rerun = false;

    let mut steps = HashMap::new();
    steps.insert("install".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // Should NOT have prompted even though interactive
    assert!(ui.prompts_shown().is_empty());
    assert!(!result.steps[0].skipped);
    assert!(result.steps[0].check_result.is_some());
}

#[test]
fn run_with_ui_sensitive_step_prompts() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [deploy]
        "#,
    )
    .unwrap();

    let mut step = make_step("deploy", "echo deployed", vec![]);
    step.behavior.sensitive = true;

    let mut steps = HashMap::new();
    steps.insert("deploy".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    // Only sensitive prompt is shown — no general run prompt
    ui.set_prompt_response("sensitive_deploy", "yes");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // No run prompt — only sensitive prompt
    assert!(!ui.prompts_shown().contains(&"run_deploy".to_string()));
    assert!(ui.prompts_shown().contains(&"sensitive_deploy".to_string()));
    assert!(!result.steps[0].skipped);
}

#[test]
fn run_with_ui_sensitive_not_skippable_declined_errors() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [deploy]
        "#,
    )
    .unwrap();

    let mut step = make_step("deploy", "echo deployed", vec![]);
    step.behavior.sensitive = true;
    step.behavior.skippable = false;

    let mut steps = HashMap::new();
    steps.insert("deploy".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    // User declines
    ui.set_prompt_response("sensitive_deploy", "no");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner.run_with_ui(
        &RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        },
        RunInputs {
            gap_checker: None,
            state: None,
            satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                "/tmp/bivvy_test_sat.json",
            )),
        },
        RunChannels {
            ui: &mut ui,
            workflow_display: &mut workflow_display,
            event_bus: &mut EventBus::new(),
        },
        false,
        &HashMap::new(),
    );

    assert!(result.is_err());
}

#[test]
fn run_with_ui_workflow_non_interactive_suppresses_prompts() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("marker.txt"), "done").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [install]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "install".to_string(),
        make_step_with_check(
            "install",
            "echo installed",
            Some(crate::checks::Check::Presence {
                name: None,
                target: Some("marker.txt".to_string()),
                kind: Some(crate::checks::PresenceKind::File),
                command: None,
            }),
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    // Even though UI is interactive, workflow_non_interactive should suppress prompts
    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            true,
            // workflow_non_interactive
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert!(ui.prompts_shown().is_empty());
    assert!(!result.steps[0].skipped);
    assert!(result.steps[0].check_result.is_some());
}

#[test]
fn run_with_ui_step_override_disables_prompt_on_rerun() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("marker.txt"), "done").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [install]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "install".to_string(),
        make_step_with_check(
            "install",
            "echo installed",
            Some(crate::checks::Check::Presence {
                name: None,
                target: Some("marker.txt".to_string()),
                kind: Some(crate::checks::PresenceKind::File),
                command: None,
            }),
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    // Override prompt_on_rerun to false for this step
    let mut overrides = HashMap::new();
    overrides.insert(
        "install".to_string(),
        StepOverride {
            prompt_on_rerun: Some(false),
            ..Default::default()
        },
    );

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &overrides,
        )
        .unwrap();

    assert!(result.success);
    // Should NOT have prompted because override disables it
    assert!(ui.prompts_shown().is_empty());
    assert!(!result.steps[0].skipped);
    assert!(result.steps[0].check_result.is_some());
}

#[test]
fn failed_step_stops_dependent_step() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("after.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [failing, after_fail]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "failing".to_string(),
        make_step("failing", "exit 1", vec![]),
    );
    steps.insert(
        "after_fail".to_string(),
        make_step(
            "after_fail",
            &format!("touch {}", marker.display()),
            vec!["failing".to_string()],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    // Should return Ok (not Err), but marked as failed
    assert!(!result.success);
    // Only the failing step ran; after_fail was blocked by dependency failure
    assert_eq!(result.steps.len(), 1);
    assert_eq!(result.steps[0].name, "failing");
    assert!(!result.steps[0].success);
    assert!(!marker.exists());
}

#[test]
fn allow_failure_continues_to_next_step() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("after.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [failing, after_fail]
        "#,
    )
    .unwrap();

    let mut failing_step = make_step("failing", "exit 1", vec![]);
    failing_step.behavior.allow_failure = true;

    let mut steps = HashMap::new();
    steps.insert("failing".to_string(), failing_step);
    steps.insert(
        "after_fail".to_string(),
        make_step(
            "after_fail",
            &format!("touch {}", marker.display()),
            vec!["failing".to_string()],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    // Workflow reports failure (a step failed)
    assert!(!result.success);
    // Both steps ran
    assert_eq!(result.steps.len(), 2);

    let failing = result.steps.iter().find(|s| s.name == "failing").unwrap();
    let after = result
        .steps
        .iter()
        .find(|s| s.name == "after_fail")
        .unwrap();
    assert!(!failing.success);
    assert!(after.success);
    assert!(marker.exists());
}

#[test]
fn step_execution_error_does_not_abort_workflow() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("second.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [broken, healthy]
        "#,
    )
    .unwrap();

    // A step with a before-hook that fails causes execute_step to return Err.
    // With allow_failure, the workflow should continue to the next step.
    let mut broken_step = make_step("broken", "echo main", vec![]);
    broken_step.hooks.before = vec!["exit 1".to_string()];
    broken_step.behavior.allow_failure = true;

    let mut steps = HashMap::new();
    steps.insert("broken".to_string(), broken_step);
    steps.insert(
        "healthy".to_string(),
        make_step(
            "healthy",
            &format!("touch {}", marker.display()),
            vec!["broken".to_string()],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    // Workflow completed (not Err), but not fully successful
    assert!(!result.success);
    // Both steps were processed
    assert_eq!(result.steps.len(), 2);

    let broken = result.steps.iter().find(|s| s.name == "broken").unwrap();
    let healthy = result.steps.iter().find(|s| s.name == "healthy").unwrap();
    assert!(!broken.success);
    assert!(healthy.success);
    assert!(marker.exists());
}

#[test]
fn step_execution_error_stops_when_not_allow_failure() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("second.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [broken, healthy]
        "#,
    )
    .unwrap();

    // Before-hook failure with allow_failure = false (default).
    // Previously this returned Err and aborted the entire run.
    // Now it should produce a WorkflowResult with success=false.
    let mut broken_step = make_step("broken", "echo main", vec![]);
    broken_step.hooks.before = vec!["exit 1".to_string()];

    let mut steps = HashMap::new();
    steps.insert("broken".to_string(), broken_step);
    steps.insert(
        "healthy".to_string(),
        make_step(
            "healthy",
            &format!("touch {}", marker.display()),
            vec!["broken".to_string()],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    // Returns Ok (not Err), marked as failed
    assert!(!result.success);
    // Only broken step ran; healthy was blocked
    assert_eq!(result.steps.len(), 1);
    assert!(!result.steps[0].success);
    assert!(!marker.exists());
}

#[test]
fn run_with_ui_step_error_continues_with_allow_failure() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("second.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [broken, healthy]
        "#,
    )
    .unwrap();

    let mut broken_step = make_step("broken", "echo main", vec![]);
    broken_step.hooks.before = vec!["exit 1".to_string()];
    broken_step.behavior.allow_failure = true;

    let mut steps = HashMap::new();
    steps.insert("broken".to_string(), broken_step);
    steps.insert(
        "healthy".to_string(),
        make_step(
            "healthy",
            &format!("touch {}", marker.display()),
            vec!["broken".to_string()],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(!result.success);
    assert_eq!(result.steps.len(), 2);

    let broken = result.steps.iter().find(|s| s.name == "broken").unwrap();
    let healthy = result.steps.iter().find(|s| s.name == "healthy").unwrap();
    assert!(!broken.success);
    assert!(healthy.success);
    assert!(marker.exists());
}

#[test]
fn run_with_ui_shows_error_output_on_failure() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [broken]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "broken".to_string(),
        make_step("broken", "echo 'something went wrong' >&2; exit 1", vec![]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(!result.success);
    // Captured stderr should be surfaced as the error output (no internal exit code noise)
    assert!(workflow_display.has_message("something went wrong"));
}

/// Error block indent is determined by the step number width. For a single-step
/// workflow `[1/1]` — 5 chars + space — the indent is 6.
#[test]
fn run_with_ui_error_block_indent_single_step() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [broken]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert("broken".to_string(), make_step("broken", "exit 1", vec![]));

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();

    let mut workflow_display = MockWorkflowDisplay::new();
    runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    let state = workflow_display.state();
    let blocks = &state.step_error_blocks;
    assert!(
        !blocks.is_empty(),
        "expected an error block from failed step"
    );
    // [1/1] is 5 chars wide, plus one space → indent 6
    assert_eq!(
        blocks[0].3, 6,
        "error block indent should match `[1/1] ` width"
    );
}

/// In a 10-step workflow the step number rendering becomes `[1/10]` (6 chars +
/// space = 7). Verify the error block indent tracks the wider numbering.
#[test]
fn run_with_ui_error_block_indent_two_digit_total() {
    let temp = TempDir::new().unwrap();

    // 10 steps: only the first one runs and fails; the rest are blocked.
    let mut yaml = String::from("workflows:\n  default:\n    steps: [");
    let names: Vec<String> = (1..=10).map(|i| format!("s{}", i)).collect();
    yaml.push_str(&names.join(", "));
    yaml.push_str("]\n");
    let config: BivvyConfig = serde_yaml::from_str(&yaml).unwrap();

    let mut steps = HashMap::new();
    steps.insert("s1".to_string(), make_step("s1", "exit 1", vec![]));
    for i in 2..=10 {
        let name = format!("s{}", i);
        let prev = format!("s{}", i - 1);
        steps.insert(name.clone(), make_step(&name, "true", vec![prev]));
    }

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();

    let mut workflow_display = MockWorkflowDisplay::new();
    runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    let state = workflow_display.state();
    let blocks = &state.step_error_blocks;
    assert!(
        !blocks.is_empty(),
        "expected an error block from failed step"
    );
    // [1/10] is 6 chars wide, plus one space → indent 7
    assert_eq!(
        blocks[0].3, 7,
        "error block indent should match `[1/10] ` width"
    );
}

#[test]
fn allow_failure_lets_all_dependent_steps_run() {
    let temp = TempDir::new().unwrap();
    let marker_b = temp.path().join("b.txt");
    let marker_c = temp.path().join("c.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [a, b, c]
        "#,
    )
    .unwrap();

    // Step a fails but has allow_failure; b and c form a chain
    let mut step_a = make_step("a", "exit 1", vec![]);
    step_a.behavior.allow_failure = true;

    let mut steps = HashMap::new();
    steps.insert("a".to_string(), step_a);
    steps.insert(
        "b".to_string(),
        make_step(
            "b",
            &format!("touch {}", marker_b.display()),
            vec!["a".to_string()],
        ),
    );
    steps.insert(
        "c".to_string(),
        make_step(
            "c",
            &format!("touch {}", marker_c.display()),
            vec!["b".to_string()],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(!result.success);
    // All 3 steps ran despite a's failure
    assert_eq!(result.steps.len(), 3);

    let step_a_result = result.steps.iter().find(|s| s.name == "a").unwrap();
    let step_b_result = result.steps.iter().find(|s| s.name == "b").unwrap();
    let step_c_result = result.steps.iter().find(|s| s.name == "c").unwrap();
    assert!(!step_a_result.success);
    assert!(step_b_result.success);
    assert!(step_c_result.success);
    assert!(marker_b.exists());
    assert!(marker_c.exists());
}

#[test]
fn independent_steps_continue_after_failure() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("independent.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [failing, independent]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "failing".to_string(),
        make_step("failing", "exit 1", vec![]),
    );
    // independent has no depends_on, so it should still run
    steps.insert(
        "independent".to_string(),
        make_step(
            "independent",
            &format!("touch {}", marker.display()),
            vec![],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(!result.success);
    // Both steps should appear in results
    assert_eq!(result.steps.len(), 2);
    let failing = result.steps.iter().find(|s| s.name == "failing").unwrap();
    let independent = result
        .steps
        .iter()
        .find(|s| s.name == "independent")
        .unwrap();
    assert!(!failing.success);
    assert!(independent.success);
    assert!(marker.exists());
}

#[test]
fn transitive_dependency_blocked() {
    let temp = TempDir::new().unwrap();
    let marker_b = temp.path().join("b.txt");
    let marker_c = temp.path().join("c.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [a, b, c]
        "#,
    )
    .unwrap();

    // a fails → b blocked (depends on a) → c blocked (depends on b)
    let mut steps = HashMap::new();
    steps.insert("a".to_string(), make_step("a", "exit 1", vec![]));
    steps.insert(
        "b".to_string(),
        make_step(
            "b",
            &format!("touch {}", marker_b.display()),
            vec!["a".to_string()],
        ),
    );
    steps.insert(
        "c".to_string(),
        make_step(
            "c",
            &format!("touch {}", marker_c.display()),
            vec!["b".to_string()],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(!result.success);
    // Only a ran; b and c were blocked
    assert_eq!(result.steps.len(), 1);
    assert_eq!(result.steps[0].name, "a");
    assert!(!marker_b.exists());
    assert!(!marker_c.exists());
}

#[test]
fn run_with_ui_auto_runs_all_steps_without_prompting() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [first, second]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "first".to_string(),
        make_step("first", "echo first", vec![]),
    );
    steps.insert(
        "second".to_string(),
        make_step("second", "echo second", vec![]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert_eq!(result.steps.len(), 2);
    // Steps auto-run without prompting
    assert!(ui.prompts_shown().is_empty());
    assert!(!result.steps[0].skipped);
    assert!(!result.steps[1].skipped);
}

#[test]
fn run_with_ui_confirm_step_skipped_when_declined() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("ran.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [optional]
        "#,
    )
    .unwrap();

    let mut step = make_step("optional", &format!("touch {}", marker.display()), vec![]);
    step.behavior.confirm = true;

    let mut steps = HashMap::new();
    steps.insert("optional".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_prompt_response("confirm_optional", "no");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert_eq!(result.steps.len(), 1);
    assert!(result.steps[0].skipped);
    assert!(!marker.exists());
    assert!(ui.prompts_shown().contains(&"confirm_optional".to_string()));
}

#[test]
fn run_with_ui_no_prompt_when_not_skippable() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [required]
        "#,
    )
    .unwrap();

    let mut step = make_step("required", "echo required", vec![]);
    step.behavior.skippable = false;

    let mut steps = HashMap::new();
    steps.insert("required".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // No run prompt for non-skippable steps
    assert!(!ui.prompts_shown().contains(&"run_required".to_string()));
}

#[test]
fn run_with_ui_no_prompt_when_non_interactive() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [hello]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "hello".to_string(),
        make_step("hello", "echo hello", vec![]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    // Not interactive (default)

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert!(ui.prompts_shown().is_empty());
}

#[test]
fn run_with_ui_satisfied_step_auto_skips_no_prompts() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("marker.txt"), "done").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [install]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "install".to_string(),
        make_step_with_check(
            "install",
            "echo installed",
            Some(crate::checks::Check::Presence {
                name: None,
                target: Some("marker.txt".to_string()),
                kind: Some(crate::checks::PresenceKind::File),
                command: None,
            }),
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // No prompts at all — satisfied steps auto-skip silently
    assert!(ui.prompts_shown().is_empty());
    // Step is check-passed (not skipped)
    assert!(!result.steps[0].skipped);
    assert!(result.steps[0].check_result.is_some());
}

#[test]
fn run_with_ui_blocked_step_shows_warning() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [failing, dependent]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "failing".to_string(),
        make_step("failing", "exit 1", vec![]),
    );
    steps.insert(
        "dependent".to_string(),
        make_step("dependent", "echo dep", vec!["failing".to_string()]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(!result.success);
    // The dependent step should show a blocked message naming the failed dep
    assert!(workflow_display.has_message("Blocked (dependency 'failing' failed)"));
}

// --- 1E-2: Gap checking integration tests ---

use crate::requirements::checker::GapChecker;
use crate::requirements::probe::EnvironmentProbe;
use crate::requirements::registry::RequirementRegistry;
use crate::requirements::status::RequirementStatus;

fn make_gap_checker() -> (EnvironmentProbe, RequirementRegistry) {
    let probe = EnvironmentProbe::run_with_env(|_| Err(std::env::VarError::NotPresent));
    let registry = RequirementRegistry::new();
    (probe, registry)
}

#[test]
fn run_with_ui_proceeds_when_all_satisfied() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("ran.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [hello]
        "#,
    )
    .unwrap();

    let mut step = make_step("hello", &format!("touch {}", marker.display()), vec![]);
    step.requires = vec!["fake-tool".to_string()];

    let mut steps = HashMap::new();
    steps.insert("hello".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let (probe, registry) = make_gap_checker();
    let mut checker = GapChecker::new(&registry, &probe, temp.path());
    // Pre-cache as satisfied
    checker.seed_cache("fake-tool", RequirementStatus::Satisfied);

    let mut ui = MockUI::new();

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: Some(&mut checker),
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert!(marker.exists());
}

#[test]
fn run_with_ui_warns_on_system_only() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [hello]
        "#,
    )
    .unwrap();

    let mut step = make_step("hello", "echo hello", vec![]);
    step.requires = vec!["system-ruby".to_string()];

    let mut steps = HashMap::new();
    steps.insert("hello".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let (probe, registry) = make_gap_checker();
    let mut checker = GapChecker::new(&registry, &probe, temp.path());
    checker.seed_cache(
        "system-ruby",
        RequirementStatus::SystemOnly {
            path: "/usr/bin/ruby".into(),
            install_template: None,
            warning: "System ruby detected at /usr/bin/ruby. Consider using a version manager."
                .to_string(),
        },
    );

    let mut ui = MockUI::new();

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: Some(&mut checker),
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    // Should succeed — SystemOnly allows proceeding
    assert!(result.success);
    // Warning should be shown
    assert!(ui.has_warning("System ruby detected"));
}

#[test]
fn run_with_ui_errors_on_unknown_requirement() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [hello]
        "#,
    )
    .unwrap();

    let mut step = make_step("hello", "echo hello", vec![]);
    step.requires = vec!["nonexistent-xyz".to_string()];

    let mut steps = HashMap::new();
    steps.insert("hello".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let (probe, registry) = make_gap_checker();
    let mut checker = GapChecker::new(&registry, &probe, temp.path());
    // Unknown is not cached — it's the default for unknown requirements
    // But we can pre-cache it for clarity
    checker.seed_cache("nonexistent-xyz", RequirementStatus::Unknown);

    // Non-interactive (default MockUI) → engine skips the step (soft block)
    let mut ui = MockUI::new();

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: Some(&mut checker),
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    // Engine decides Skip(RequirementNotMet) — step is skipped, workflow continues
    assert!(!result.steps.is_empty() || !result.skipped.is_empty());
}

#[test]
fn run_with_ui_non_interactive_fails_on_missing() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [hello]
        "#,
    )
    .unwrap();

    let mut step = make_step("hello", "echo hello", vec![]);
    step.requires = vec!["missing-tool".to_string()];

    let mut steps = HashMap::new();
    steps.insert("hello".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let (probe, registry) = make_gap_checker();
    let mut checker = GapChecker::new(&registry, &probe, temp.path());
    checker.seed_cache(
        "missing-tool",
        RequirementStatus::Missing {
            install_template: None,
            install_hint: Some("brew install missing-tool".to_string()),
        },
    );

    // Non-interactive → engine skips the step (soft block)
    let mut ui = MockUI::new();

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner.run_with_ui(
        &RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        },
        RunInputs {
            gap_checker: Some(&mut checker),
            state: None,
            satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                "/tmp/bivvy_test_sat.json",
            )),
        },
        RunChannels {
            ui: &mut ui,
            workflow_display: &mut workflow_display,
            event_bus: &mut EventBus::new(),
        },
        false,
        &HashMap::new(),
    );

    let result = result.unwrap();
    // Engine decides Skip(RequirementNotMet) — step is skipped, workflow continues
    assert!(!result.steps.is_empty() || !result.skipped.is_empty());
}

#[test]
fn run_with_ui_interactive_warns_on_missing() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [hello]
        "#,
    )
    .unwrap();

    let mut step = make_step("hello", "echo hello", vec![]);
    step.requires = vec!["missing-tool".to_string()];

    let mut steps = HashMap::new();
    steps.insert("hello".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let (probe, registry) = make_gap_checker();
    let mut checker = GapChecker::new(&registry, &probe, temp.path());
    checker.seed_cache(
        "missing-tool",
        RequirementStatus::Missing {
            install_template: None,
            install_hint: Some("brew install missing-tool".to_string()),
        },
    );

    let mut ui = MockUI::new();
    ui.set_interactive(true);

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: Some(&mut checker),
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(!result.success);
    assert!(result.has_blocked_steps());
    assert!(!result.has_failed_steps());
    assert_eq!(
        result.step_reports[0].block_reason,
        Some(crate::runner::json_report::BlockReasonKind::RequirementNotMet)
    );
    assert!(ui.has_warning("Missing requirement"));
    assert!(ui.has_warning("brew install missing-tool"));
}

#[test]
fn run_with_ui_no_gaps_when_requires_empty() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [hello]
        "#,
    )
    .unwrap();

    // Step with empty requires — no gap checking needed
    let step = make_step("hello", "echo hello", vec![]);

    let mut steps = HashMap::new();
    steps.insert("hello".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let (probe, registry) = make_gap_checker();
    let mut checker = GapChecker::new(&registry, &probe, temp.path());

    let mut ui = MockUI::new();

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: Some(&mut checker),
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // No warnings should appear
    assert!(ui.warnings().is_empty());
}

#[test]
fn run_filters_only_environments() {
    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [always, ci_only]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "always".to_string(),
        make_step("always", "echo always", vec![]),
    );
    let mut ci_step = make_step("ci_only", "echo ci", vec![]);
    ci_step.scoping.only_environments = vec!["ci".to_string()];
    steps.insert("ci_only".to_string(), ci_step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions {
        active_environment: Some("development".to_string()),
        ..Default::default()
    };
    let ctx = crate::config::InterpolationContext::new();
    let global_env = HashMap::new();
    let temp = TempDir::new().unwrap();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &global_env,
        })
        .unwrap();

    // ci_only should be skipped in development
    assert_eq!(result.steps.len(), 1);
    assert!(result.skipped.contains(&"ci_only".to_string()));
}

#[test]
fn run_includes_matching_only_environments() {
    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [always, ci_only]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "always".to_string(),
        make_step("always", "echo always", vec![]),
    );
    let mut ci_step = make_step("ci_only", "echo ci", vec![]);
    ci_step.scoping.only_environments = vec!["ci".to_string()];
    steps.insert("ci_only".to_string(), ci_step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions {
        active_environment: Some("ci".to_string()),
        ..Default::default()
    };
    let ctx = crate::config::InterpolationContext::new();
    let global_env = HashMap::new();
    let temp = TempDir::new().unwrap();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &global_env,
        })
        .unwrap();

    // ci_only should run in ci environment
    assert_eq!(result.steps.len(), 2);
    assert!(result.skipped.is_empty());
}

#[test]
fn run_empty_only_environments_runs_always() {
    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [always]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    // Empty only_environments = run in all environments
    let step = make_step("always", "echo always", vec![]);
    assert!(step.scoping.only_environments.is_empty());
    steps.insert("always".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions {
        active_environment: Some("any_env".to_string()),
        ..Default::default()
    };
    let ctx = crate::config::InterpolationContext::new();
    let global_env = HashMap::new();
    let temp = TempDir::new().unwrap();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &global_env,
        })
        .unwrap();

    assert_eq!(result.steps.len(), 1);
    assert!(result.skipped.is_empty());
}

#[test]
fn run_only_environments_skipped_steps_in_result() {
    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [a, b, c]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert("a".to_string(), make_step("a", "echo a", vec![]));

    let mut b = make_step("b", "echo b", vec![]);
    b.scoping.only_environments = vec!["ci".to_string()];
    steps.insert("b".to_string(), b);

    let mut c = make_step("c", "echo c", vec![]);
    c.scoping.only_environments = vec!["staging".to_string()];
    steps.insert("c".to_string(), c);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions {
        active_environment: Some("development".to_string()),
        ..Default::default()
    };
    let ctx = crate::config::InterpolationContext::new();
    let global_env = HashMap::new();
    let temp = TempDir::new().unwrap();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &global_env,
        })
        .unwrap();

    assert_eq!(result.steps.len(), 1);
    assert_eq!(result.skipped.len(), 2);
    assert!(result.skipped.contains(&"b".to_string()));
    assert!(result.skipped.contains(&"c".to_string()));
}

#[test]
fn run_with_progress_respects_only_environments() {
    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [always, ci_only]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "always".to_string(),
        make_step("always", "echo always", vec![]),
    );
    let mut ci_step = make_step("ci_only", "echo ci", vec![]);
    ci_step.scoping.only_environments = vec!["ci".to_string()];
    steps.insert("ci_only".to_string(), ci_step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions {
        active_environment: Some("development".to_string()),
        ..Default::default()
    };
    let ctx = crate::config::InterpolationContext::new();
    let global_env = HashMap::new();
    let temp = TempDir::new().unwrap();

    let mut skipped_names = Vec::new();
    let result = runner
        .run_with_progress(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &global_env,
            },
            None,
            None,
            |progress| {
                if let RunProgress::StepSkipped { name } = progress {
                    skipped_names.push(name.to_string());
                }
            },
        )
        .unwrap();

    assert_eq!(result.steps.len(), 1);
    assert!(skipped_names.contains(&"ci_only".to_string()));
}

// --- 7C: Runner environment tests ---

#[test]
fn runner_env_override_depends_on_changes_graph() {
    // If CI overrides change depends_on, the graph should reflect the new ordering.
    // Base: a (no deps), b depends_on [a], c depends_on [b]
    // CI override: c depends_on [a] instead of [b]  — c can now run right after a.
    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [a, b, c]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert("a".to_string(), make_step("a", "echo a", vec![]));
    steps.insert(
        "b".to_string(),
        make_step("b", "echo b", vec!["a".to_string()]),
    );
    // Simulate CI override already applied: c depends_on [a] instead of [b]
    steps.insert(
        "c".to_string(),
        make_step("c", "echo c", vec!["a".to_string()]),
    );

    let runner = WorkflowRunner::new(&config, steps);
    let graph = runner.build_graph("default").unwrap();

    // c's dependency should be a, not b
    let c_deps = graph.dependencies_of("c").unwrap();
    assert!(c_deps.contains("a"));
    assert!(!c_deps.contains("b"));

    // b and c should be in the same parallel group (both depend only on a)
    let groups = graph.parallel_groups().unwrap();
    assert_eq!(groups.len(), 2); // [a] then [b, c]
    assert_eq!(groups[0], vec!["a"]);
    assert!(groups[1].contains(&"b".to_string()));
    assert!(groups[1].contains(&"c".to_string()));
}

// --- Recovery loop integration tests ---

#[test]
fn recovery_retry_succeeds() {
    // Step fails once, user picks Retry, step succeeds on second attempt.
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("attempt");

    // Command: create marker on second call (first call fails)
    let cmd = format!(
        "if [ -f {m} ]; then exit 0; else touch {m} && exit 1; fi",
        m = marker.display()
    );

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [flaky]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert("flaky".to_string(), make_step("flaky", &cmd, vec![]));

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_default_prompt_response("yes");
    ui.set_prompt_response("recovery_flaky", "retry");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert_eq!(result.steps.len(), 1);
    assert!(result.steps[0].success);
    assert_eq!(
        result.steps[0].recovery_detail.as_deref(),
        Some("succeeded on retry (attempt 2)")
    );
}

#[test]
fn recovery_skip_does_not_block_dependents() {
    // Step fails, user picks Skip. Dependent step runs.
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("dependent_ran.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [failing, dependent]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "failing".to_string(),
        make_step("failing", "exit 1", vec![]),
    );
    steps.insert(
        "dependent".to_string(),
        make_step(
            "dependent",
            &format!("touch {}", marker.display()),
            vec!["failing".to_string()],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_default_prompt_response("yes");
    ui.set_prompt_response("recovery_failing", "skip");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    // Skip does NOT add to failed_steps, so dependent should run
    assert_eq!(result.steps.len(), 2);
    let dependent = result.steps.iter().find(|s| s.name == "dependent").unwrap();
    assert!(dependent.success);
    assert!(marker.exists());
}

#[test]
fn recovery_abort_stops_workflow() {
    // Step fails, user picks Abort. No further steps execute.
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("should_not_run.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [failing, next]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "failing".to_string(),
        make_step("failing", "exit 1", vec![]),
    );
    // next depends on failing to ensure deterministic ordering
    steps.insert(
        "next".to_string(),
        make_step(
            "next",
            &format!("touch {}", marker.display()),
            vec!["failing".to_string()],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_default_prompt_response("yes");
    ui.set_prompt_response("recovery_failing", "abort");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.aborted);
    assert!(!result.success);
    // Only the failing step should have a result; next is blocked by abort
    assert_eq!(result.steps.len(), 1);
    assert!(!marker.exists());
}

#[test]
fn recovery_abort_includes_partial_results() {
    // First step succeeds, second fails and user aborts.
    // Result should include both steps. Third is blocked by dependency.
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [good, bad, third]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert("good".to_string(), make_step("good", "echo ok", vec![]));
    // bad depends on good to enforce ordering
    steps.insert(
        "bad".to_string(),
        make_step("bad", "exit 1", vec!["good".to_string()]),
    );
    // third depends on bad so it comes after and gets blocked by abort
    steps.insert(
        "third".to_string(),
        make_step("third", "echo third", vec!["bad".to_string()]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_default_prompt_response("yes");
    ui.set_prompt_response("recovery_bad", "abort");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.aborted);
    // good + bad should be in results; third should not
    assert_eq!(result.steps.len(), 2);
    let good = result.steps.iter().find(|s| s.name == "good").unwrap();
    let bad = result.steps.iter().find(|s| s.name == "bad").unwrap();
    assert!(good.success);
    assert!(!bad.success);
}

#[test]
fn auto_retry_before_menu() {
    // retry: 2. Step fails 3 times. Menu shown only after auto-retries exhausted.
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [flaky]
        "#,
    )
    .unwrap();

    let mut step = make_step("flaky", "exit 1", vec![]);
    step.execution.retry = 2;

    let mut steps = HashMap::new();
    steps.insert("flaky".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_default_prompt_response("yes");
    ui.set_prompt_response("recovery_flaky", "abort");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.aborted);
    // Recovery prompt should have been shown (after auto-retries exhausted)
    assert!(ui.prompts_shown().contains(&"recovery_flaky".to_string()));
    // Auto-retry messages should appear
    assert!(workflow_display.has_message("Retrying... (attempt 2/3)"));
    assert!(workflow_display.has_message("Retrying... (attempt 3/3)"));
}

#[test]
fn auto_retry_succeeds() {
    // retry: 1. Fails first, succeeds on auto-retry. No menu shown.
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("attempt");

    let cmd = format!(
        "if [ -f {m} ]; then exit 0; else touch {m} && exit 1; fi",
        m = marker.display()
    );

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [flaky]
        "#,
    )
    .unwrap();

    let mut step = make_step("flaky", &cmd, vec![]);
    step.execution.retry = 1;

    let mut steps = HashMap::new();
    steps.insert("flaky".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_default_prompt_response("yes");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // No recovery prompt should have been shown (auto-retry worked)
    assert!(!ui.prompts_shown().contains(&"recovery_flaky".to_string()));
    // Auto-retry message should appear
    assert!(workflow_display.has_message("Retrying... (attempt 2/2)"));
}

#[test]
fn allow_failure_suppresses_menu() {
    // allow_failure: true. No recovery prompt. Workflow continues.
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("next_ran.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [failing, next]
        "#,
    )
    .unwrap();

    let mut failing_step = make_step("failing", "exit 1", vec![]);
    failing_step.behavior.allow_failure = true;

    let mut steps = HashMap::new();
    steps.insert("failing".to_string(), failing_step);
    steps.insert(
        "next".to_string(),
        make_step(
            "next",
            &format!("touch {}", marker.display()),
            vec!["failing".to_string()],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_default_prompt_response("yes");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    // No recovery prompt
    assert!(!ui.prompts_shown().contains(&"recovery_failing".to_string()));
    // Next step still runs
    assert_eq!(result.steps.len(), 2);
    assert!(marker.exists());
}

#[test]
fn non_interactive_no_menu() {
    // Non-interactive: step fails, no prompt, failed_steps populated.
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [failing]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "failing".to_string(),
        make_step("failing", "exit 1", vec![]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    // Not interactive (default)

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(!result.success);
    assert!(!result.aborted);
    // No recovery prompt
    assert!(!ui.prompts_shown().contains(&"recovery_failing".to_string()));
}

#[test]
fn non_interactive_auto_retry() {
    // Non-interactive + retry: 1. Retries silently, no menu.
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("attempt");

    let cmd = format!(
        "if [ -f {m} ]; then exit 0; else touch {m} && exit 1; fi",
        m = marker.display()
    );

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [flaky]
        "#,
    )
    .unwrap();

    let mut step = make_step("flaky", &cmd, vec![]);
    step.execution.retry = 1;

    let mut steps = HashMap::new();
    steps.insert("flaky".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    // Not interactive

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // No recovery prompt
    assert!(!ui.prompts_shown().contains(&"recovery_flaky".to_string()));
}

#[test]
fn recovery_detail_in_skip() {
    // After Skip, recovery_detail is set.
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [failing]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "failing".to_string(),
        make_step("failing", "exit 1", vec![]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_default_prompt_response("yes");
    ui.set_prompt_response("recovery_failing", "skip");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert_eq!(
        result.steps[0].recovery_detail.as_deref(),
        Some("skipped by user after failure")
    );
}

#[test]
fn recovery_detail_in_retry() {
    // After successful retry, recovery_detail records the attempt number.
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("attempt");

    let cmd = format!(
        "if [ -f {m} ]; then exit 0; else touch {m} && exit 1; fi",
        m = marker.display()
    );

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [flaky]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert("flaky".to_string(), make_step("flaky", &cmd, vec![]));

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_default_prompt_response("yes");
    ui.set_prompt_response("recovery_flaky", "retry");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert_eq!(
        result.steps[0].recovery_detail.as_deref(),
        Some("succeeded on retry (attempt 2)")
    );
}

#[test]
fn hint_shown_on_low_confidence() {
    // A low-confidence pattern match shows a hint in the error block.
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [broken]
        "#,
    )
    .unwrap();

    // "command not found: xyz" triggers the low-confidence command_not_found pattern
    let mut steps = HashMap::new();
    steps.insert(
        "broken".to_string(),
        make_step(
            "broken",
            "echo 'command not found: xyz' >&2; exit 127",
            vec![],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    // Non-interactive so no recovery menu
    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(!result.success);
    // Verify hint was passed to show_error_block
    let state = workflow_display.state();
    let blocks = &state.step_error_blocks;
    assert!(!blocks.is_empty());
    let (_, _, hint, _) = &blocks[0];
    assert!(
        hint.is_some(),
        "Expected a hint for 'command not found' pattern"
    );
    assert!(
        hint.as_deref().unwrap().contains("xyz"),
        "Hint should reference the missing command"
    );
}

#[test]
fn recovery_fix_confirmed_retries() {
    // User picks Fix, confirms, fix runs, step re-executes.
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("attempt");

    // Command fails first, succeeds after marker exists
    let cmd = format!(
        "if [ -f {m} ]; then exit 0; else exit 1; fi",
        m = marker.display()
    );

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [bundler]
        "#,
    )
    .unwrap();

    // Use a command that triggers a known pattern: bundler native ext
    let mut step = make_step("bundler", &cmd, vec![]);
    // We need stderr to contain the pattern. Since we can't easily produce
    // stderr with the right pattern from a shell command in a test,
    // we instead test the fix flow by using explicit prompt responses.
    // The fix option won't appear without a pattern match, so we use
    // the custom_fix path instead.
    step.requires = vec![];

    let mut steps = HashMap::new();
    steps.insert("bundler".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_default_prompt_response("yes");
    // First recovery prompt: pick custom_fix (since no pattern will match)
    ui.queue_prompt_responses("recovery_bundler", vec!["custom_fix"]);
    // Enter the fix command
    ui.set_prompt_response("custom_fix_bundler", &format!("touch {}", marker.display()));
    // Confirm fix execution
    ui.set_prompt_response("confirm_fix_bundler", "yes");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert!(marker.exists());
}

#[test]
fn recovery_fix_declined_reprompts() {
    // User picks Fix, declines confirm, menu re-appears, then aborts.
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [broken]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert("broken".to_string(), make_step("broken", "exit 1", vec![]));

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_default_prompt_response("yes");
    // First: pick custom_fix, then abort on second prompt
    ui.queue_prompt_responses("recovery_broken", vec!["custom_fix", "abort"]);
    ui.set_prompt_response("custom_fix_broken", "some-fix-cmd");
    // Decline the fix confirmation
    ui.set_prompt_response("confirm_fix_broken", "no");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(std::path::PathBuf::from(
                    "/tmp/bivvy_test_sat.json",
                )),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.aborted);
}

#[test]
fn runner_env_override_depends_on_cycle_detected() {
    // If CI override introduces a circular dependency, build_graph succeeds
    // but topological_order returns an error.
    // a -> b -> a (cycle)
    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [a, b]
        "#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    // Simulate CI override that created a cycle: a depends_on [b], b depends_on [a]
    steps.insert(
        "a".to_string(),
        make_step("a", "echo a", vec!["b".to_string()]),
    );
    steps.insert(
        "b".to_string(),
        make_step("b", "echo b", vec!["a".to_string()]),
    );

    let runner = WorkflowRunner::new(&config, steps);
    let graph = runner.build_graph("default").unwrap();

    // Topological order should detect the cycle
    let result = graph.topological_order();
    assert!(result.is_err());

    // find_cycle should also detect it
    let cycle = graph.find_cycle();
    assert!(cycle.is_some());
}

#[test]
fn run_records_change_check_baseline_after_successful_step() {
    use crate::checks::SnapshotScope;
    use crate::checks::{BaselineConfig, ChangeKind, Check, OnChange, SizeLimit};
    use crate::snapshots::{SnapshotKey, SnapshotStore};

    let project_dir = TempDir::new().unwrap();
    let snap_dir = TempDir::new().unwrap();
    let lockfile = project_dir.path().join("package.lock");
    fs::write(&lockfile, "version=1").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [install]
        "#,
    )
    .unwrap();

    let check = Check::Change {
        name: None,
        target: "package.lock".to_string(),
        kind: ChangeKind::File,
        on_change: OnChange::Proceed,
        require_step: None,
        baseline: BaselineConfig::EachRun,
        baseline_snapshot: None,
        baseline_git: None,
        size_limit: SizeLimit::default(),
        scope: SnapshotScope::Project,
    };

    let mut step = make_step("install", "exit 0", vec![]);
    step.execution.check = Some(check.clone());

    let mut steps = HashMap::new();
    steps.insert("install".to_string(), step);

    let snapshot_store = SnapshotStore::new(snap_dir.path().to_path_buf());
    let mut runner = WorkflowRunner::with_snapshot_store(&config, steps, snapshot_store);

    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: project_dir.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(result.success);

    let config_hash = check.config_hash();
    let key = SnapshotKey::project("install", config_hash);
    let baseline = runner.snapshot_store_mut().get_baseline(&key, "_last_run");
    assert!(
        baseline.is_some(),
        "baseline must be recorded after successful step execution"
    );
}

#[test]
fn dry_run_does_not_record_change_check_baseline() {
    use crate::checks::SnapshotScope;
    use crate::checks::{BaselineConfig, ChangeKind, Check, OnChange, SizeLimit};
    use crate::snapshots::{SnapshotKey, SnapshotStore};

    let project_dir = TempDir::new().unwrap();
    let snap_dir = TempDir::new().unwrap();
    fs::write(project_dir.path().join("package.lock"), "version=1").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [install]
        "#,
    )
    .unwrap();

    let check = Check::Change {
        name: None,
        target: "package.lock".to_string(),
        kind: ChangeKind::File,
        on_change: OnChange::Proceed,
        require_step: None,
        baseline: BaselineConfig::EachRun,
        baseline_snapshot: None,
        baseline_git: None,
        size_limit: SizeLimit::default(),
        scope: SnapshotScope::Project,
    };

    let mut step = make_step("install", "exit 0", vec![]);
    step.execution.check = Some(check.clone());

    let mut steps = HashMap::new();
    steps.insert("install".to_string(), step);

    let snapshot_store = SnapshotStore::new(snap_dir.path().to_path_buf());
    let mut runner = WorkflowRunner::with_snapshot_store(&config, steps, snapshot_store);

    let options = RunOptions {
        dry_run: true,
        ..RunOptions::default()
    };
    let ctx = InterpolationContext::new();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: project_dir.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(result.success);

    let config_hash = check.config_hash();
    let key = SnapshotKey::project("install", config_hash);
    let baseline = runner.snapshot_store_mut().get_baseline(&key, "_last_run");
    assert!(baseline.is_none(), "dry-run must not record baselines");
}

#[test]
fn run_with_ui_each_run_change_check_skips_unchanged_and_reruns_after_change() {
    use crate::checks::{BaselineConfig, ChangeKind, Check, OnChange, SizeLimit, SnapshotScope};
    use crate::snapshots::SnapshotStore;

    let project_dir = TempDir::new().unwrap();
    let snap_dir = TempDir::new().unwrap();
    let lockfile = project_dir.path().join("Cargo.lock");
    let run_log = project_dir.path().join("runs.log");
    fs::write(&lockfile, "version = 1").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [test]
        "#,
    )
    .unwrap();

    let check = Check::Change {
        name: None,
        target: "Cargo.lock".to_string(),
        kind: ChangeKind::File,
        on_change: OnChange::Proceed,
        require_step: None,
        baseline: BaselineConfig::EachRun,
        baseline_snapshot: None,
        baseline_git: None,
        size_limit: SizeLimit::default(),
        scope: SnapshotScope::Project,
    };

    let mut step = make_step(
        "test",
        &format!("echo ran >> {}", run_log.display()),
        vec![],
    );
    step.execution.check = Some(check);
    step.behavior.rerun_window = "0".parse().unwrap();

    let mut steps = HashMap::new();
    steps.insert("test".to_string(), step);

    let snapshot_store = SnapshotStore::new(snap_dir.path().to_path_buf());
    let mut runner = WorkflowRunner::with_snapshot_store(&config, steps, snapshot_store);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let sat_path = snap_dir.path().join("satisfaction.json");

    let run_once = |runner: &mut WorkflowRunner<'_>| {
        let mut ui = MockUI::new();
        let mut display = MockWorkflowDisplay::new();
        let mut cache = SatisfactionCache::empty(sat_path.clone());
        let mut events = EventBus::new();
        runner
            .run_with_ui(
                &RunContext {
                    options: &options,
                    interpolation: &ctx,
                    project_root: project_dir.path(),
                    base_env: &HashMap::new(),
                    process_env: &HashMap::new(),
                },
                RunInputs {
                    gap_checker: None,
                    state: None,
                    satisfaction_cache: &mut cache,
                },
                RunChannels {
                    ui: &mut ui,
                    workflow_display: &mut display,
                    event_bus: &mut events,
                },
                true,
                &HashMap::new(),
            )
            .unwrap()
    };

    let first = run_once(&mut runner);
    assert!(first.success);
    assert!(first.steps[0].actually_executed());
    assert_eq!(fs::read_to_string(&run_log).unwrap().lines().count(), 1);

    let second = run_once(&mut runner);
    assert!(second.success);
    assert!(
        second.steps[0].was_check_passed(),
        "second run with unchanged file must pass change check and skip"
    );
    assert_eq!(fs::read_to_string(&run_log).unwrap().lines().count(), 1);

    fs::write(&lockfile, "version = 2").unwrap();
    let third = run_once(&mut runner);
    assert!(third.success);
    assert!(
        third.steps[0].actually_executed(),
        "third run after file change must execute"
    );
    assert_eq!(fs::read_to_string(&run_log).unwrap().lines().count(), 2);

    let fourth = run_once(&mut runner);
    assert!(fourth.success);
    assert!(
        fourth.steps[0].was_check_passed(),
        "fourth run after updated each_run baseline must skip again"
    );
    assert_eq!(fs::read_to_string(&run_log).unwrap().lines().count(), 2);
}

#[test]
fn run_with_ui_first_run_change_check_skips_unchanged_and_reruns_after_change() {
    use crate::checks::{BaselineConfig, ChangeKind, Check, OnChange, SizeLimit, SnapshotScope};
    use crate::snapshots::SnapshotStore;

    let project_dir = TempDir::new().unwrap();
    let snap_dir = TempDir::new().unwrap();
    let lockfile = project_dir.path().join("Cargo.lock");
    let run_log = project_dir.path().join("runs.log");
    fs::write(&lockfile, "version = 1").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [test]
        "#,
    )
    .unwrap();

    let check = Check::Change {
        name: None,
        target: "Cargo.lock".to_string(),
        kind: ChangeKind::File,
        on_change: OnChange::Proceed,
        require_step: None,
        baseline: BaselineConfig::FirstRun,
        baseline_snapshot: None,
        baseline_git: None,
        size_limit: SizeLimit::default(),
        scope: SnapshotScope::Project,
    };

    let mut step = make_step(
        "test",
        &format!("echo ran >> {}", run_log.display()),
        vec![],
    );
    step.execution.check = Some(check);
    step.behavior.rerun_window = "0".parse().unwrap();

    let mut steps = HashMap::new();
    steps.insert("test".to_string(), step);

    let snapshot_store = SnapshotStore::new(snap_dir.path().to_path_buf());
    let mut runner = WorkflowRunner::with_snapshot_store(&config, steps, snapshot_store);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let sat_path = snap_dir.path().join("satisfaction.json");

    let run_once = |runner: &mut WorkflowRunner<'_>| {
        let mut ui = MockUI::new();
        let mut display = MockWorkflowDisplay::new();
        let mut cache = SatisfactionCache::empty(sat_path.clone());
        let mut events = EventBus::new();
        runner
            .run_with_ui(
                &RunContext {
                    options: &options,
                    interpolation: &ctx,
                    project_root: project_dir.path(),
                    base_env: &HashMap::new(),
                    process_env: &HashMap::new(),
                },
                RunInputs {
                    gap_checker: None,
                    state: None,
                    satisfaction_cache: &mut cache,
                },
                RunChannels {
                    ui: &mut ui,
                    workflow_display: &mut display,
                    event_bus: &mut events,
                },
                true,
                &HashMap::new(),
            )
            .unwrap()
    };

    let first = run_once(&mut runner);
    assert!(first.success);
    assert!(first.steps[0].actually_executed());

    let second = run_once(&mut runner);
    assert!(second.success);
    assert!(
        second.steps[0].was_check_passed(),
        "second run matching first_run baseline must skip"
    );

    fs::write(&lockfile, "version = 2").unwrap();
    let third = run_once(&mut runner);
    assert!(third.success);
    assert!(
        third.steps[0].actually_executed(),
        "third run diverging from first_run baseline must execute"
    );

    let fourth = run_once(&mut runner);
    assert!(fourth.success);
    assert!(
        fourth.steps[0].actually_executed(),
        "fourth run still diverging from first_run baseline must still execute"
    );

    fs::write(&lockfile, "version = 1").unwrap();
    let fifth = run_once(&mut runner);
    assert!(fifth.success);
    assert!(
        fifth.steps[0].was_check_passed(),
        "fifth run matching original first_run baseline must skip"
    );
}

#[test]
fn run_with_ui_workflow_scoped_change_check_skips_unchanged() {
    use crate::checks::{BaselineConfig, ChangeKind, Check, OnChange, SizeLimit, SnapshotScope};
    use crate::snapshots::SnapshotStore;

    let project_dir = TempDir::new().unwrap();
    let snap_dir = TempDir::new().unwrap();
    let lockfile = project_dir.path().join("Cargo.lock");
    fs::write(&lockfile, "version = 1").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              ci:
                steps: [test]
        "#,
    )
    .unwrap();

    let check = Check::Change {
        name: None,
        target: "Cargo.lock".to_string(),
        kind: ChangeKind::File,
        on_change: OnChange::Proceed,
        require_step: None,
        baseline: BaselineConfig::EachRun,
        baseline_snapshot: None,
        baseline_git: None,
        size_limit: SizeLimit::default(),
        scope: SnapshotScope::Workflow,
    };

    let mut step = make_step("test", "exit 0", vec![]);
    step.execution.check = Some(check);
    step.behavior.rerun_window = "0".parse().unwrap();

    let mut steps = HashMap::new();
    steps.insert("test".to_string(), step);

    let snapshot_store = SnapshotStore::new(snap_dir.path().to_path_buf());
    let mut runner = WorkflowRunner::with_snapshot_store(&config, steps, snapshot_store);
    let options = RunOptions {
        workflow: Some("ci".to_string()),
        ..RunOptions::default()
    };
    let ctx = InterpolationContext::new();
    let sat_path = snap_dir.path().join("satisfaction.json");

    let run_once = |runner: &mut WorkflowRunner<'_>| {
        let mut ui = MockUI::new();
        let mut display = MockWorkflowDisplay::new();
        let mut cache = SatisfactionCache::empty(sat_path.clone());
        let mut events = EventBus::new();
        runner
            .run_with_ui(
                &RunContext {
                    options: &options,
                    interpolation: &ctx,
                    project_root: project_dir.path(),
                    base_env: &HashMap::new(),
                    process_env: &HashMap::new(),
                },
                RunInputs {
                    gap_checker: None,
                    state: None,
                    satisfaction_cache: &mut cache,
                },
                RunChannels {
                    ui: &mut ui,
                    workflow_display: &mut display,
                    event_bus: &mut events,
                },
                true,
                &HashMap::new(),
            )
            .unwrap()
    };

    let first = run_once(&mut runner);
    assert!(first.success);
    assert!(first.steps[0].actually_executed());

    let second = run_once(&mut runner);
    assert!(second.success);
    assert!(
        second.steps[0].was_check_passed(),
        "workflow-scoped change check must find workflow baseline recorded after first run"
    );
}

#[test]
fn non_ui_run_evaluates_change_precondition_with_step_context() {
    use crate::checks::{BaselineConfig, ChangeKind, Check, OnChange, SizeLimit, SnapshotScope};
    use crate::snapshots::{SnapshotKey, SnapshotStore};

    let project_dir = TempDir::new().unwrap();
    let snap_dir = TempDir::new().unwrap();
    fs::write(project_dir.path().join("lock.txt"), "v1").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              default:
                steps: [deploy]
        "#,
    )
    .unwrap();

    let precondition = Check::Change {
        name: None,
        target: "lock.txt".to_string(),
        kind: ChangeKind::File,
        on_change: OnChange::Fail,
        require_step: None,
        baseline: BaselineConfig::EachRun,
        baseline_snapshot: None,
        baseline_git: None,
        size_limit: SizeLimit::default(),
        scope: SnapshotScope::Project,
    };

    let initial_hash =
        crate::checks::change::hash_target("lock.txt", &ChangeKind::File, project_dir.path())
            .unwrap();
    let mut snapshot_store = SnapshotStore::new(snap_dir.path().to_path_buf());
    let key = SnapshotKey::project("deploy", precondition.config_hash());
    snapshot_store.record_baseline(&key, "_last_run", initial_hash, "lock.txt".to_string());

    let mut step = make_step("deploy", "exit 0", vec![]);
    step.execution.precondition = Some(precondition);
    let mut steps = HashMap::new();
    steps.insert("deploy".to_string(), step);

    let mut runner = WorkflowRunner::with_snapshot_store(&config, steps, snapshot_store);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: project_dir.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();
    assert!(result.success);

    fs::write(project_dir.path().join("lock.txt"), "v2").unwrap();
    let failed = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: project_dir.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();
    assert!(!failed.success);
    assert_eq!(failed.steps.len(), 1);
    let err_msg = failed.steps[0].error.as_deref().unwrap_or("");
    assert!(
        err_msg.contains("Precondition failed") && err_msg.contains("changed"),
        "expected precondition failure mentioning change, got: {}",
        err_msg
    );
}

#[test]
fn included_workflow_steps_join_dependency_graph_and_deduplicate() {
    let temp = TempDir::new().unwrap();
    let log_file = temp.path().join("exec.log");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
workflows:
  common:
    steps: [shared]
  left:
    steps:
      - workflow: common
      - left_step
  right:
    steps:
      - workflow: common
      - right_step
  outer:
    steps:
      - workflow: left
      - workflow: right
      - final_step
"#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    for (name, deps) in [
        ("shared", vec![]),
        ("left_step", vec!["shared".to_string()]),
        ("right_step", vec!["shared".to_string()]),
        (
            "final_step",
            vec!["left_step".to_string(), "right_step".to_string()],
        ),
    ] {
        let cmd = format!("printf '{name}\\n' >> {}", log_file.display());
        steps.insert(name.to_string(), make_step(name, &cmd, deps));
    }

    let mut runner = WorkflowRunner::new(&config, steps);
    let graph = runner.build_graph("outer").unwrap();
    let parallel_groups = graph.parallel_groups().unwrap();
    assert_eq!(parallel_groups[0], vec!["shared"]);
    assert_eq!(parallel_groups[1], vec!["left_step", "right_step"]);
    assert_eq!(parallel_groups[2], vec!["final_step"]);

    let options = RunOptions {
        workflow: Some("outer".to_string()),
        ..Default::default()
    };
    let ctx = InterpolationContext::new();
    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(result.success);
    let lines: Vec<String> = fs::read_to_string(&log_file)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(
        lines,
        vec!["shared", "left_step", "right_step", "final_step"]
    );
}

#[test]
fn included_workflow_env_scoping_and_outer_override() {
    let temp = TempDir::new().unwrap();
    let outer_out = temp.path().join("outer.txt");
    let inner_out = temp.path().join("inner.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  env:
    GLOBAL_VAR: from_global
    OVERRIDE_ME: from_global
workflows:
  inner:
    steps: [inner_step]
    env:
      INNER_ONLY: from_inner
      OVERRIDE_ME: from_inner
      OUTER_WINS: from_inner
  outer:
    steps:
      - outer_step
      - workflow: inner
    env:
      OUTER_WINS: from_outer
"#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "outer_step".to_string(),
        make_step(
            "outer_step",
            &format!(
                "printf '%s|%s|%s|%s' \"$GLOBAL_VAR\" \"$INNER_ONLY\" \"$OVERRIDE_ME\" \"$OUTER_WINS\" > {}",
                outer_out.display()
            ),
            vec![],
        ),
    );
    steps.insert(
        "inner_step".to_string(),
        make_step(
            "inner_step",
            &format!(
                "printf '%s|%s|%s|%s' \"$GLOBAL_VAR\" \"$INNER_ONLY\" \"$OVERRIDE_ME\" \"$OUTER_WINS\" > {}",
                inner_out.display()
            ),
            vec![],
        ),
    );

    let base_env = crate::config::build_yaml_env_stack(&config, "outer", temp.path())
        .unwrap()
        .resolve();

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions {
        workflow: Some("outer".to_string()),
        ..Default::default()
    };
    let ctx = InterpolationContext::new();
    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &base_env,
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(result.success);
    assert_eq!(
        fs::read_to_string(&outer_out).unwrap(),
        "from_global||from_global|from_outer"
    );
    assert_eq!(
        fs::read_to_string(&inner_out).unwrap(),
        "from_global|from_inner|from_inner|from_outer"
    );
}

#[test]
fn run_with_ui_honors_per_step_non_interactive_and_override_precedence() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
workflows:
  inner:
    steps: [inner_confirm]
    settings:
      non_interactive: true
    auto_run_steps: false
  outer:
    steps:
      - outer_confirm
      - workflow: inner
"#,
    )
    .unwrap();

    let mut outer_step = make_step("outer_confirm", "exit 0", vec![]);
    outer_step.behavior.confirm = true;
    let mut inner_step = make_step("inner_confirm", "exit 0", vec![]);
    inner_step.behavior.confirm = true;

    let mut steps = HashMap::new();
    steps.insert("outer_confirm".to_string(), outer_step);
    steps.insert("inner_confirm".to_string(), inner_step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions {
        workflow: Some("outer".to_string()),
        ..Default::default()
    };
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_prompt_response("confirm_outer_confirm", "true");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(temp.path().join("sat.json")),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    // Outer step prompted (outer workflow is interactive), inner step did NOT prompt
    // (inner workflow has settings.non_interactive: true).
    assert!(ui
        .prompts_shown()
        .contains(&"confirm_outer_confirm".to_string()));
    assert!(!ui
        .prompts_shown()
        .contains(&"confirm_inner_confirm".to_string()));
}

#[test]
fn run_with_ui_outer_non_interactive_false_overrides_inner_true() {
    let temp = TempDir::new().unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
workflows:
  inner:
    steps: [inner_confirm]
    settings:
      non_interactive: true
  outer:
    steps:
      - workflow: inner
    settings:
      non_interactive: false
"#,
    )
    .unwrap();

    let mut inner_step = make_step("inner_confirm", "exit 0", vec![]);
    inner_step.behavior.confirm = true;

    let mut steps = HashMap::new();
    steps.insert("inner_confirm".to_string(), inner_step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions {
        workflow: Some("outer".to_string()),
        ..Default::default()
    };
    let ctx = InterpolationContext::new();

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_prompt_response("confirm_inner_confirm", "true");

    let mut workflow_display = MockWorkflowDisplay::new();
    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(temp.path().join("sat.json")),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut workflow_display,
                event_bus: &mut EventBus::new(),
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert!(ui
        .prompts_shown()
        .contains(&"confirm_inner_confirm".to_string()));
}

#[cfg(unix)]
#[test]
fn workflow_run_applies_workflow_after_always_and_preserves_after_hook_errors() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("after-ran.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
workflows:
  gated:
    steps: [failing]
    settings:
      after_always: true
"#,
    )
    .unwrap();

    let mut step = make_step("failing", "echo 'step err' >&2; exit 4", vec![]);
    step.hooks.after = vec![
        "echo 'after err' >&2; exit 2".to_string(),
        format!("printf '%s' \"$BIVVY_STEP_OUTCOME\" > {}", marker.display()),
    ];

    let mut steps = HashMap::new();
    steps.insert("failing".to_string(), step);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions {
        workflow: Some("gated".to_string()),
        ..Default::default()
    };
    let ctx = InterpolationContext::new();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(!result.success);
    assert_eq!(result.steps.len(), 1);
    let step_res = &result.steps[0];
    assert!(!step_res.success);
    assert_eq!(step_res.exit_code, Some(4));
    assert!(step_res
        .output
        .as_deref()
        .unwrap_or("")
        .contains("step err"));
    assert_eq!(step_res.after_hook_errors.len(), 1);
    assert!(step_res.after_hook_errors[0].contains("after err"));
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "failed");
}

#[cfg(unix)]
fn barrier_command(my_file: &std::path::Path, peer_file: &std::path::Path) -> String {
    format!(
        "touch '{mine}'; i=0; while [ ! -f '{peer}' ]; do i=$((i + 1)); if [ $i -ge 200 ]; then exit 1; fi; sleep 0.02; done",
        mine = my_file.display(),
        peer = peer_file.display()
    )
}

#[cfg(unix)]
fn concurrency_probe_command(dir: &std::path::Path, target_peak: usize) -> String {
    format!(
        "LOCK='{d}/lock'; ACTIVE='{d}/active'; MAX='{d}/max'; \
         while ! mkdir \"$LOCK\" 2>/dev/null; do sleep 0.005; done; \
         cur=$(cat \"$ACTIVE\" 2>/dev/null || echo 0); \
         cur=$((cur + 1)); echo \"$cur\" > \"$ACTIVE\"; \
         mx=$(cat \"$MAX\" 2>/dev/null || echo 0); \
         if [ \"$cur\" -gt \"$mx\" ]; then echo \"$cur\" > \"$MAX\"; fi; \
         rmdir \"$LOCK\"; \
         if [ {target} -gt 1 ]; then \
           i=0; while [ \"$(cat \"$MAX\" 2>/dev/null || echo 0)\" -lt {target} ] && [ $i -lt 150 ]; do i=$((i + 1)); sleep 0.02; done; \
         fi; \
         sleep 0.05; \
         while ! mkdir \"$LOCK\" 2>/dev/null; do sleep 0.005; done; \
         cur=$(cat \"$ACTIVE\" 2>/dev/null || echo 1); \
         cur=$((cur - 1)); echo \"$cur\" > \"$ACTIVE\"; \
         rmdir \"$LOCK\"",
        d = dir.display(),
        target = target_peak
    )
}

#[cfg(unix)]
#[test]
fn parallel_false_keeps_sequential_execution_order() {
    let temp = TempDir::new().unwrap();
    let log_file = temp.path().join("order.log");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: false
workflows:
  default:
    steps: [first, second]
"#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "first".to_string(),
        make_step(
            "first",
            &format!(
                "echo first_start >> '{f}'; sleep 0.05; echo first_end >> '{f}'",
                f = log_file.display()
            ),
            vec![],
        ),
    );
    steps.insert(
        "second".to_string(),
        make_step(
            "second",
            &format!(
                "echo second_start >> '{f}'; echo second_end >> '{f}'",
                f = log_file.display()
            ),
            vec![],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(result.success);
    let lines: Vec<String> = fs::read_to_string(&log_file)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        lines,
        vec!["first_start", "first_end", "second_start", "second_end"]
    );
}

#[cfg(unix)]
#[test]
fn parallel_true_runs_independent_steps_concurrently() {
    let temp = TempDir::new().unwrap();
    let a_started = temp.path().join("a.started");
    let b_started = temp.path().join("b.started");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: true
  max_parallel: 2
workflows:
  default:
    steps: [a, b]
"#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "a".to_string(),
        make_step("a", &barrier_command(&a_started, &b_started), vec![]),
    );
    steps.insert(
        "b".to_string(),
        make_step("b", &barrier_command(&b_started, &a_started), vec![]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(result.success);
    let names: Vec<&str> = result.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["a", "b"]);
}

#[cfg(unix)]
#[test]
fn parallel_enforces_max_parallel_cap_and_clamps_zero_to_one() {
    let temp = TempDir::new().unwrap();
    let probe_cmd = concurrency_probe_command(temp.path(), 2);

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: true
  max_parallel: 2
workflows:
  default:
    steps: [s1, s2, s3, s4, s5]
"#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    for name in ["s1", "s2", "s3", "s4", "s5"] {
        steps.insert(name.to_string(), make_step(name, &probe_cmd, vec![]));
    }

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(result.success);
    assert_eq!(result.steps.len(), 5);
    let peak: usize = fs::read_to_string(temp.path().join("max"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(peak, 2, "expected peak concurrency of 2, observed {peak}");

    let zero_dir = TempDir::new().unwrap();
    let zero_probe = concurrency_probe_command(zero_dir.path(), 1);
    let zero_cfg: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: true
  max_parallel: 0
workflows:
  default:
    steps: [z1, z2]
"#,
    )
    .unwrap();
    let mut zero_steps = HashMap::new();
    zero_steps.insert("z1".to_string(), make_step("z1", &zero_probe, vec![]));
    zero_steps.insert("z2".to_string(), make_step("z2", &zero_probe, vec![]));
    let mut zero_runner = WorkflowRunner::new(&zero_cfg, zero_steps);
    let zero_res = zero_runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: zero_dir.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();
    assert!(zero_res.success);
    let zero_peak: usize = fs::read_to_string(zero_dir.path().join("max"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(zero_peak, 1);
}

#[cfg(unix)]
#[test]
fn parallel_diamond_respects_dependency_order() {
    let temp = TempDir::new().unwrap();
    let root_done = temp.path().join("root.done");
    let left_started = temp.path().join("left.started");
    let left_done = temp.path().join("left.done");
    let right_started = temp.path().join("right.started");
    let right_done = temp.path().join("right.done");
    let join_ok = temp.path().join("join.ok");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: true
  max_parallel: 4
workflows:
  default:
    steps: [root, left, right, join]
"#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert(
        "root".to_string(),
        make_step("root", &format!("touch '{}'", root_done.display()), vec![]),
    );
    steps.insert(
        "left".to_string(),
        make_step(
            "left",
            &format!(
                "[ -f '{root}' ] && {barrier} && touch '{done}'",
                root = root_done.display(),
                barrier = barrier_command(&left_started, &right_started),
                done = left_done.display()
            ),
            vec!["root".to_string()],
        ),
    );
    steps.insert(
        "right".to_string(),
        make_step(
            "right",
            &format!(
                "[ -f '{root}' ] && {barrier} && touch '{done}'",
                root = root_done.display(),
                barrier = barrier_command(&right_started, &left_started),
                done = right_done.display()
            ),
            vec!["root".to_string()],
        ),
    );
    steps.insert(
        "join".to_string(),
        make_step(
            "join",
            &format!(
                "[ -f '{left}' ] && [ -f '{right}' ] && touch '{ok}'",
                left = left_done.display(),
                right = right_done.display(),
                ok = join_ok.display()
            ),
            vec!["left".to_string(), "right".to_string()],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(result.success);
    assert!(join_ok.exists());
    let names: Vec<&str> = result.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["root", "left", "right", "join"]);
}

#[cfg(unix)]
#[test]
fn parallel_failure_and_precondition_block_only_dependents() {
    use crate::checks::Check;

    for parallel in [false, true] {
        let temp = TempDir::new().unwrap();
        let dep_marker = temp.path().join("dep.ran");
        let trans_marker = temp.path().join("trans.ran");
        let precond_dep_marker = temp.path().join("precond_dep.ran");
        let indep_marker = temp.path().join("indep.ran");
        let allow_dep_marker = temp.path().join("allow_dep.ran");

        let config: BivvyConfig = serde_yaml::from_str(&format!(
            r#"
settings:
  parallel: {parallel}
  max_parallel: 4
workflows:
  default:
    steps: [failing, dep_on_fail, trans_dep, precond_fail, dep_on_precond, soft_fail, after_soft, independent]
"#
        ))
        .unwrap();

        let mut precond_step = make_step("precond_fail", "exit 0", vec![]);
        precond_step.execution.precondition = Some(Check::Presence {
            name: None,
            target: Some("does/not/exist".to_string()),
            kind: Some(crate::checks::PresenceKind::File),
            command: None,
        });

        let mut soft_step = make_step("soft_fail", "exit 1", vec![]);
        soft_step.behavior.allow_failure = true;

        let mut steps = HashMap::new();
        steps.insert(
            "failing".to_string(),
            make_step("failing", "exit 1", vec![]),
        );
        steps.insert(
            "dep_on_fail".to_string(),
            make_step(
                "dep_on_fail",
                &format!("touch '{}'", dep_marker.display()),
                vec!["failing".to_string()],
            ),
        );
        steps.insert(
            "trans_dep".to_string(),
            make_step(
                "trans_dep",
                &format!("touch '{}'", trans_marker.display()),
                vec!["dep_on_fail".to_string()],
            ),
        );
        steps.insert("precond_fail".to_string(), precond_step);
        steps.insert(
            "dep_on_precond".to_string(),
            make_step(
                "dep_on_precond",
                &format!("touch '{}'", precond_dep_marker.display()),
                vec!["precond_fail".to_string()],
            ),
        );
        steps.insert("soft_fail".to_string(), soft_step);
        steps.insert(
            "after_soft".to_string(),
            make_step(
                "after_soft",
                &format!("touch '{}'", allow_dep_marker.display()),
                vec!["soft_fail".to_string()],
            ),
        );
        steps.insert(
            "independent".to_string(),
            make_step(
                "independent",
                &format!("touch '{}'", indep_marker.display()),
                vec![],
            ),
        );

        let project_id = crate::state::ProjectId::from_path(temp.path()).unwrap();
        let mut state = crate::state::StateStore::new(&project_id);
        let mut runner = WorkflowRunner::new(&config, steps);
        let options = RunOptions::default();
        let ctx = InterpolationContext::new();
        let mut skipped_events = Vec::new();
        let result = runner
            .run_with_progress(
                &RunContext {
                    options: &options,
                    interpolation: &ctx,
                    project_root: temp.path(),
                    base_env: &HashMap::new(),
                    process_env: &HashMap::new(),
                },
                None,
                Some(&mut state),
                |ev| {
                    if let RunProgress::StepSkipped { name } = ev {
                        skipped_events.push(name.to_string());
                    }
                },
            )
            .unwrap();

        assert!(!result.success, "parallel={parallel}");
        assert!(!dep_marker.exists(), "parallel={parallel}");
        assert!(!trans_marker.exists(), "parallel={parallel}");
        assert!(!precond_dep_marker.exists(), "parallel={parallel}");
        assert!(indep_marker.exists(), "parallel={parallel}");
        assert!(allow_dep_marker.exists(), "parallel={parallel}");

        assert_eq!(
            state.get_step("failing").map(|s| s.status),
            Some(crate::state::StepStatus::Failed)
        );
        assert_eq!(
            state.get_step("precond_fail").map(|s| s.status),
            Some(crate::state::StepStatus::Failed)
        );
        assert_eq!(
            state.get_step("independent").map(|s| s.status),
            Some(crate::state::StepStatus::Success)
        );
        assert_eq!(
            state.get_step("after_soft").map(|s| s.status),
            Some(crate::state::StepStatus::Success)
        );
        assert!(skipped_events.contains(&"dep_on_fail".to_string()));
        assert!(skipped_events.contains(&"trans_dep".to_string()));
        assert!(skipped_events.contains(&"dep_on_precond".to_string()));
    }
}

#[cfg(unix)]
#[test]
fn parallel_honors_checks_only_skip_force_and_change_baselines() {
    use crate::checks::{BaselineConfig, ChangeKind, Check, OnChange, SizeLimit, SnapshotScope};
    use crate::snapshots::SnapshotStore;

    let temp = TempDir::new().unwrap();
    let snap_dir = TempDir::new().unwrap();
    let f1 = temp.path().join("a.txt");
    let f2 = temp.path().join("b.txt");
    let log_a = temp.path().join("a.log");
    let log_b = temp.path().join("b.log");
    fs::write(&f1, "v1").unwrap();
    fs::write(&f2, "v1").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: true
  max_parallel: 4
workflows:
  default:
    steps: [step_a, step_b, step_c]
"#,
    )
    .unwrap();

    let make_change_check = |target: &str| Check::Change {
        name: None,
        target: target.to_string(),
        kind: ChangeKind::File,
        on_change: OnChange::Proceed,
        require_step: None,
        baseline: BaselineConfig::EachRun,
        baseline_snapshot: None,
        baseline_git: None,
        size_limit: SizeLimit::default(),
        scope: SnapshotScope::Project,
    };

    let mut step_a = make_step(
        "step_a",
        &format!("echo run >> '{}'", log_a.display()),
        vec![],
    );
    step_a.execution.check = Some(make_change_check("a.txt"));

    let mut step_b = make_step(
        "step_b",
        &format!("echo run >> '{}'", log_b.display()),
        vec![],
    );
    step_b.execution.check = Some(make_change_check("b.txt"));

    let step_c = make_step("step_c", "exit 0", vec!["step_a".to_string()]);

    let mut steps = HashMap::new();
    steps.insert("step_a".to_string(), step_a);
    steps.insert("step_b".to_string(), step_b);
    steps.insert("step_c".to_string(), step_c);

    let snapshot_store = SnapshotStore::new(snap_dir.path().to_path_buf());
    let mut runner = WorkflowRunner::with_snapshot_store(&config, steps, snapshot_store);
    let ctx = InterpolationContext::new();

    let first = runner
        .run(&RunContext {
            options: &RunOptions::default(),
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();
    assert!(first.success);
    assert_eq!(fs::read_to_string(&log_a).unwrap().lines().count(), 1);
    assert_eq!(fs::read_to_string(&log_b).unwrap().lines().count(), 1);

    let second = runner
        .run(&RunContext {
            options: &RunOptions::default(),
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();
    assert!(second.success);
    assert!(
        second
            .steps
            .iter()
            .find(|s| s.name == "step_a")
            .unwrap()
            .skipped
    );
    assert!(
        second
            .steps
            .iter()
            .find(|s| s.name == "step_b")
            .unwrap()
            .skipped
    );
    assert_eq!(fs::read_to_string(&log_a).unwrap().lines().count(), 1);
    assert_eq!(fs::read_to_string(&log_b).unwrap().lines().count(), 1);

    fs::write(&f1, "v2").unwrap();
    let third = runner
        .run(&RunContext {
            options: &RunOptions::default(),
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();
    assert!(third.success);
    assert!(
        !third
            .steps
            .iter()
            .find(|s| s.name == "step_a")
            .unwrap()
            .skipped
    );
    assert!(
        third
            .steps
            .iter()
            .find(|s| s.name == "step_b")
            .unwrap()
            .skipped
    );
    assert_eq!(fs::read_to_string(&log_a).unwrap().lines().count(), 2);
    assert_eq!(fs::read_to_string(&log_b).unwrap().lines().count(), 1);

    let mut force_set = HashSet::new();
    force_set.insert("step_b".to_string());
    let forced = runner
        .run(&RunContext {
            options: &RunOptions {
                force: force_set,
                only: ["step_b".to_string()].into_iter().collect(),
                ..Default::default()
            },
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();
    assert!(forced.success);
    assert_eq!(forced.steps.len(), 1);
    assert_eq!(forced.steps[0].name, "step_b");
    assert_eq!(fs::read_to_string(&log_b).unwrap().lines().count(), 2);

    let skipped_run = runner
        .run(&RunContext {
            options: &RunOptions {
                skip: ["step_a".to_string()].into_iter().collect(),
                ..Default::default()
            },
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();
    assert!(skipped_run.success);
    assert!(skipped_run.skipped.contains(&"step_a".to_string()));
    assert!(skipped_run.skipped.contains(&"step_c".to_string()));
    assert_eq!(skipped_run.steps.len(), 1);
    assert_eq!(skipped_run.steps[0].name, "step_b");
}

#[cfg(unix)]
#[test]
fn parallel_run_with_ui_executes_concurrently_with_attributed_output_and_baselines() {
    use crate::checks::{BaselineConfig, ChangeKind, Check, OnChange, SizeLimit, SnapshotScope};
    use crate::snapshots::SnapshotStore;

    let temp = TempDir::new().unwrap();
    let snap_dir = TempDir::new().unwrap();
    let a_started = temp.path().join("a.started");
    let b_started = temp.path().join("b.started");
    fs::write(temp.path().join("a.lock"), "1").unwrap();
    fs::write(temp.path().join("b.lock"), "1").unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: true
  max_parallel: 2
workflows:
  default:
    steps: [alpha, beta]
"#,
    )
    .unwrap();

    let make_check = |target: &str| Check::Change {
        name: None,
        target: target.to_string(),
        kind: ChangeKind::File,
        on_change: OnChange::Proceed,
        require_step: None,
        baseline: BaselineConfig::EachRun,
        baseline_snapshot: None,
        baseline_git: None,
        size_limit: SizeLimit::default(),
        scope: SnapshotScope::Project,
    };

    let mut alpha = make_step("alpha", &barrier_command(&a_started, &b_started), vec![]);
    alpha.execution.check = Some(make_check("a.lock"));
    alpha.behavior.rerun_window = "0".parse().unwrap();

    let mut beta = make_step("beta", &barrier_command(&b_started, &a_started), vec![]);
    beta.execution.check = Some(make_check("b.lock"));
    beta.behavior.rerun_window = "0".parse().unwrap();

    let mut steps = HashMap::new();
    steps.insert("alpha".to_string(), alpha);
    steps.insert("beta".to_string(), beta);

    let snapshot_store = SnapshotStore::new(snap_dir.path().to_path_buf());
    let mut runner = WorkflowRunner::with_snapshot_store(&config, steps, snapshot_store);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let sat_path = snap_dir.path().join("sat.json");

    let mut ui = MockUI::new();
    let mut display = MockWorkflowDisplay::new();
    let mut cache = SatisfactionCache::empty(sat_path.clone());
    let mut events = EventBus::new();

    let first = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut cache,
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut display,
                event_bus: &mut events,
            },
            true,
            &HashMap::new(),
        )
        .unwrap();

    assert!(first.success);
    let names: Vec<&str> = first.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["alpha", "beta"]);
    assert!(display.has_message("[alpha] Running"));
    assert!(display.has_message("[beta] Running"));
    assert!(display.has_success("[alpha] Completed"));
    assert!(display.has_success("[beta] Completed"));

    let mut ui2 = MockUI::new();
    let mut display2 = MockWorkflowDisplay::new();
    let mut cache2 = SatisfactionCache::empty(sat_path);
    let mut events2 = EventBus::new();

    let second = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut cache2,
            },
            RunChannels {
                ui: &mut ui2,
                workflow_display: &mut display2,
                event_bus: &mut events2,
            },
            true,
            &HashMap::new(),
        )
        .unwrap();

    assert!(second.success);
    assert!(second.steps[0].was_check_passed());
    assert!(second.steps[1].was_check_passed());
}

#[cfg(unix)]
#[test]
fn parallel_run_with_ui_isolates_failures_preconditions_and_retries() {
    use crate::checks::{Check, PresenceKind};

    let temp = TempDir::new().unwrap();
    let retry_marker = temp.path().join("retry_once");
    let dep_marker = temp.path().join("dep.ran");
    let precond_dep_marker = temp.path().join("precond_dep.ran");
    let ok_marker = temp.path().join("ok.ran");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: true
  max_parallel: 4
workflows:
  default:
    steps: [failing, dep_fail, guarded, dep_guarded, flaky, independent]
"#,
    )
    .unwrap();

    let mut guarded = make_step("guarded", "exit 0", vec![]);
    guarded.execution.precondition = Some(Check::Presence {
        name: None,
        target: Some("missing-file".to_string()),
        kind: Some(PresenceKind::File),
        command: None,
    });

    let mut flaky = make_step(
        "flaky",
        &format!(
            "if [ -f '{m}' ]; then exit 0; else touch '{m}'; exit 1; fi",
            m = retry_marker.display()
        ),
        vec![],
    );
    flaky.execution.retry = 1;

    let mut steps = HashMap::new();
    steps.insert(
        "failing".to_string(),
        make_step("failing", "echo boom >&2; exit 1", vec![]),
    );
    steps.insert(
        "dep_fail".to_string(),
        make_step(
            "dep_fail",
            &format!("touch '{}'", dep_marker.display()),
            vec!["failing".to_string()],
        ),
    );
    steps.insert("guarded".to_string(), guarded);
    steps.insert(
        "dep_guarded".to_string(),
        make_step(
            "dep_guarded",
            &format!("touch '{}'", precond_dep_marker.display()),
            vec!["guarded".to_string()],
        ),
    );
    steps.insert("flaky".to_string(), flaky);
    steps.insert(
        "independent".to_string(),
        make_step(
            "independent",
            &format!("touch '{}'", ok_marker.display()),
            vec![],
        ),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let mut ui = MockUI::new();
    let mut display = MockWorkflowDisplay::new();
    let mut cache = SatisfactionCache::empty(temp.path().join("sat.json"));
    let mut events = EventBus::new();

    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut cache,
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut display,
                event_bus: &mut events,
            },
            true,
            &HashMap::new(),
        )
        .unwrap();

    assert!(!result.success);
    assert!(!dep_marker.exists());
    assert!(!precond_dep_marker.exists());
    assert!(ok_marker.exists());

    let flaky_res = result.steps.iter().find(|s| s.name == "flaky").unwrap();
    assert!(flaky_res.success);
    assert!(flaky_res
        .recovery_detail
        .as_deref()
        .unwrap_or("")
        .contains("attempt 2"));

    assert!(display.has_message("Blocked (dependency 'failing' failed)"));
    assert!(display.has_message("Blocked (precondition failed:"));
    assert!(display.has_message("Blocked (dependency 'guarded' not satisfied)"));
    assert!(display.has_error("[failing] Failed"));
    assert!(result.has_blocked_steps());
}

#[cfg(unix)]
#[test]
fn parallel_run_with_ui_interactive_prompts_and_recovery_coordinate_cleanly() {
    let temp = TempDir::new().unwrap();
    let retry_marker = temp.path().join("interactive_retry");
    let confirm_ran = temp.path().join("confirm.ran");
    let after_confirm_ran = temp.path().join("after_confirm.ran");
    let ok_ran = temp.path().join("ok.ran");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: true
  max_parallel: 3
workflows:
  default:
    steps: [ok_step, confirm_step, after_confirm, flaky_interactive]
"#,
    )
    .unwrap();

    let mut confirm_step = make_step(
        "confirm_step",
        &format!("touch '{}'", confirm_ran.display()),
        vec![],
    );
    confirm_step.behavior.confirm = true;

    let flaky = make_step(
        "flaky_interactive",
        &format!(
            "if [ -f '{m}' ]; then exit 0; else touch '{m}'; exit 1; fi",
            m = retry_marker.display()
        ),
        vec![],
    );

    let mut steps = HashMap::new();
    steps.insert(
        "ok_step".to_string(),
        make_step(
            "ok_step",
            &format!("sleep 0.05; touch '{}'", ok_ran.display()),
            vec![],
        ),
    );
    steps.insert("confirm_step".to_string(), confirm_step);
    steps.insert(
        "after_confirm".to_string(),
        make_step(
            "after_confirm",
            &format!("touch '{}'", after_confirm_ran.display()),
            vec!["confirm_step".to_string()],
        ),
    );
    steps.insert("flaky_interactive".to_string(), flaky);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_prompt_response("confirm_confirm_step", "no");
    ui.set_prompt_response("recovery_flaky_interactive", "retry");

    let mut display = MockWorkflowDisplay::new();
    let mut cache = SatisfactionCache::empty(temp.path().join("sat.json"));
    let mut events = EventBus::new();

    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut cache,
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut display,
                event_bus: &mut events,
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert!(ok_ran.exists());
    assert!(!confirm_ran.exists());
    assert!(!after_confirm_ran.exists());
    let flaky_res = result
        .steps
        .iter()
        .find(|s| s.name == "flaky_interactive")
        .unwrap();
    assert!(flaky_res.success);
}

#[cfg(unix)]
#[test]
fn parallel_run_with_ui_interactive_abort_stops_workflow() {
    let temp = TempDir::new().unwrap();
    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: true
  max_parallel: 2
workflows:
  default:
    steps: [bad, dependent]
"#,
    )
    .unwrap();

    let mut steps = HashMap::new();
    steps.insert("bad".to_string(), make_step("bad", "exit 1", vec![]));
    steps.insert(
        "dependent".to_string(),
        make_step("dependent", "exit 0", vec!["bad".to_string()]),
    );

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_prompt_response("recovery_bad", "abort");

    let mut display = MockWorkflowDisplay::new();
    let mut cache = SatisfactionCache::empty(temp.path().join("sat.json"));
    let mut events = EventBus::new();

    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut cache,
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut display,
                event_bus: &mut events,
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(!result.success);
    assert!(result.aborted);
    assert_eq!(result.steps.len(), 1);
    assert_eq!(result.steps[0].name, "bad");
}

#[cfg(unix)]
#[test]
fn parallel_serializes_steps_with_run_lock() {
    let temp = TempDir::new().unwrap();
    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: true
  max_parallel: 2
workflows:
  default:
    steps: [locked_a, locked_b]
"#,
    )
    .unwrap();

    let mut locked_a = make_step("locked_a", "sleep 0.05", vec![]);
    locked_a.behavior.run_lock = true;
    let mut locked_b = make_step("locked_b", "sleep 0.05", vec![]);
    locked_b.behavior.run_lock = true;

    let mut steps = HashMap::new();
    steps.insert("locked_a".to_string(), locked_a);
    steps.insert("locked_b".to_string(), locked_b);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();

    let result = runner
        .run(&RunContext {
            options: &options,
            interpolation: &ctx,
            project_root: temp.path(),
            base_env: &HashMap::new(),
            process_env: &HashMap::new(),
        })
        .unwrap();

    assert!(result.success);
    assert_eq!(result.steps.len(), 2);
}

#[cfg(unix)]
#[test]
fn parallel_run_with_ui_serializes_steps_with_run_lock() {
    let temp = TempDir::new().unwrap();
    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: true
  max_parallel: 2
workflows:
  default:
    steps: [locked_a, locked_b]
"#,
    )
    .unwrap();

    let mut locked_a = make_step("locked_a", "sleep 0.05", vec![]);
    locked_a.behavior.run_lock = true;
    let mut locked_b = make_step("locked_b", "sleep 0.05", vec![]);
    locked_b.behavior.run_lock = true;

    let mut steps = HashMap::new();
    steps.insert("locked_a".to_string(), locked_a);
    steps.insert("locked_b".to_string(), locked_b);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let mut ui = MockUI::new();
    let mut display = MockWorkflowDisplay::new();
    let mut cache = SatisfactionCache::empty(temp.path().join("sat.json"));
    let mut events = EventBus::new();

    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut cache,
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut display,
                event_bus: &mut events,
            },
            true,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert_eq!(result.steps.len(), 2);
}

#[cfg(unix)]
#[test]
fn parallel_run_with_ui_defers_interactive_output_prompts_and_propagates_context() {
    use crate::config::schema::{PromptConfig, PromptType as ConfigPromptType};

    let temp = TempDir::new().unwrap();
    let out_file = temp.path().join("prompted.txt");
    let dep_file = temp.path().join("dep.txt");

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: true
  max_parallel: 3
workflows:
  default:
    steps: [background, ask_step, consumer]
"#,
    )
    .unwrap();

    let mut ask_step = make_step(
        "ask_step",
        &format!("printf '%s' '${{target_env}}' > '{}'", out_file.display()),
        vec![],
    );
    ask_step.output.prompts.push(PromptConfig {
        key: "target_env".to_string(),
        question: "Target environment?".to_string(),
        prompt_type: ConfigPromptType::Input,
        options: vec![],
        default: None,
    });

    let consumer = make_step(
        "consumer",
        &format!("printf '%s' '${{target_env}}' > '{}'", dep_file.display()),
        vec!["ask_step".to_string()],
    );

    let mut steps = HashMap::new();
    steps.insert(
        "background".to_string(),
        make_step("background", "sleep 0.05", vec![]),
    );
    steps.insert("ask_step".to_string(), ask_step);
    steps.insert("consumer".to_string(), consumer);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_prompt_response("target_env", "staging");

    let mut display = MockWorkflowDisplay::new();
    let mut cache = SatisfactionCache::empty(temp.path().join("sat.json"));
    let mut events = EventBus::new();

    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut cache,
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut display,
                event_bus: &mut events,
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(result.success);
    assert_eq!(fs::read_to_string(&out_file).unwrap(), "staging");
    assert_eq!(fs::read_to_string(&dep_file).unwrap(), "staging");
    assert!(display.has_message("ask_step"));
}

#[cfg(unix)]
#[test]
fn parallel_run_with_ui_stops_retries_on_fatal_run_locked() {
    use crate::runner::RunLockGuard;

    let temp = TempDir::new().unwrap();
    let retry_log = temp.path().join("retry.log");
    let _external_lock = RunLockGuard::acquire(temp.path(), "other", "holder", None).unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
settings:
  parallel: true
  max_parallel: 2
workflows:
  default:
    steps: [locked_step, retrying_sibling]
"#,
    )
    .unwrap();

    let mut locked_step = make_step("locked_step", "exit 0", vec![]);
    locked_step.behavior.run_lock = true;

    let mut retrying = make_step(
        "retrying_sibling",
        &format!(
            "echo attempt >> '{}'; sleep 0.08; exit 1",
            retry_log.display()
        ),
        vec![],
    );
    retrying.execution.retry = 3;

    let mut steps = HashMap::new();
    steps.insert("locked_step".to_string(), locked_step);
    steps.insert("retrying_sibling".to_string(), retrying);

    let mut runner = WorkflowRunner::new(&config, steps);
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.fail_prompt("recovery_retrying_sibling");

    let mut display = MockWorkflowDisplay::new();
    let mut cache = SatisfactionCache::empty(temp.path().join("sat.json"));
    let mut events = EventBus::new();

    let result = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: temp.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut cache,
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut display,
                event_bus: &mut events,
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(!result.success);
    assert!(result.has_blocked_steps());
    let locked_report = result
        .step_reports
        .iter()
        .find(|r| r.name == "locked_step")
        .unwrap();
    assert_eq!(
        locked_report.block_reason,
        Some(crate::runner::json_report::BlockReasonKind::RunLocked)
    );
    let attempts = fs::read_to_string(&retry_log)
        .map(|s| s.lines().count())
        .unwrap_or(0);
    assert!(
        attempts <= 1,
        "expected no retries after fatal RunLocked, observed {attempts} attempts"
    );
}

#[cfg(unix)]
#[test]
fn mid_run_edit_records_starting_change_check_hash_across_all_runners() {
    use crate::checks::change::hash_target;
    use crate::checks::{BaselineConfig, ChangeKind, Check, OnChange, SizeLimit, SnapshotScope};
    use crate::snapshots::{SnapshotKey, SnapshotStore};

    for (use_ui, parallel) in [(false, false), (false, true), (true, false), (true, true)] {
        let project_dir = TempDir::new().unwrap();
        let snap_dir = TempDir::new().unwrap();
        let tracked = project_dir.path().join("tracked.txt");
        let run_log = project_dir.path().join("runs.log");
        let edit_flag = project_dir.path().join("do_edit");

        fs::write(&tracked, "v1").unwrap();
        let hash_v1 = hash_target("tracked.txt", &ChangeKind::File, project_dir.path()).unwrap();
        fs::write(&edit_flag, "1").unwrap();

        let mut config: BivvyConfig = serde_yaml::from_str(
            r#"
                workflows:
                  default:
                    steps: [test]
            "#,
        )
        .unwrap();
        config.settings.execution.parallel = parallel;

        let check = Check::Change {
            name: None,
            target: "tracked.txt".to_string(),
            kind: ChangeKind::File,
            on_change: OnChange::Proceed,
            require_step: None,
            baseline: BaselineConfig::EachRun,
            baseline_snapshot: None,
            baseline_git: None,
            size_limit: SizeLimit::default(),
            scope: SnapshotScope::Project,
        };

        let command = format!(
            "echo ran >> '{}' && if [ -f '{}' ]; then rm '{}' && printf 'v2' > '{}'; fi",
            run_log.display(),
            edit_flag.display(),
            edit_flag.display(),
            tracked.display()
        );
        let mut step = make_step("test", &command, vec![]);
        step.execution.check = Some(check.clone());

        let mut steps = HashMap::new();
        steps.insert("test".to_string(), step);

        let snapshot_store = SnapshotStore::new(snap_dir.path().to_path_buf());
        let mut runner = WorkflowRunner::with_snapshot_store(&config, steps, snapshot_store);
        let options = RunOptions::default();
        let ctx = InterpolationContext::new();
        let sat_path = snap_dir.path().join("satisfaction.json");

        let run_once = |runner: &mut WorkflowRunner<'_>| {
            let run_ctx = RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: project_dir.path(),
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            };
            if use_ui {
                let mut ui = MockUI::new();
                let mut display = MockWorkflowDisplay::new();
                let mut cache = SatisfactionCache::load(sat_path.clone());
                let mut events = EventBus::new();
                let res = runner
                    .run_with_ui(
                        &run_ctx,
                        RunInputs {
                            gap_checker: None,
                            state: None,
                            satisfaction_cache: &mut cache,
                        },
                        RunChannels {
                            ui: &mut ui,
                            workflow_display: &mut display,
                            event_bus: &mut events,
                        },
                        true,
                        &HashMap::new(),
                    )
                    .unwrap();
                cache.flush().unwrap();
                res
            } else {
                runner.run(&run_ctx).unwrap()
            }
        };

        let first = run_once(&mut runner);
        assert!(first.success);
        assert!(first.steps[0].actually_executed());
        assert_eq!(fs::read_to_string(&tracked).unwrap(), "v2");

        let hash_v2 = hash_target("tracked.txt", &ChangeKind::File, project_dir.path()).unwrap();
        assert_ne!(hash_v1, hash_v2);

        let key = SnapshotKey::project("test", check.config_hash());
        let stored_after_first = runner.snapshot_store_mut().get_baseline(&key, "_last_run");
        assert_eq!(
            stored_after_first.as_deref(),
            Some(hash_v1.as_str()),
            "mode (ui={use_ui}, parallel={parallel}): baseline must record starting hash v1, not post-run v2"
        );

        let second = run_once(&mut runner);
        assert!(second.success);
        assert!(
            second.steps[0].actually_executed(),
            "mode (ui={use_ui}, parallel={parallel}): edited file v2 must not count as passed"
        );
        assert_eq!(fs::read_to_string(&run_log).unwrap().lines().count(), 2);

        let stored_after_second = runner.snapshot_store_mut().get_baseline(&key, "_last_run");
        assert_eq!(
            stored_after_second.as_deref(),
            Some(hash_v2.as_str()),
            "mode (ui={use_ui}, parallel={parallel}): unchanged run on v2 must record v2"
        );

        let third = run_once(&mut runner);
        assert!(third.success);
        assert!(
            !third.steps[0].actually_executed(),
            "mode (ui={use_ui}, parallel={parallel}): unchanged run on v2 must skip on next run"
        );
        assert_eq!(fs::read_to_string(&run_log).unwrap().lines().count(), 2);
    }
}

#[cfg(unix)]
#[test]
fn mid_run_edit_reverted_to_starting_state_skips_and_first_run_freezes_starting_hash() {
    use crate::checks::change::hash_target;
    use crate::checks::{BaselineConfig, ChangeKind, Check, OnChange, SizeLimit, SnapshotScope};
    use crate::snapshots::{SnapshotKey, SnapshotStore};

    let project_dir = TempDir::new().unwrap();
    let snap_dir = TempDir::new().unwrap();
    let tracked = project_dir.path().join("tracked.txt");
    let first_run_file = project_dir.path().join("first_run.txt");
    let retry_file = project_dir.path().join("retry_target.txt");
    let retry_attempt = project_dir.path().join("retry_attempt");

    fs::write(&tracked, "start-v1").unwrap();
    fs::write(&first_run_file, "first-v1").unwrap();
    fs::write(&retry_file, "retry-v1").unwrap();

    let hash_start = hash_target("tracked.txt", &ChangeKind::File, project_dir.path()).unwrap();
    let hash_first_v1 =
        hash_target("first_run.txt", &ChangeKind::File, project_dir.path()).unwrap();

    let config: BivvyConfig = serde_yaml::from_str(
        r#"
            workflows:
              revert_wf:
                steps: [revert_step]
              first_wf:
                steps: [first_step]
              retry_wf:
                steps: [retry_step]
              fail_wf:
                steps: [fail_step]
        "#,
    )
    .unwrap();

    let revert_check = Check::Change {
        name: None,
        target: "tracked.txt".to_string(),
        kind: ChangeKind::File,
        on_change: OnChange::Proceed,
        require_step: None,
        baseline: BaselineConfig::EachRun,
        baseline_snapshot: None,
        baseline_git: None,
        size_limit: SizeLimit::default(),
        scope: SnapshotScope::Project,
    };
    let mut revert_step = make_step(
        "revert_step",
        &format!("printf 'edited-v2' > '{}'", tracked.display()),
        vec![],
    );
    revert_step.execution.check = Some(revert_check.clone());
    revert_step.behavior.rerun_window = "0".parse().unwrap();

    let first_check = Check::Change {
        name: None,
        target: "first_run.txt".to_string(),
        kind: ChangeKind::File,
        on_change: OnChange::Proceed,
        require_step: None,
        baseline: BaselineConfig::FirstRun,
        baseline_snapshot: None,
        baseline_git: None,
        size_limit: SizeLimit::default(),
        scope: SnapshotScope::Project,
    };
    let mut first_step = make_step(
        "first_step",
        &format!("printf 'first-v2' > '{}'", first_run_file.display()),
        vec![],
    );
    first_step.execution.check = Some(first_check.clone());
    first_step.behavior.rerun_window = "0".parse().unwrap();

    let retry_check = Check::Change {
        name: None,
        target: "retry_target.txt".to_string(),
        kind: ChangeKind::File,
        on_change: OnChange::Proceed,
        require_step: None,
        baseline: BaselineConfig::EachRun,
        baseline_snapshot: None,
        baseline_git: None,
        size_limit: SizeLimit::default(),
        scope: SnapshotScope::Project,
    };
    let retry_cmd = format!(
        "if [ ! -f '{}' ]; then touch '{}' && printf 'retry-v2' > '{}' && exit 1; fi",
        retry_attempt.display(),
        retry_attempt.display(),
        retry_file.display()
    );
    let mut retry_step = make_step("retry_step", &retry_cmd, vec![]);
    retry_step.execution.check = Some(retry_check.clone());
    retry_step.execution.retry = 1;
    retry_step.behavior.rerun_window = "0".parse().unwrap();

    let fail_check = Check::Change {
        name: None,
        target: "tracked.txt".to_string(),
        kind: ChangeKind::File,
        on_change: OnChange::Proceed,
        require_step: None,
        baseline: BaselineConfig::EachRun,
        baseline_snapshot: None,
        baseline_git: None,
        size_limit: SizeLimit::default(),
        scope: SnapshotScope::Project,
    };
    let mut fail_step = make_step("fail_step", "exit 1", vec![]);
    fail_step.execution.check = Some(fail_check.clone());
    fail_step.behavior.rerun_window = "0".parse().unwrap();

    let mut steps = HashMap::new();
    steps.insert("revert_step".to_string(), revert_step);
    steps.insert("first_step".to_string(), first_step);
    steps.insert("retry_step".to_string(), retry_step);
    steps.insert("fail_step".to_string(), fail_step);

    let snapshot_store = SnapshotStore::new(snap_dir.path().to_path_buf());
    let mut runner = WorkflowRunner::with_snapshot_store(&config, steps, snapshot_store);
    let ctx = InterpolationContext::new();
    let sat_path = snap_dir.path().join("satisfaction.json");

    let run_wf = |runner: &mut WorkflowRunner<'_>, wf: &str| {
        let options = RunOptions {
            workflow: Some(wf.to_string()),
            ..RunOptions::default()
        };
        let mut ui = MockUI::new();
        let mut display = MockWorkflowDisplay::new();
        let mut cache = SatisfactionCache::empty(sat_path.clone());
        let mut events = EventBus::new();
        runner
            .run_with_ui(
                &RunContext {
                    options: &options,
                    interpolation: &ctx,
                    project_root: project_dir.path(),
                    base_env: &HashMap::new(),
                    process_env: &HashMap::new(),
                },
                RunInputs {
                    gap_checker: None,
                    state: None,
                    satisfaction_cache: &mut cache,
                },
                RunChannels {
                    ui: &mut ui,
                    workflow_display: &mut display,
                    event_bus: &mut events,
                },
                true,
                &HashMap::new(),
            )
            .unwrap()
    };

    let revert_first = run_wf(&mut runner, "revert_wf");
    assert!(revert_first.success);
    assert!(revert_first.steps[0].actually_executed());
    assert_eq!(fs::read_to_string(&tracked).unwrap(), "edited-v2");
    assert_eq!(
        runner
            .snapshot_store_mut()
            .get_baseline(
                &SnapshotKey::project("revert_step", revert_check.config_hash()),
                "_last_run",
            )
            .as_deref(),
        Some(hash_start.as_str())
    );

    fs::write(&tracked, "start-v1").unwrap();
    let revert_second = run_wf(&mut runner, "revert_wf");
    assert!(revert_second.success);
    assert!(
        revert_second.steps[0].was_check_passed(),
        "reverting back to starting contents must count as passed"
    );

    let first_run_res = run_wf(&mut runner, "first_wf");
    assert!(first_run_res.success);
    assert!(first_run_res.steps[0].actually_executed());
    assert_eq!(
        runner
            .snapshot_store_mut()
            .get_baseline(
                &SnapshotKey::project("first_step", first_check.config_hash()),
                "_first_run",
            )
            .as_deref(),
        Some(hash_first_v1.as_str())
    );
    let first_run_again = run_wf(&mut runner, "first_wf");
    assert!(first_run_again.success);
    assert!(first_run_again.steps[0].actually_executed());
    assert_eq!(
        runner
            .snapshot_store_mut()
            .get_baseline(
                &SnapshotKey::project("first_step", first_check.config_hash()),
                "_first_run",
            )
            .as_deref(),
        Some(hash_first_v1.as_str())
    );

    let retry_res = run_wf(&mut runner, "retry_wf");
    assert!(retry_res.success);
    assert_eq!(retry_res.steps[0].attempts, 2);
    let hash_retry_v2 =
        hash_target("retry_target.txt", &ChangeKind::File, project_dir.path()).unwrap();
    assert_eq!(
        runner
            .snapshot_store_mut()
            .get_baseline(
                &SnapshotKey::project("retry_step", retry_check.config_hash()),
                "_last_run",
            )
            .as_deref(),
        Some(hash_retry_v2.as_str())
    );
    let retry_rerun = run_wf(&mut runner, "retry_wf");
    assert!(retry_rerun.success);
    assert!(retry_rerun.steps[0].was_check_passed());

    let fail_res = run_wf(&mut runner, "fail_wf");
    assert!(!fail_res.success);
    assert!(runner
        .snapshot_store_mut()
        .get_baseline(
            &SnapshotKey::project("fail_step", fail_check.config_hash()),
            "_last_run",
        )
        .is_none());
}

#[test]
fn hard_requires_passed_cannot_be_bypassed_by_interactive_skip_or_recovery_skip() {
    use crate::config::{
        RequiresPassedConfig, StateMode, StepConfig, WorkflowConfig, WorkflowStepEntry,
    };
    use crate::runner::json_report::{BlockReasonKind, StepRunDecision};
    use crate::state::git_tree::test_support::init_sample_repo;

    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_sample_repo(&repo);

    let test_marker = temp.path().join("test-ran.txt");
    let results_path = temp.path().join("results.json");

    let mut decline_cfg = BivvyConfig::default();
    decline_cfg.settings.state.mode = StateMode::Tree;
    let mut lint_decline = StepConfig::default();
    lint_decline.execution.command = Some("true".to_string());
    lint_decline.behavior.auto_run = Some(false);
    let mut test_cfg = StepConfig::default();
    test_cfg.execution.command = Some(format!("printf x > '{}'", test_marker.display()));
    test_cfg.depends_on = vec!["lint".to_string()];
    test_cfg.requires_passed = Some(RequiresPassedConfig::Steps(vec!["lint".to_string()]));
    decline_cfg
        .steps
        .insert("lint".to_string(), lint_decline.clone());
    decline_cfg
        .steps
        .insert("test".to_string(), test_cfg.clone());
    decline_cfg.workflows.insert(
        "default".to_string(),
        WorkflowConfig {
            steps: vec![
                WorkflowStepEntry::step("lint"),
                WorkflowStepEntry::step("test"),
            ],
            ..Default::default()
        },
    );

    let mut steps = HashMap::new();
    steps.insert(
        "lint".to_string(),
        ResolvedStep::from_config("lint", &lint_decline, None),
    );
    steps.insert(
        "test".to_string(),
        ResolvedStep::from_config("test", &test_cfg, None),
    );

    let mut runner = WorkflowRunner::new(&decline_cfg, steps)
        .with_tree_result_store(TreeResultStore::load(results_path.clone()));
    let options = RunOptions::default();
    let ctx = InterpolationContext::new();
    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_prompt_response("autorun_lint", "no");
    let mut display = MockWorkflowDisplay::new();
    let mut cache = SatisfactionCache::empty(temp.path().join("sat1.json"));
    let mut events = EventBus::new();

    let res = runner
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: &repo,
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut cache,
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut display,
                event_bus: &mut events,
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(!res.success);
    assert!(res.has_blocked_steps);
    assert!(!test_marker.exists());
    let test_report = res.step_reports.iter().find(|r| r.name == "test").unwrap();
    assert_eq!(test_report.decision, StepRunDecision::Blocked);
    assert_eq!(
        test_report.block_reason,
        Some(BlockReasonKind::RequiredStepsNotPassed)
    );

    let mut recovery_cfg = decline_cfg.clone();
    let mut lint_fail = StepConfig::default();
    lint_fail.execution.command = Some("exit 1".to_string());
    let mut test_only_rp = test_cfg.clone();
    test_only_rp.depends_on.clear();
    recovery_cfg
        .steps
        .insert("lint".to_string(), lint_fail.clone());
    recovery_cfg
        .steps
        .insert("test".to_string(), test_only_rp.clone());

    let mut recovery_steps = HashMap::new();
    recovery_steps.insert(
        "lint".to_string(),
        ResolvedStep::from_config("lint", &lint_fail, None),
    );
    recovery_steps.insert(
        "test".to_string(),
        ResolvedStep::from_config("test", &test_only_rp, None),
    );

    let mut runner_rec = WorkflowRunner::new(&recovery_cfg, recovery_steps)
        .with_tree_result_store(TreeResultStore::load(results_path));
    let mut ui_rec = MockUI::new();
    ui_rec.set_interactive(true);
    ui_rec.set_default_prompt_response("skip");
    let mut display_rec = MockWorkflowDisplay::new();
    let mut cache_rec = SatisfactionCache::empty(temp.path().join("sat2.json"));
    let mut events_rec = EventBus::new();

    let res_rec = runner_rec
        .run_with_ui(
            &RunContext {
                options: &options,
                interpolation: &ctx,
                project_root: &repo,
                base_env: &HashMap::new(),
                process_env: &HashMap::new(),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut cache_rec,
            },
            RunChannels {
                ui: &mut ui_rec,
                workflow_display: &mut display_rec,
                event_bus: &mut events_rec,
            },
            false,
            &HashMap::new(),
        )
        .unwrap();

    assert!(!res_rec.success);
    assert!(res_rec.has_blocked_steps);
    assert!(!test_marker.exists());
    let test_rec_report = res_rec
        .step_reports
        .iter()
        .find(|r| r.name == "test")
        .unwrap();
    assert_eq!(test_rec_report.decision, StepRunDecision::Blocked);
    assert_eq!(
        test_rec_report.block_reason,
        Some(BlockReasonKind::RequiredStepsNotPassed)
    );
}

#[test]
fn record_and_persist_step_result_covers_statuses_history_dry_run_and_missing_project_id() {
    let temp = TempDir::new().unwrap();
    let project_id = ProjectId::from_path(temp.path()).unwrap();
    let mut state = StateStore::new(&project_id);

    let dry_res = StepResult::success("dry-step", Duration::from_millis(12), None, None);
    record_and_persist_step_result(Some(&mut state), Some(&project_id), &dry_res, true);
    assert!(state.get_step("dry-step").is_none());
    assert!(!StateStore::state_file(&project_id).exists());

    let skip_res = StepResult::skipped("unexecuted-skip", crate::checks::CheckResult::passed("ok"));
    record_and_persist_step_result(Some(&mut state), Some(&project_id), &skip_res, false);
    assert!(state.get_step("unexecuted-skip").is_none());
    assert!(!StateStore::state_file(&project_id).exists());

    let in_mem_only = StepResult::success("mem-only", Duration::from_millis(25), None, None);
    record_and_persist_step_result(Some(&mut state), None, &in_mem_only, false);
    assert_eq!(
        state.get_step("mem-only").unwrap().status,
        crate::state::StepStatus::Success
    );
    assert!(!StateStore::state_file(&project_id).exists());

    let ok_res = StepResult::success("ok-step", Duration::from_millis(40), None, None);
    record_and_persist_step_result(Some(&mut state), Some(&project_id), &ok_res, false);

    let fail_res = StepResult::failure(
        "fail-step",
        Duration::from_millis(15),
        "boom".to_string(),
        None,
    );
    record_and_persist_step_result(Some(&mut state), Some(&project_id), &fail_res, false);

    let cancel_res = StepResult::cancelled("cancel-step", Duration::from_millis(5), None, None);
    record_and_persist_step_result(Some(&mut state), Some(&project_id), &cancel_res, false);

    let sat_fresh = StepResult::check_passed("sat-fresh", crate::checks::CheckResult::passed("ok"));
    record_and_persist_step_result(Some(&mut state), Some(&project_id), &sat_fresh, false);

    let past = chrono::Utc::now() - chrono::Duration::hours(2);
    state.update_step(
        "sat-history",
        crate::state::StepState {
            last_run: Some(past),
            status: crate::state::StepStatus::Success,
            duration_ms: Some(99),
            error: None,
            watches_hash: None,
        },
    );
    let sat_history =
        StepResult::check_passed("sat-history", crate::checks::CheckResult::passed("ok"))
            .with_satisfied_from_history(true);
    record_and_persist_step_result(Some(&mut state), Some(&project_id), &sat_history, false);

    let (disk, _) = StateStore::load(&project_id).unwrap();
    assert_eq!(
        disk.get_step("ok-step").unwrap().status,
        crate::state::StepStatus::Success
    );
    assert_eq!(disk.get_step("ok-step").unwrap().duration_ms, Some(40));
    assert_eq!(
        disk.get_step("fail-step").unwrap().status,
        crate::state::StepStatus::Failed
    );
    assert_eq!(
        disk.get_step("fail-step").unwrap().error.as_deref(),
        Some("boom")
    );
    assert_eq!(
        disk.get_step("cancel-step").unwrap().status,
        crate::state::StepStatus::Cancelled
    );
    assert_eq!(
        disk.get_step("sat-fresh").unwrap().status,
        crate::state::StepStatus::Success
    );
    assert_eq!(disk.get_step("sat-fresh").unwrap().duration_ms, None);
    let hist = disk.get_step("sat-history").unwrap();
    assert_eq!(hist.status, crate::state::StepStatus::Success);
    assert_eq!(hist.last_run, Some(past));
    assert_eq!(hist.duration_ms, Some(99));
    assert!(disk.latest_activity().unwrap() > past);
}

#[test]
fn run_with_progress_persists_satisfied_and_executed_steps_sequential_and_parallel() {
    for parallel in [false, true] {
        let temp = TempDir::new().unwrap();
        fs::write(temp.path().join("marker.txt"), "done").unwrap();

        let yaml = format!(
            r#"
settings:
  parallel: {parallel}
  max_parallel: 2
workflows:
  default:
    steps: [sat-step, run-step]
"#
        );
        let config: BivvyConfig = serde_yaml::from_str(&yaml).unwrap();

        let mut steps = HashMap::new();
        steps.insert(
            "sat-step".to_string(),
            make_step_with_check(
                "sat-step",
                "rustc --version",
                Some(crate::checks::Check::Presence {
                    name: None,
                    target: Some("marker.txt".to_string()),
                    kind: Some(crate::checks::PresenceKind::File),
                    command: None,
                }),
            ),
        );
        steps.insert(
            "run-step".to_string(),
            make_step("run-step", "rustc --version", vec![]),
        );

        let project_id = ProjectId::from_path(temp.path()).unwrap();
        let mut state = StateStore::new(&project_id);
        let mut runner =
            WorkflowRunner::new(&config, steps).with_state_project_id(project_id.clone());
        let options = RunOptions::default();
        let ctx = InterpolationContext::new();

        let result = runner
            .run_with_progress(
                &RunContext {
                    options: &options,
                    interpolation: &ctx,
                    project_root: temp.path(),
                    base_env: &HashMap::new(),
                    process_env: &HashMap::new(),
                },
                None,
                Some(&mut state),
                |_| {},
            )
            .unwrap();
        assert!(result.success);

        let (disk, _) = StateStore::load(&project_id).unwrap();
        assert_eq!(
            disk.get_step("sat-step").unwrap().status,
            crate::state::StepStatus::Success
        );
        assert_eq!(
            disk.get_step("run-step").unwrap().status,
            crate::state::StepStatus::Success
        );
        assert!(disk.latest_activity().is_some());
    }
}
