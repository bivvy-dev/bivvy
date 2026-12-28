use super::*;

use tempfile::TempDir;

use crate::checks::evaluator::capture_run_baselines;
use crate::checks::Check;
use crate::config::interpolation::InterpolationContext;
use crate::snapshots::{BaselineChange, SnapshotKey, SnapshotStore, ABSENT_TARGET};
use crate::state::ProjectId;

struct Watched {
    project: TempDir,
    snapshots: TempDir,
    check: Check,
}

impl Watched {
    fn new(fields: &str) -> Self {
        let yaml = format!("{{type: change, target: lock, {fields}}}");
        let watched = Self {
            project: TempDir::new().unwrap(),
            snapshots: TempDir::new().unwrap(),
            check: serde_yaml::from_str(&yaml).unwrap(),
        };
        watched.write("one");
        watched
    }

    fn write(&self, content: &str) {
        fs::write(self.project.path().join("lock"), content).unwrap();
    }

    fn capture(&self, workflow: &str) -> CapturedBaselines {
        let context = InterpolationContext::new();
        capture_run_baselines(
            &self.check,
            self.project.path(),
            &context,
            "install",
            Some(workflow),
        )
    }

    fn baselines(&self) -> RunBaselines {
        SnapshotStore::new(self.snapshots.path()).run_baselines()
    }

    fn run(&self, workflow: &str) -> CapturedBaselines {
        self.baselines().set_aside("install").unwrap();
        let mut captured = self.capture(workflow);
        self.baselines()
            .save("install", &mut captured, || true)
            .unwrap();
        captured
    }

    fn saved(&self, workflow: &str, name: &str) -> Option<String> {
        let key = SnapshotKey::workflow("install", workflow, self.check.config_hash());
        SnapshotStore::new(self.snapshots.path()).get_baseline(&key, name)
    }
}

fn save(folder: &Path, key: &SnapshotKey, name: &str, hash: &str) {
    let mut store = SnapshotStore::new(folder);
    store.record_baseline(key, name, hash.to_string(), "lock".to_string());
    store.save().unwrap();
}

fn saved(folder: &Path, key: &SnapshotKey, name: &str) -> Option<String> {
    SnapshotStore::new(folder).get_baseline(key, name)
}

#[test]
fn only_the_each_run_baselines_of_the_step_are_set_aside() {
    let temp = TempDir::new().unwrap();
    let folder = temp.path();
    let install = SnapshotKey::project("install", "0a1b2c3d");
    let in_workflow = SnapshotKey::workflow("install", "ci_all", "0a1b2c3d");
    let similar = SnapshotKey::project("install_tools", "0a1b2c3d");
    for key in [&install, &in_workflow, &similar] {
        for name in ["_last_run", "_first_run", "release"] {
            save(folder, key, name, "one");
        }
    }

    let baselines = SnapshotStore::new(folder).run_baselines();
    baselines.set_aside("install").unwrap();
    baselines.set_aside("install").unwrap();

    for key in [&install, &in_workflow] {
        assert_eq!(saved(folder, key, "_last_run"), None);
        let aside = saved(folder, key, UNFINISHED_RUN_BASELINE);
        assert_eq!(aside.as_deref(), Some("one"));
        assert_eq!(saved(folder, key, "_first_run").as_deref(), Some("one"));
        assert_eq!(saved(folder, key, "release").as_deref(), Some("one"));
    }
    let kept = saved(folder, &similar, "_last_run");
    assert_eq!(kept.as_deref(), Some("one"));
}

#[test]
fn baseline_of_another_workflow_only_comes_back_when_this_run_saw_the_same() {
    let watched = Watched::new("scope: workflow");
    watched.run("setup");
    let first = watched.saved("setup", "_last_run");
    assert!(first.as_deref().unwrap().starts_with("sha256:"));

    watched.run("ci");
    assert_eq!(watched.saved("setup", "_last_run"), first);
    assert_eq!(watched.saved("setup", UNFINISHED_RUN_BASELINE), None);

    watched.write("two");
    watched.run("ci");
    let other = watched.saved("setup", "_last_run");
    assert_eq!(other.as_deref(), Some(NOT_COMPARED));
    assert_ne!(watched.saved("ci", "_last_run"), first);
}

#[test]
fn run_that_is_no_longer_the_last_one_saves_nothing() {
    let watched = Watched::new("scope: workflow");
    watched.run("ci");
    let baselines = watched.baselines();
    baselines.set_aside("install").unwrap();
    let mut captured = watched.capture("ci");

    baselines.save("install", &mut captured, || false).unwrap();

    assert!(captured.is_empty());
    assert_eq!(watched.saved("ci", "_last_run"), None);
}

#[test]
fn missing_target_is_recorded_only_when_it_had_a_baseline() {
    let watched = Watched::new("scope: workflow");
    let lock = watched.project.path().join("lock");
    fs::remove_file(&lock).unwrap();
    assert!(watched.run("ci").is_empty());
    assert_eq!(watched.saved("ci", "_last_run"), None);

    watched.write("one");
    watched.run("ci");
    fs::remove_file(&lock).unwrap();
    watched.run("ci");
    let absent = watched.saved("ci", "_last_run");
    assert_eq!(absent.as_deref(), Some(ABSENT_TARGET));
}

#[test]
fn first_run_baseline_stays_and_is_not_reported() {
    let watched = Watched::new("scope: workflow, baseline: first_run");
    let mut store = SnapshotStore::new(watched.snapshots.path());
    watched.run("ci").record_into(&mut store);
    let events = store.drain_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].change, BaselineChange::Established);
    let first = watched.saved("ci", "_first_run");

    watched.write("two");
    watched.run("ci").record_into(&mut store);

    assert!(store.drain_events().is_empty());
    assert_eq!(watched.saved("ci", "_first_run"), first);
    let key = SnapshotKey::workflow("install", "ci", watched.check.config_hash());
    assert_eq!(store.get_baseline(&key, "_first_run"), first);
}

