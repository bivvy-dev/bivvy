use super::*;

use std::collections::HashMap;
use std::fs;

use tempfile::TempDir;

use crate::checks::evaluator::capture_run_baselines;
use crate::config::interpolation::InterpolationContext;
use crate::config::BivvyConfig;
use crate::runner::{RunContext, RunOptions, WorkflowResult, WorkflowRunner};
use crate::snapshots::SnapshotStore;
use crate::state::StepResultStore;
use crate::steps::ResolvedStep;

struct LibraryProject {
    temp: TempDir,
    config: BivvyConfig,
}

impl LibraryProject {
    fn new(parallel: bool, step: &str) -> Self {
        let temp = TempDir::new().unwrap();
        for folder in ["project", "home"] {
            fs::create_dir(temp.path().join(folder)).unwrap();
        }
        fs::write(temp.path().join("project/input.txt"), "first").unwrap();
        let config = format!(
            "settings: {{parallel: {parallel}}}\nsteps:\n  work:\n    command: git --version\n    after: [\"printf 'run\\\\n' >> '{}'\"]\n    input_files: [input.txt]\n    {step}\nworkflows:\n  default:\n    steps: [work]\n",
            temp.path().join("count").display()
        );
        Self {
            temp,
            config: serde_yaml::from_str(&config).unwrap(),
        }
    }

    fn run(&self) -> WorkflowResult {
        self.run_with(&RunOptions::default())
    }

    fn run_with(&self, options: &RunOptions) -> WorkflowResult {
        let steps = self
            .config
            .steps
            .iter()
            .map(|(name, step)| (name.clone(), ResolvedStep::from_config(name, step, None)))
            .collect();
        let store = StepResultStore::load(self.temp.path().join("home/step-results.json"));
        WorkflowRunner::new(&self.config, steps)
            .with_step_results(store)
            .run(&RunContext {
                options,
                interpolation: &InterpolationContext::new(),
                project_root: &self.temp.path().join("project"),
                base_env: &HashMap::new(),
                process_env: &std::env::vars().collect(),
            })
            .unwrap()
    }

    fn count(&self) -> usize {
        fs::read_to_string(self.temp.path().join("count"))
            .map(|runs| runs.lines().count())
            .unwrap_or(0)
    }
}

#[test]
fn library_runners_reuse_a_recorded_pass_until_an_input_changes() {
    for parallel in [false, true] {
        let project = LibraryProject::new(parallel, "");

        assert!(project.run().success, "parallel={parallel}");
        let reused = project.run();
        assert!(reused.success, "parallel={parallel}");
        assert!(reused.steps[0].skipped, "parallel={parallel}");
        assert_eq!(
            reused.steps[0].check_result.as_ref().unwrap().description,
            "passed seconds ago with the same inputs"
        );
        assert_eq!(project.count(), 1, "parallel={parallel}");

        fs::write(project.temp.path().join("project/input.txt"), "second").unwrap();
        project.run();
        assert_eq!(project.count(), 2, "parallel={parallel}");

        let fresh = project.run_with(&RunOptions {
            fresh: true,
            ..Default::default()
        });
        assert!(fresh.success, "parallel={parallel}");
        assert_eq!(project.count(), 3, "parallel={parallel}");
        assert!(project.run().steps[0].skipped, "parallel={parallel}");
        assert_eq!(project.count(), 3, "parallel={parallel}");
    }
}

#[test]
fn library_runners_use_satisfied_when_before_the_check() {
    for parallel in [false, true] {
        let satisfied = LibraryProject::new(
            parallel,
            "satisfied_when: [{type: presence, target: input.txt, kind: file}]",
        );
        satisfied.run();
        assert_eq!(satisfied.count(), 0, "parallel={parallel}");

        let unsatisfied = LibraryProject::new(
            parallel,
            "check: {type: presence, target: input.txt, kind: file}\n    satisfied_when: [{type: presence, target: absent.txt, kind: file}]",
        );
        unsatisfied.run();
        unsatisfied.run();
        assert_eq!(unsatisfied.count(), 2, "parallel={parallel}");
    }
}

