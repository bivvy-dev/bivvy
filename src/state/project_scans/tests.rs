use super::*;

use std::collections::{BTreeMap, HashMap};
use std::fs;

use tempfile::TempDir;

use crate::config::interpolation::InterpolationContext;
use crate::config::{StateSettings, StepConfig};
use crate::state::git_tree::test_support::init_sample_repo;
use crate::state::{DeclaredKeyInputs, Fingerprint, KeyComputeInputs};
use crate::steps::ResolvedStep;

const PLAIN_STEP: &str = "command: git status";

struct ScannedProject {
    temp: TempDir,
    scans: Arc<ProjectScans>,
    settings: StateSettings,
}

impl ScannedProject {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("project");
        fs::create_dir(&root).unwrap();
        init_sample_repo(&root);
        let scans = ProjectScans::new(&root);
        let environment = ScanEnvironment::isolated(&temp.path().join("home"));
        assert!(scans.environment.set(environment).is_ok());
        Self {
            temp,
            scans,
            settings: StateSettings::default(),
        }
    }

    fn write(&self, content: &str) {
        fs::write(self.temp.path().join("project/src/lib.rs"), content).unwrap();
    }

    fn with_request<T>(&self, step: &str, act: impl FnOnce(&FingerprintRequest<'_>) -> T) -> T {
        let step = step.replace("OUTSIDE", self.temp.path().to_str().unwrap());
        let config: StepConfig = serde_yaml::from_str(&step).unwrap();
        let step = ResolvedStep::from_config("build", &config, None);
        let interpolation = InterpolationContext::new();
        let env = HashMap::new();
        let declared_inputs = step.execution.result_key.as_ref().map(|result_key| {
            DeclaredKeyInputs::new(result_key, &step, &interpolation, &env, &env)
        });
        act(&FingerprintRequest {
            key: KeyComputeInputs {
                step: &step,
                input_files: &step.execution.input_files,
                declared_inputs: declared_inputs.as_ref(),
                state_settings: &self.settings,
                project_root: &self.temp.path().join("project"),
                interpolation: &interpolation,
                step_base_env: &env,
                process_env: &env,
                workflow_name: None,
                active_environment: None,
                platform_override: None,
            },
            tools: &BTreeMap::new(),
        })
    }

    fn fingerprint_of(&self, step: &str) -> Fingerprint {
        known(self.with_request(step, |request| self.scans.fingerprint(request)))
    }

    fn fingerprint(&self) -> Fingerprint {
        self.fingerprint_of(PLAIN_STEP)
    }

    fn finish(&self, running: RunningStep, step: &str) -> Fingerprint {
        known(self.with_request(step, |request| running.finish(request)))
    }
}

fn known(outcome: FingerprintOutcome) -> Fingerprint {
    match outcome {
        FingerprintOutcome::Known { fingerprint, .. } => fingerprint,
        FingerprintOutcome::Unknown { reason } => panic!("fingerprint is unknown: {reason}"),
    }
}

#[test]
fn files_are_read_once_until_they_may_have_changed() {
    let project = ScannedProject::new();
    let first = project.fingerprint();
    project.write("changed");

    assert_eq!(project.fingerprint(), first);

    project.scans.files_may_have_changed();
    assert_ne!(project.fingerprint(), first);
}

#[test]
fn shared_fingerprint_needs_a_scan_that_still_counts_and_runs_no_command() {
    let project = ScannedProject::new();
    let shared = |step: &str| {
        project
            .with_request(step, |request| project.scans.shared_fingerprint(request))
            .map(known)
    };
    let key_command = "command: git status\nresult_key: {commands: [\"touch 'OUTSIDE/ran'\"]}";
    assert_eq!(shared(PLAIN_STEP), None);

    let running = project.scans.start_step();
    let end = project.finish(running, PLAIN_STEP);
    assert_eq!(shared(PLAIN_STEP), Some(end));
    assert_eq!(shared(key_command), None);
    assert!(!project.temp.path().join("ran").exists());

    let running = project.scans.start_step();
    assert_eq!(shared(PLAIN_STEP), None);
    project.finish(running, PLAIN_STEP);
    project.scans.files_may_have_changed();
    assert_eq!(shared(PLAIN_STEP), None);
}

#[test]
fn nothing_is_shared_while_a_step_runs() {
    let project = ScannedProject::new();
    let before = project.fingerprint();

    let running = project.scans.start_step();
    project.write("changed");
    let changed = project.fingerprint();
    assert_ne!(changed, before);
    project.write("changed again");
    assert_ne!(project.fingerprint(), changed);
    drop(running);

    project.write("changed once more");
    assert_ne!(project.fingerprint(), changed);
}

#[test]
fn end_of_a_step_is_read_again_and_shared_with_the_next_decision() {
    let project = ScannedProject::new();
    let before = project.fingerprint();
    let running = project.scans.start_step();
    project.write("changed");

    let end = project.finish(running, PLAIN_STEP);

    assert_ne!(end, before);
    project.write("changed again");
    assert_eq!(project.fingerprint(), end);
}

#[test]
fn end_of_a_step_is_not_shared_while_another_step_runs() {
    let project = ScannedProject::new();
    let first = project.scans.start_step();
    let second = project.scans.start_step();

    let end = project.finish(first, PLAIN_STEP);
    project.write("changed by the second step");

    assert_ne!(project.fingerprint(), end);
    drop(second);
    assert_ne!(project.fingerprint(), end);
}

#[test]
fn step_that_starts_while_an_end_is_read_prevents_sharing() {
    let project = ScannedProject::new();
    let mut ending = project.scans.start_step();
    let period = project.scans.period_with_one_step().unwrap();
    let scan = project
        .with_request(PLAIN_STEP, |request| project.scans.read_again(request).1)
        .unwrap();
    ending.end_scan = Some((period, scan));
    drop(project.scans.start_step());

    drop(ending);

    assert!(project.scans.activity().shared.is_none());
}

#[test]
fn step_that_stops_without_an_end_shares_nothing() {
    let project = ScannedProject::new();
    let before = project.fingerprint();
    let running = project.scans.start_step();
    project.write("changed");
    drop(running);

    assert_ne!(project.fingerprint(), before);
}

#[test]
fn key_commands_run_for_every_fingerprint_and_end_the_sharing() {
    let project = ScannedProject::new();
    let step = "command: git status\nresult_key: {commands: [\"echo run >> 'OUTSIDE/runs'; cp 'OUTSIDE/source' src/lib.rs\"]}";
    let source = project.temp.path().join("source");
    fs::write(&source, "one").unwrap();
    let before = project.fingerprint();

    let with_command = project.fingerprint_of(step);
    let after = project.fingerprint();
    assert_ne!(after, before);

    fs::write(&source, "two").unwrap();
    assert_ne!(project.fingerprint_of(step), with_command);
    assert_ne!(project.fingerprint(), after);

    project.finish(project.scans.start_step(), step);
    assert!(project.scans.activity().shared.is_none());
    let runs = fs::read_to_string(project.temp.path().join("runs")).unwrap();
    assert_eq!(runs.lines().count(), 3);
}

#[test]
fn shared_scan_still_tells_input_patterns_apart() {
    let project = ScannedProject::new();
    let narrow = "command: git status\ninput_files: ['docs/**']";
    let docs = project.fingerprint_of(narrow);
    let all = project.fingerprint();

    project.write("changed");
    project.scans.files_may_have_changed();

    assert_eq!(project.fingerprint_of(narrow), docs);
    assert_ne!(project.fingerprint(), all);
}