#[test]
fn first_run_baseline_is_set_by_the_first_run_that_can_compare_the_target() {
    let watched = Watched::new("scope: workflow, baseline: first_run, size_limit: 5");
    watched.write("too large");
    watched.run("ci");
    let marker = watched.saved("ci", "_first_run");
    assert_eq!(marker.as_deref(), Some(NOT_COMPARED));

    watched.write("one");
    watched.run("ci");
    let first = watched.saved("ci", "_first_run");
    assert!(first.unwrap().starts_with("sha256:"));
}

#[test]
fn new_value_is_reported_with_the_one_it_replaced() {
    let watched = Watched::new("scope: workflow");
    watched.run("ci");
    let first = watched.saved("ci", "_last_run").unwrap();
    watched.write("two");
    let mut store = SnapshotStore::new(watched.snapshots.path());

    watched.run("ci").record_into(&mut store);

    let events = store.drain_events();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].change,
        BaselineChange::Updated { old_hash: first }
    );
}

#[test]
fn store_without_saved_baselines_has_nothing_to_set_aside() {
    let temp = TempDir::new().unwrap();
    let folder = temp.path().join("snapshots");

    for store in [SnapshotStore::new(&folder), SnapshotStore::empty()] {
        let baselines = store.run_baselines();
        baselines.set_aside("install").unwrap();
        baselines
            .save("install", &mut CapturedBaselines::default(), || true)
            .unwrap();
    }

    assert!(!folder.exists());
}

#[test]
fn baseline_that_cannot_be_set_aside_is_an_error() {
    let temp = TempDir::new().unwrap();
    let folder = temp.path();
    let install = SnapshotKey::project("install", "0a1b2c3d");
    save(folder, &install, "_last_run", "one");
    fs::remove_file(folder.join(".lock")).unwrap();
    fs::create_dir(folder.join(".lock")).unwrap();

    let result = SnapshotStore::new(folder)
        .run_baselines()
        .set_aside("install");

    assert!(result.is_err());
}

#[test]
fn baseline_saved_elsewhere_is_not_overwritten_when_the_run_ends() {
    let watched = Watched::new("scope: workflow");
    let mut of_this_run = SnapshotStore::new(watched.snapshots.path());
    watched.run("ci").record_into(&mut of_this_run);
    watched.write("two");
    watched.run("ci");
    let newer = watched.saved("ci", "_last_run");

    let key = SnapshotKey::workflow("install", "ci", watched.check.config_hash());
    of_this_run.record_baseline(&key, "release", "one".into(), "lock".into());
    of_this_run.save().unwrap();

    assert_eq!(watched.saved("ci", "_last_run"), newer);
    assert_eq!(watched.saved("ci", "release").as_deref(), Some("one"));
}

#[test]
fn baseline_saved_by_version_1_12_still_counts() {
    use crate::checks::evaluator::CheckEvaluator;
    use crate::checks::CheckOutcome;

    let watched = Watched::new("on_change: proceed");
    let file = SnapshotKey::project("install", watched.check.config_hash()).filename();
    let content = "step: install\nscope: project\nbaselines:\n  _last_run:\n    hash: sha256:7692c3ad3540bb803c020b3aee66cd8887123234ea0c6e7143c0add73ff431ed\n    captured_at: 2026-12-01T10:00:00.000Z\n    target: lock\n";
    fs::write(watched.snapshots.path().join(file), content).unwrap();
    let context = InterpolationContext::new();
    let evaluate = || {
        let mut store = SnapshotStore::new(watched.snapshots.path());
        CheckEvaluator::new(watched.project.path(), &context, &mut store)
            .with_step("install")
            .evaluate(&watched.check)
            .outcome
    };

    assert_eq!(evaluate(), CheckOutcome::Passed);
    watched.write("two");
    assert_eq!(evaluate(), CheckOutcome::Failed);
}

#[test]
fn baselines_of_an_earlier_folder_do_not_count_and_are_removed_on_save() {
    let project = TempDir::new().unwrap();
    let snapshots = TempDir::new().unwrap();
    let key = SnapshotKey::project("install", "0a1b2c3d");
    let store_in = |name: &str| {
        let folder = project.path().join(name);
        fs::create_dir_all(&folder).unwrap();
        SnapshotStore {
            folder: BaselineFolder::of_project(&ProjectId::from_path(&folder).unwrap()),
            ..SnapshotStore::new(snapshots.path())
        }
    };
    let run_baselines = ["_last_run", "_first_run", UNFINISHED_RUN_BASELINE];
    let mut earlier = store_in("earlier");
    for name in run_baselines.into_iter().chain(["release"]) {
        earlier.record_baseline(&key, name, "one".to_string(), "lock".to_string());
    }
    earlier.save().unwrap();

    let mut recreated = store_in("recreated");
    for name in run_baselines {
        assert!(store_in("earlier").get_baseline(&key, name).is_some());
        assert_eq!(recreated.get_baseline(&key, name), None, "{name}");
    }
    assert_eq!(
        recreated.get_baseline(&key, "release").as_deref(),
        Some("one")
    );
    assert_eq!(recreated.list_named().len(), 1);

    recreated.capture_named(&key, "later", "two".to_string(), "lock".to_string());
    recreated.save().unwrap();

    for name in run_baselines {
        assert_eq!(saved(snapshots.path(), &key, name), None, "{name}");
    }
    let kept = saved(snapshots.path(), &key, "release");
    assert_eq!(kept.as_deref(), Some("one"));
}