#[test]
fn library_runners_compare_the_project_folder_with_the_last_run() {
    for parallel in [false, true] {
        let change = "{type: change, target: ., name: inputs}";
        for conditions in [
            format!("check: {change}"),
            format!("satisfied_when: [{change}]"),
            format!("check: {change}\n    satisfied_when: [{{ref: inputs}}]"),
        ] {
            let project = LibraryProject::new(parallel, &conditions);
            let context = format!("parallel={parallel} {conditions}");
            let input = project.temp.path().join("project/input.txt");

            for (content, expected_runs) in [("first", 1), ("second", 2), ("first", 3)] {
                fs::write(&input, content).unwrap();
                assert!(project.run().success, "{context}");
                let satisfied = project.run();
                assert!(satisfied.steps[0].skipped, "{context}");
                assert!(!satisfied.steps[0].satisfied_from_history(), "{context}");
                assert_eq!(project.count(), expected_runs, "{context}");
            }
        }
    }
}

#[test]
fn library_runners_compare_the_project_folder_in_a_precondition() {
    for parallel in [false, true] {
        let mut project = LibraryProject::new(parallel, "force: true");
        assert!(project.run().success, "parallel={parallel}");
        let step = project.config.steps.get_mut("work").unwrap();
        step.execution.precondition =
            Some(serde_yaml::from_str("{type: change, target: .}").unwrap());

        assert!(project.run().success, "parallel={parallel}");
        assert_eq!(project.count(), 2, "parallel={parallel}");

        fs::write(project.temp.path().join("project/input.txt"), "second").unwrap();
        assert!(!project.run().success, "parallel={parallel}");
        assert_eq!(project.count(), 2, "parallel={parallel}");
    }
}

struct RequiringProject {
    temp: TempDir,
    config: BivvyConfig,
}

impl RequiringProject {
    /// Create a project from `config`, in which FOLDER is a folder outside the project.
    fn new(parallel: bool, mode: &str, config: &str) -> Self {
        let temp = TempDir::new().unwrap();
        fs::create_dir(temp.path().join("project")).unwrap();
        let config = format!(
            "settings: {{parallel: {parallel}, state: {{mode: {mode}}}}}\n{}",
            config.replace("FOLDER", temp.path().to_str().unwrap())
        );
        Self {
            temp,
            config: serde_yaml::from_str(&config).unwrap(),
        }
    }

    fn run(&self, options: RunOptions) -> WorkflowResult {
        self.run_without("", options)
    }

    fn run_without(&self, unresolved: &str, options: RunOptions) -> WorkflowResult {
        let steps = self
            .config
            .steps
            .iter()
            .filter(|(name, _)| *name != unresolved)
            .map(|(name, step)| (name.clone(), ResolvedStep::from_config(name, step, None)))
            .collect();
        let store = StepResultStore::load(self.temp.path().join("step-results.json"));
        WorkflowRunner::new(&self.config, steps)
            .with_step_results(store)
            .run(&RunContext {
                options: &options,
                interpolation: &InterpolationContext::new(),
                project_root: &self.temp.path().join("project"),
                base_env: &HashMap::new(),
                process_env: &std::env::vars().collect(),
            })
            .unwrap()
    }

    fn runs(&self, step: &str) -> usize {
        fs::read_to_string(self.temp.path().join(step))
            .map(|runs| runs.lines().count())
            .unwrap_or(0)
    }
}

const RUNNERS_AND_MODES: [(bool, &str); 4] = [
    (false, "folder"),
    (true, "folder"),
    (false, "tree"),
    (true, "tree"),
];

#[test]
fn library_runners_enforce_requires_passed_even_when_forced() {
    for (parallel, mode) in RUNNERS_AND_MODES {
        let project = RequiringProject::new(
            parallel,
            mode,
            r#"
steps:
  lint:
    command: "printf 'run\n' >> 'FOLDER/linted'"
    reuse_recorded_result: false
  test:
    command: "printf 'run\n' >> 'FOLDER/tested'"
    requires_passed: [lint]
workflows:
  default:
    steps: [test, lint]
"#,
        );
        let context = format!("parallel={parallel} mode={mode}");

        let blocked = project.run(RunOptions {
            only: HashSet::from(["test".to_string()]),
            force_all: true,
            ..Default::default()
        });
        assert!(blocked.has_blocked_steps, "{context}");
        assert_eq!(
            blocked.steps[0].error.as_deref(),
            Some("Blocked (required step 'lint' has no valid pass: no recorded result for the current inputs; run it with: bivvy run --only lint)"),
            "{context}"
        );
        assert_eq!(project.runs("tested"), 0, "{context}");

        let first = project.run(RunOptions::default());
        assert!(first.success, "{context}");
        let order: Vec<&str> = first.steps.iter().map(|step| step.name.as_str()).collect();
        assert_eq!(order, ["lint", "test"], "{context}");
        assert_eq!([project.runs("linted"), project.runs("tested")], [1, 1]);

        assert!(project.run(RunOptions::default()).success, "{context}");
        assert_eq!([project.runs("linted"), project.runs("tested")], [2, 1]);
    }
}

#[test]
fn library_runners_run_a_stale_required_step_once_and_block_when_it_already_ran() {
    for (parallel, mode) in RUNNERS_AND_MODES {
        let project = RequiringProject::new(
            parallel,
            mode,
            r#"
steps:
  lint:
    command: "printf 'run\n' >> 'FOLDER/linted'; touch 'FOLDER/output'"
    check: {type: presence, target: "FOLDER/output", kind: file}
  between:
    command: "test ! -f 'FOLDER/remove' || rm 'FOLDER/output'"
    force: true
    depends_on: [lint]
  test:
    command: "printf 'run\n' >> 'FOLDER/tested'"
    force: true
    depends_on: [between]
    requires_passed: [lint]
  audit:
    command: "printf 'run\n' >> 'FOLDER/audited'"
    force: true
    depends_on: [between]
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, between, test, audit]
"#,
        );
        let context = format!("parallel={parallel} mode={mode}");
        assert!(project.run(RunOptions::default()).success, "{context}");
        fs::write(project.temp.path().join("remove"), "").unwrap();

        let stale = project.run(RunOptions::default());
        assert!(stale.success, "{context}");
        assert_eq!([project.runs("linted"), project.runs("tested")], [2, 2]);
        let names: Vec<&str> = stale.steps.iter().map(|step| step.name.as_str()).collect();
        assert_eq!(names.len(), 4, "{context}: {names:?}");
        assert_eq!(project.runs("audited"), 2, "{context}");

        let already_ran = project.run(RunOptions {
            force: HashSet::from(["lint".to_string()]),
            ..Default::default()
        });
        assert!(already_ran.has_blocked_steps, "{context}");
        assert_eq!([project.runs("linted"), project.runs("tested")], [3, 2]);
    }
}

#[test]
fn library_parallel_runner_does_not_run_a_required_step_twice_after_a_late_request() {
    let config = r#"
steps:
  lint:
    command: "printf 'run\n' >> 'FOLDER/linted'"
    input_files: [input.txt]
  slow:
    command: "git --version"
    input_files: [other.txt]
    check: {type: execution, command: "test ! -f 'FOLDER/edited' || { touch 'FOLDER/checking'; i=0; while [ ! -f 'FOLDER/third' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done; }"}
  second:
    command: "printf 'run\n' >> 'FOLDER/second'"
    precondition: {type: execution, command: "printf 'edited' > input.txt; touch 'FOLDER/edited'"}
    requires_passed: [lint, slow]
  pause:
    command: "i=0; while [ ! -f 'FOLDER/checking' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done"
    force: true
  third:
    command: "CHANGE; touch 'FOLDER/third'"
    depends_on: [pause]
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, slow, second, pause, third]
"#;
    for mode in ["folder", "tree"] {
        for (change, second_runs) in [
            ("printf 'edited again' > input.txt", 0),
            ("git --version", 1),
        ] {
            let project = RequiringProject::new(true, mode, &config.replace("CHANGE", change));
            let recorded = project.run(RunOptions {
                only: HashSet::from(["lint".to_string(), "slow".to_string()]),
                ..Default::default()
            });
            assert!(recorded.success, "{mode} {change}");

            let report = project.run(RunOptions::default());

            assert_eq!(project.runs("linted"), 2, "{mode} {change}");
            assert_eq!(project.runs("second"), second_runs, "{mode} {change}");
            assert_eq!(
                report.has_blocked_steps,
                second_runs == 0,
                "{mode} {change}"
            );
            let lint = report
                .steps
                .iter()
                .find(|step| step.name == "lint")
                .unwrap();
            assert!(lint.success && !lint.skipped, "{mode} {change}");
        }
    }
}

#[test]
fn library_runners_block_when_a_required_step_is_not_defined() {
    for (parallel, mode) in RUNNERS_AND_MODES {
        let project = RequiringProject::new(
            parallel,
            mode,
            r#"
steps:
  lint: {command: git --version}
  test:
    command: "printf 'run\n' >> 'FOLDER/tested'"
    requires_passed: [lint]
workflows:
  default:
    steps: [test]
"#,
        );

        let blocked = project.run_without("lint", RunOptions::default());

        assert!(blocked.has_blocked_steps, "parallel={parallel}");
        assert_eq!(
            blocked.steps[0].error.as_deref(),
            Some("Blocked (required step 'lint' is not defined; add it to steps or remove it from requires_passed)")
        );
        assert_eq!(project.runs("tested"), 0, "parallel={parallel}");
    }
}

#[test]
fn library_runners_check_required_steps_again_after_the_dependents_own_precondition() {
    for (parallel, mode) in RUNNERS_AND_MODES {
        let project = RequiringProject::new(
            parallel,
            mode,
            r#"
steps:
  lint:
    command: "printf 'run\n' >> 'FOLDER/linted'; touch 'FOLDER/output'"
    check: {type: presence, target: "FOLDER/output", kind: file}
  test:
    command: "printf 'run\n' >> 'FOLDER/tested'"
    precondition: {type: execution, command: "rm -f 'FOLDER/output'; git --version"}
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, test]
"#,
        );
        let context = format!("parallel={parallel} mode={mode}");

        let report = project.run(RunOptions::default());

        assert!(report.has_blocked_steps, "{context}");
        assert_eq!([project.runs("linted"), project.runs("tested")], [1, 0]);
        let names: Vec<&str> = report.steps.iter().map(|step| step.name.as_str()).collect();
        assert_eq!(names, ["lint", "test"], "{context}");
    }
}

struct RecordedStep {
    temp: TempDir,
    steps: HashMap<String, ResolvedStep>,
    settings: StateSettings,
    results: SharedResults,
}

impl RecordedStep {
    fn new(yaml: &str) -> Self {
        let temp = TempDir::new().unwrap();
        fs::create_dir(temp.path().join("project")).unwrap();
        let yaml = yaml.replace("OUTSIDE", temp.path().to_str().unwrap());
        let config: crate::config::StepConfig = serde_yaml::from_str(&yaml).unwrap();
        let step = ResolvedStep::from_config("review", &config, None);
        let store = StepResultStore::load(temp.path().join("step-results.json"));
        Self {
            temp,
            steps: HashMap::from([("review".to_string(), step)]),
            settings: StateSettings::default(),
            results: SharedResults::new(store),
        }
    }

    fn with_session<T>(&self, act: impl FnOnce(&ResultSession<'_>, &ResolvedStep) -> T) -> T {
        let project_root = self.temp.path().join("project");
        let (overrides, base_envs, env, provided, flags) = Default::default();
        let session = ResultSession::new(
            Some(self.results.clone()),
            RunScope {
                state_settings: &self.settings,
                project_root: &project_root,
                workflow_name: None,
                active_environment: None,
                steps: &self.steps,
                step_overrides: &overrides,
                step_base_envs: &base_envs,
                base_env: &env,
                process_env: &env,
                provided_requirements: &provided,
                reuse_default: None,
                fresh: false,
                has_workflow_env: false,
                repeated_flags: &flags,
            },
        )
        .unwrap()
        .with_baselines(SnapshotStore::new(self.temp.path().join("snapshots")).run_baselines());
        act(&session, &self.steps["review"])
    }

    fn run_while(&self, change: impl FnOnce()) {
        self.with_session(|session, step| {
            let recorder = session
                .recorder(step, &InterpolationContext::new(), StepTools::new(), None)
                .unwrap();
            recorder.start().unwrap();
            change();
            let duration = std::time::Duration::from_millis(5);
            recorder.finish(&Ok(StepResult::success("review", duration, Some(0), None)));
        });
    }

    fn is_recorded_as_passed(&self) -> bool {
        self.with_session(|session, step| {
            let context = InterpolationContext::new();
            let history = session.look_up(step, &context, false, &StepTools::new());
            matches!(history.latest, LatestResult::Passed(_))
        })
    }

    fn write(&self, content: &str) {
        fs::write(self.temp.path().join("watched"), content).unwrap();
    }
}

#[test]
fn declared_input_that_changes_mid_run_is_no_pass_for_either_value() {
    for yaml in [
        "command: git status\nenv_file: 'OUTSIDE/watched'\nresult_key: {env: [REVIEW_LEVEL], files: false}",
        "command: git status\nresult_key: {commands: [\"cat 'OUTSIDE/watched'\"], files: false}",
    ] {
        let step = RecordedStep::new(yaml);
        step.write("REVIEW_LEVEL=basic\n");
        step.run_while(|| step.write("REVIEW_LEVEL=strict\n"));

        assert!(!step.is_recorded_as_passed(), "{yaml}");
        step.write("REVIEW_LEVEL=basic\n");
        assert!(!step.is_recorded_as_passed(), "{yaml}");

        step.run_while(|| ());
        assert!(step.is_recorded_as_passed(), "{yaml}");
    }
}

#[test]
fn decided_inputs_count_for_the_start_unless_something_ran_in_between() {
    for something_ran in [false, true] {
        let step = RecordedStep::new("command: git status");
        let input = step.temp.path().join("project/input.txt");
        fs::write(&input, "first").unwrap();
        step.with_session(|session, resolved| {
            let context = InterpolationContext::new();
            session.look_up(resolved, &context, false, &StepTools::new());
            fs::write(&input, "second").unwrap();
            if something_ran {
                session.files_may_have_changed();
            }
            let recorder = session
                .recorder(resolved, &context, StepTools::new(), None)
                .unwrap();
            recorder.start().unwrap();
            let duration = std::time::Duration::from_millis(5);
            recorder.finish(&Ok(StepResult::success("review", duration, Some(0), None)));
        });

        assert_eq!(step.is_recorded_as_passed(), something_ran);
    }
}

#[test]
fn older_pass_is_not_used_when_a_newer_end_could_not_be_saved() {
    let step = RecordedStep::new("command: git status");
    step.run_while(|| ());
    assert!(step.is_recorded_as_passed());
    let lock = step.temp.path().join("step-results.lock");

    step.with_session(|session, resolved| {
        let recorder = session
            .recorder(
                resolved,
                &InterpolationContext::new(),
                StepTools::new(),
                None,
            )
            .unwrap();
        recorder.start().unwrap();
        fs::remove_file(&lock).unwrap();
        fs::create_dir(&lock).unwrap();
        let duration = std::time::Duration::from_millis(5);
        let failure = StepResult::failure("review", duration, "failed".to_string(), None);
        recorder.finish(&Ok(failure));
    });

    assert!(!step.is_recorded_as_passed());
    let problems = step.results.take_problems();
    assert_eq!(problems.len(), 1);
    assert!(problems[0].starts_with("Step 'review': Could not save step results to"));
    assert!(step.results.take_problems().is_empty());
}

#[test]
fn pass_does_not_count_when_what_it_watched_could_not_be_saved() {
    for is_saved in [true, false] {
        let step = RecordedStep::new("command: git status\ncheck: {type: change, target: lock}");
        let project = step.temp.path().join("project");
        fs::write(project.join("lock"), "one").unwrap();
        let check = step.steps["review"].execution.effective_check().unwrap();
        let context = InterpolationContext::new();
        let mut captured = capture_run_baselines(&check, &project, &context, "review", None);
        assert_eq!(captured.len(), 1);

        step.with_session(|session, resolved| {
            let recorder = session
                .recorder(resolved, &context, StepTools::new(), None)
                .unwrap();
            recorder.start().unwrap();
            if !is_saved {
                fs::create_dir_all(step.temp.path().join("snapshots/.lock")).unwrap();
            }
            recorder.save_baselines(&mut captured);
            assert_eq!(captured.is_empty(), !is_saved);
            let duration = std::time::Duration::from_millis(5);
            recorder.finish(&Ok(StepResult::success("review", duration, Some(0), None)));
        });

        assert_eq!(step.is_recorded_as_passed(), is_saved);
        let problems = step.results.take_problems();
        assert_eq!(problems.len(), usize::from(!is_saved), "{problems:?}");
        for problem in problems {
            assert!(problem.starts_with("Step 'review': could not save what it watched: "));
        }
    }
}

#[test]
fn only_the_last_started_of_two_overlapping_runs_saves_what_it_watched() {
    let step = RecordedStep::new("command: git status\ncheck: {type: change, target: lock}");
    let project = step.temp.path().join("project");
    fs::write(project.join("lock"), "one").unwrap();
    let check = step.steps["review"].execution.effective_check().unwrap();
    let context = InterpolationContext::new();
    let capture = || capture_run_baselines(&check, &project, &context, "review", None);

    step.with_session(|session, resolved| {
        let start = || {
            let recorder = session
                .recorder(resolved, &context, StepTools::new(), None)
                .unwrap();
            recorder.start().unwrap();
            recorder
        };
        let earlier = start();
        let later = start();

        let mut captured = capture();
        earlier.save_baselines(&mut captured);
        assert!(captured.is_empty());

        let mut captured = capture();
        later.save_baselines(&mut captured);
        assert_eq!(captured.len(), 1);
    });
    assert!(step.results.take_problems().is_empty());
}

#[test]
fn start_without_a_decision_shares_the_last_scan_unless_something_ran_in_between() {
    for something_ran in [false, true] {
        let step = RecordedStep::new("command: git status");
        let input = step.temp.path().join("project/input.txt");
        fs::write(&input, "first").unwrap();
        step.with_session(|session, resolved| {
            let run = || {
                let recorder = session
                    .recorder(
                        resolved,
                        &InterpolationContext::new(),
                        StepTools::new(),
                        None,
                    )
                    .unwrap();
                recorder.start().unwrap();
                let duration = std::time::Duration::from_millis(5);
                recorder.finish(&Ok(StepResult::success("review", duration, Some(0), None)));
            };
            run();
            fs::write(&input, "second").unwrap();
            if something_ran {
                session.files_may_have_changed();
            }
            run();
        });

        assert_eq!(step.is_recorded_as_passed(), something_ran);
    }
}

#[test]
fn step_counts_as_failed_only_when_its_last_attempt_is_over() {
    let step = RecordedStep::new("command: git status");
    step.with_session(|session, resolved| {
        let recorder = session
            .recorder(
                resolved,
                &InterpolationContext::new(),
                StepTools::new(),
                None,
            )
            .unwrap();
        for _ in 0..2 {
            recorder.start().unwrap();
            let duration = std::time::Duration::from_millis(5);
            let failure = StepResult::failure("review", duration, "failed".to_string(), None);
            recorder.finish(&Ok(failure));
            assert_eq!(session.progress().visit("review"), StepVisit::Running);
        }

        session.progress().note_attempt_over("review", false);

        assert_eq!(session.progress().visit("review"), StepVisit::Failed);
    });
    assert!(!step.is_recorded_as_passed());
}
