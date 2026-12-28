use super::super::worktree_instance::test_support::replace_folder;
use super::*;

use std::fs;
use std::sync::{Arc, Barrier};
use std::thread;

use chrono::TimeDelta;
use serde_json::{json, Value};
use tempfile::TempDir;

const KEEP: usize = 50;

struct Workspace {
    temp: TempDir,
}

impl Workspace {
    fn new() -> Self {
        Self {
            temp: TempDir::new().unwrap(),
        }
    }

    fn results_path(&self) -> PathBuf {
        self.temp.path().join("state/step-results.json")
    }

    fn store(&self) -> StepResultStore {
        StepResultStore::load(self.results_path())
    }

    fn folder(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn worktree(&self, name: &str) -> WorktreeInstance {
        fs::create_dir_all(self.folder(name)).unwrap();
        WorktreeInstance::identify(&self.folder(name)).unwrap()
    }

    fn write_results(&self, content: &str) {
        fs::create_dir_all(self.temp.path().join("state")).unwrap();
        fs::write(self.results_path(), content).unwrap();
    }

    fn put_sequence_ahead_of_the_clock(&self) {
        let ahead = (Utc::now() + TimeDelta::days(1)).timestamp_micros();
        self.write_results(
            &json!({"version": 1, "sequence": ahead, "steps": {}, "last_runs": {}}).to_string(),
        );
    }

    fn while_nothing_can_be_saved<T>(&self, action: impl FnOnce() -> T) -> T {
        let results = self.results_path();
        let backup = results.with_file_name("backup.json");
        fs::rename(&results, &backup).unwrap();
        fs::create_dir(&results).unwrap();
        let value = action();
        fs::remove_dir(&results).unwrap();
        fs::rename(&backup, &results).unwrap();
        value
    }

    fn saved_json(&self) -> Value {
        let content = fs::read_to_string(self.results_path()).expect("results were not saved");
        serde_json::from_str(&content).unwrap()
    }

    fn state_files_starting_with(&self, prefix: &str) -> Vec<PathBuf> {
        fs::read_dir(self.temp.path().join("state"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(prefix)
            })
            .collect()
    }
}

fn fingerprint(name: &str) -> Fingerprint {
    serde_json::from_value(json!(format!("tree-{name}"))).unwrap()
}

fn result(outcome: StepOutcome, completion_order: u64) -> StepRecord {
    let now = Utc::now();
    StepRecord {
        recorded_at: now,
        last_used_at: now,
        result: outcome,
        duration_ms: completion_order * 10,
        exit_code: Some(if outcome == StepOutcome::Pass { 0 } else { 1 }),
        completion_order,
    }
}

fn used_minutes_ago(minutes: i64, completion_order: u64) -> StepRecord {
    StepRecord {
        last_used_at: Utc::now() - TimeDelta::minutes(minutes),
        ..result(StepOutcome::Pass, completion_order)
    }
}

fn finished(ending: RunEnding, after: &str) -> FinishedRun {
    FinishedRun {
        ending,
        duration: Duration::from_millis(812),
        exit_code: match ending {
            RunEnding::Pass => Some(0),
            RunEnding::Fail => Some(3),
            RunEnding::Cancelled => None,
        },
        fingerprint_after: Some(fingerprint(after)),
        changed_files: None,
    }
}

fn run_step(
    store: &mut StepResultStore,
    step: &str,
    worktree: &WorktreeInstance,
    key: &str,
    ending: RunEnding,
) -> StartedRun {
    let run = store
        .begin_run(step, worktree, Some(&fingerprint(key)))
        .unwrap();
    store
        .finish_run(&run, &finished(ending, key), KEEP)
        .unwrap();
    run
}

fn saved_result(workspace: &Workspace, step: &str, key: &str) -> Option<StepOutcome> {
    workspace
        .store()
        .latest(step, &fingerprint(key))
        .map(|record| record.result)
}

fn saved_last_run(
    workspace: &Workspace,
    step: &str,
    worktree: &WorktreeInstance,
) -> Option<LastRunOutcome> {
    workspace
        .store()
        .last_run(step, worktree)
        .map(|last_run| last_run.outcome)
}

fn assert_cannot_save(workspace: &Workspace, error: &str) {
    assert!(
        error.starts_with(&format!(
            "Could not save step results to {}: ",
            workspace.results_path().display()
        )),
        "{error}"
    );
    assert!(
        error.ends_with(
            "Make sure you can read and write that file and its folder, then try again."
        ),
        "{error}"
    );
}

#[test]
fn newer_failure_replaces_pass_for_the_same_fingerprint() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let mut store = workspace.store();

    run_step(&mut store, "lint", &worktree, "a", RunEnding::Pass);
    assert_eq!(
        saved_result(&workspace, "lint", "a"),
        Some(StepOutcome::Pass)
    );
    run_step(&mut store, "lint", &worktree, "a", RunEnding::Fail);

    let reloaded = workspace.store();
    let record = reloaded.latest("lint", &fingerprint("a")).unwrap();
    assert_eq!(record.result, StepOutcome::Fail);
    assert_eq!(record.exit_code, Some(3));
    assert_eq!(record.duration_ms, 812);
    assert_eq!(store.latest("lint", &fingerprint("a")), Some(record));
}

#[test]
fn newer_pass_replaces_failure_for_the_same_fingerprint() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let mut store = workspace.store();

    run_step(&mut store, "lint", &worktree, "a", RunEnding::Fail);
    run_step(&mut store, "lint", &worktree, "a", RunEnding::Pass);

    assert_eq!(
        saved_result(&workspace, "lint", "a"),
        Some(StepOutcome::Pass)
    );
}

#[test]
fn result_for_another_fingerprint_is_untouched() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let mut store = workspace.store();
    run_step(&mut store, "lint", &worktree, "a", RunEnding::Pass);
    let before = store.latest("lint", &fingerprint("a")).cloned();

    run_step(&mut store, "lint", &worktree, "b", RunEnding::Fail);
    run_step(&mut store, "test", &worktree, "a", RunEnding::Fail);

    let reloaded = workspace.store();
    assert!(before.is_some());
    assert_eq!(reloaded.latest("lint", &fingerprint("a")).cloned(), before);
    assert_eq!(
        saved_result(&workspace, "lint", "b"),
        Some(StepOutcome::Fail)
    );
    assert_eq!(
        saved_result(&workspace, "test", "a"),
        Some(StepOutcome::Fail)
    );
    assert_eq!(saved_result(&workspace, "test", "b"), None);
}

#[test]
fn older_result_never_replaces_a_newer_one() {
    let workspace = Workspace::new();
    let key = fingerprint("a");
    let mut store = workspace.store();
    let newer = StepRecord {
        recorded_at: Utc::now() - TimeDelta::hours(1),
        ..result(StepOutcome::Fail, 9)
    };
    store.record("lint", &key, newer);
    store.save(KEEP).unwrap();

    store.record("lint", &key, result(StepOutcome::Pass, 8));
    assert_eq!(store.latest("lint", &key).unwrap().completion_order, 9);
    store.save(KEEP).unwrap();

    assert_eq!(
        saved_result(&workspace, "lint", "a"),
        Some(StepOutcome::Fail)
    );
}

#[test]
fn results_with_the_same_order_are_settled_the_same_way_in_either_order() {
    let winners: Vec<StepOutcome> = [
        [StepOutcome::Pass, StepOutcome::Fail],
        [StepOutcome::Fail, StepOutcome::Pass],
    ]
    .into_iter()
    .map(|outcomes| {
        let workspace = Workspace::new();
        let completed_at = Utc::now();
        for outcome in outcomes {
            let mut store = workspace.store();
            let record = StepRecord {
                recorded_at: completed_at,
                ..result(outcome, 5)
            };
            store.record("lint", &fingerprint("a"), record);
            store.save(KEEP).unwrap();
        }
        saved_result(&workspace, "lint", "a").expect("a result was saved")
    })
    .collect();

    assert_eq!(winners, [StepOutcome::Fail, StepOutcome::Fail]);
}

#[test]
fn concurrent_saves_keep_both_worktrees_results() {
    let workspace = Workspace::new();
    let names: Vec<String> = (0..8).map(|index| format!("worktree-{index}")).collect();
    let barrier = Arc::new(Barrier::new(names.len()));

    let threads: Vec<_> = names
        .iter()
        .map(|name| {
            let worktree = workspace.worktree(name);
            let mut store = workspace.store();
            let barrier = Arc::clone(&barrier);
            let name = name.clone();
            thread::spawn(move || {
                barrier.wait();
                run_step(&mut store, "lint", &worktree, &name, RunEnding::Pass);
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }

    for name in &names {
        assert_eq!(
            saved_result(&workspace, "lint", name),
            Some(StepOutcome::Pass)
        );
        assert_eq!(
            saved_last_run(&workspace, "lint", &workspace.worktree(name)),
            Some(LastRunOutcome::Pass)
        );
    }
}

#[test]
fn concurrent_same_key_uses_latest_completed_outcome_not_stale_save() {
    let workspace = Workspace::new();
    let key = fingerprint("a");
    let mut slow = workspace.store();
    let mut quick = workspace.store();

    let earlier = slow.next_order().unwrap();
    let pass_with_a_fast_clock = StepRecord {
        recorded_at: Utc::now() + TimeDelta::hours(1),
        ..result(StepOutcome::Pass, earlier)
    };
    slow.record("lint", &key, pass_with_a_fast_clock);
    let later = quick.next_order().unwrap();
    quick.record("lint", &key, result(StepOutcome::Fail, later));
    quick.save(KEEP).unwrap();
    slow.save(KEEP).unwrap();

    assert!(later > earlier);
    let reloaded = workspace.store();
    let record = reloaded.latest("lint", &key).unwrap();
    assert_eq!(record.result, StepOutcome::Fail);
    assert_eq!(record.completion_order, later);
    assert_eq!(slow.latest("lint", &key), Some(record));
}

#[test]
fn concurrent_last_run_updates_keep_newest_event() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let mut stale = workspace.store();
    run_step(&mut stale, "install", &worktree, "a", RunEnding::Pass);
    stale.touch("install", &fingerprint("a"));

    let barrier = Arc::new(Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let mut store = workspace.store();
            let worktree = worktree.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                let run = store
                    .begin_run("install", &worktree, Some(&fingerprint("a")))
                    .unwrap();
                run.last_run().clone()
            })
        })
        .collect();
    let mut runs: Vec<LastRun> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    stale.save(KEEP).unwrap();

    runs.sort_by_key(|run| run.event_order);
    assert!(runs
        .windows(2)
        .all(|pair| pair[0].event_order < pair[1].event_order && pair[0].run_id != pair[1].run_id));
    assert_eq!(
        workspace.store().last_run("install", &worktree),
        runs.last()
    );
}

#[test]
fn event_order_keeps_rising_when_the_clock_is_behind() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let ahead = (Utc::now() + TimeDelta::days(1)).timestamp_micros() as u64;
    workspace.write_results(
        &json!({"version": 1, "sequence": ahead, "steps": {}, "last_runs": {}}).to_string(),
    );
    let mut one = workspace.store();
    let mut other = workspace.store();

    let first = one.begin_run("install", &worktree, None).unwrap();
    let second = other.begin_run("install", &worktree, None).unwrap();
    let third = one.next_order().unwrap();

    assert_eq!(first.last_run().event_order, ahead + 1);
    assert_eq!(second.last_run().event_order, ahead + 2);
    assert_eq!(third, ahead + 3);
}

#[test]
fn failure_in_one_folder_survives_a_pass_in_another() {
    let workspace = Workspace::new();
    let failing = workspace.worktree("failing");
    let passing = workspace.worktree("passing");

    run_step(
        &mut workspace.store(),
        "install",
        &failing,
        "a",
        RunEnding::Fail,
    );
    run_step(
        &mut workspace.store(),
        "install",
        &passing,
        "a",
        RunEnding::Pass,
    );

    assert_eq!(
        saved_last_run(&workspace, "install", &failing),
        Some(LastRunOutcome::Fail)
    );
    assert_eq!(
        saved_last_run(&workspace, "install", &passing),
        Some(LastRunOutcome::Pass)
    );
    assert_eq!(
        saved_result(&workspace, "install", "a"),
        Some(StepOutcome::Pass)
    );
}

#[test]
fn cancelled_run_is_kept_as_the_last_run() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let mut store = workspace.store();
    run_step(&mut store, "install", &worktree, "a", RunEnding::Pass);
    let passed = store.latest("install", &fingerprint("a")).cloned();

    let run = store
        .begin_run("install", &worktree, Some(&fingerprint("a")))
        .unwrap();
    let stopped = FinishedRun {
        fingerprint_after: None,
        ..finished(RunEnding::Cancelled, "a")
    };
    let outcome = store.finish_run(&run, &stopped, KEEP).unwrap();

    assert_eq!(outcome, LastRunOutcome::Cancelled);
    assert_eq!(
        saved_last_run(&workspace, "install", &worktree),
        Some(LastRunOutcome::Cancelled)
    );
    assert!(passed.is_some());
    assert_eq!(
        workspace
            .store()
            .latest("install", &fingerprint("a"))
            .cloned(),
        passed
    );
}

#[test]
fn removed_folders_are_dropped_on_save() {
    let workspace = Workspace::new();
    let kept = workspace.worktree("kept");
    let removed = workspace.worktree("removed");
    let mut store = workspace.store();
    run_step(&mut store, "install", &kept, "a", RunEnding::Pass);
    run_step(&mut store, "install", &removed, "a", RunEnding::Pass);
    run_step(&mut store, "build", &removed, "b", RunEnding::Pass);
    fs::remove_dir_all(workspace.folder("removed")).unwrap();

    store.record("lint", &fingerprint("c"), result(StepOutcome::Pass, 1));
    store.save(KEEP).unwrap();

    let last_runs = workspace.saved_json()["last_runs"].clone();
    let install: Vec<&String> = last_runs["install"].as_object().unwrap().keys().collect();
    assert_eq!(install, [&kept.path().to_string_lossy().into_owned()]);
    assert_eq!(last_runs.get("build"), None);
    assert_eq!(
        saved_result(&workspace, "build", "b"),
        Some(StepOutcome::Pass)
    );
}

#[test]
fn least_recently_used_results_are_removed_first() {
    let workspace = Workspace::new();
    let mut store = workspace.store();
    store.record("lint", &fingerprint("reused"), used_minutes_ago(30, 1));
    store.record("lint", &fingerprint("unused"), used_minutes_ago(20, 2));
    store.record("lint", &fingerprint("recent"), used_minutes_ago(10, 3));
    store.record("test", &fingerprint("other-step"), used_minutes_ago(90, 4));
    store.save(KEEP).unwrap();

    let mut reusing = workspace.store();
    reusing.touch("lint", &fingerprint("reused"));
    reusing.save(2).unwrap();

    assert_eq!(saved_result(&workspace, "lint", "unused"), None);
    for (step, key) in [
        ("lint", "reused"),
        ("lint", "recent"),
        ("test", "other-step"),
    ] {
        assert_eq!(
            saved_result(&workspace, step, key),
            Some(StepOutcome::Pass),
            "{step} {key}"
        );
    }
}

#[test]
fn finishing_a_run_applies_the_limit_to_each_step() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let mut store = workspace.store();
    store.record("lint", &fingerprint("old"), used_minutes_ago(30, 1));
    store.record("test", &fingerprint("old"), used_minutes_ago(30, 2));
    store.save(KEEP).unwrap();

    let run = store
        .begin_run("lint", &worktree, Some(&fingerprint("new")))
        .unwrap();
    store
        .finish_run(&run, &finished(RunEnding::Pass, "new"), 1)
        .unwrap();

    assert_eq!(saved_result(&workspace, "lint", "old"), None);
    assert_eq!(
        saved_result(&workspace, "lint", "new"),
        Some(StepOutcome::Pass)
    );
    assert_eq!(
        saved_result(&workspace, "test", "old"),
        Some(StepOutcome::Pass)
    );
}

#[test]
fn touching_a_result_does_not_change_or_restore_it() {
    let workspace = Workspace::new();
    let mut stale = workspace.store();
    stale.record("lint", &fingerprint("a"), used_minutes_ago(30, 1));
    stale.record("lint", &fingerprint("b"), used_minutes_ago(30, 2));
    stale.save(KEEP).unwrap();
    let mut other = workspace.store();
    other.record("lint", &fingerprint("a"), used_minutes_ago(5, 3));
    other.save(1).unwrap();

    stale.touch("lint", &fingerprint("a"));
    stale.touch("lint", &fingerprint("b"));
    stale.save(KEEP).unwrap();

    let reloaded = workspace.store();
    let record = reloaded.latest("lint", &fingerprint("a")).unwrap();
    assert_eq!(record.completion_order, 3);
    assert!(record.last_used_at > Utc::now() - TimeDelta::minutes(4));
    assert_eq!(reloaded.latest("lint", &fingerprint("b")), None);
}

#[test]
fn unreadable_file_means_no_results() {
    for content in [
        "{ not json",
        "[]",
        r#"{"version": "one"}"#,
        r#"{"version": 1, "steps": 7}"#,
    ] {
        let workspace = Workspace::new();
        let worktree = workspace.worktree("main");
        workspace.write_results(content);
        let mut store = workspace.store();
        assert_eq!(store.latest("lint", &fingerprint("a")), None, "{content}");
        assert_eq!(store.last_run("lint", &worktree), None, "{content}");

        run_step(&mut store, "lint", &worktree, "a", RunEnding::Pass);

        assert_eq!(
            saved_result(&workspace, "lint", "a"),
            Some(StepOutcome::Pass),
            "{content}"
        );
        let set_aside = workspace.state_files_starting_with("step-results.unreadable-");
        assert_eq!(set_aside.len(), 1, "{content}");
        assert_eq!(fs::read_to_string(&set_aside[0]).unwrap(), content);
    }
}

#[test]
fn file_from_a_newer_version_is_left_alone() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let newer = json!({
        "version": 2,
        "steps": {"lint": {"tree-a": {"result": "pass"}}},
        "added_later": true
    })
    .to_string();
    workspace.write_results(&newer);
    let mut store = workspace.store();
    assert_eq!(store.latest("lint", &fingerprint("a")), None);

    run_step(&mut store, "lint", &worktree, "a", RunEnding::Fail);

    assert_eq!(fs::read_to_string(workspace.results_path()).unwrap(), newer);
    assert_eq!(
        workspace.state_files_starting_with("step-results.v1.json"),
        [workspace
            .results_path()
            .with_file_name("step-results.v1.json")]
    );
    assert_eq!(
        saved_result(&workspace, "lint", "a"),
        Some(StepOutcome::Fail)
    );
    assert_eq!(
        saved_last_run(&workspace, "lint", &worktree),
        Some(LastRunOutcome::Fail)
    );
}

#[test]
fn start_invalidates_previous_local_output_evidence_before_execution() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let mut store = workspace.store();
    run_step(&mut store, "install", &worktree, "a", RunEnding::Pass);
    assert_eq!(
        saved_last_run(&workspace, "install", &worktree),
        Some(LastRunOutcome::Pass)
    );

    let run = store
        .begin_run("install", &worktree, Some(&fingerprint("a")))
        .unwrap();

    let reloaded = workspace.store();
    let last_run = reloaded.last_run("install", &worktree).unwrap();
    assert_eq!(last_run.outcome, LastRunOutcome::Running);
    assert_eq!(last_run.fingerprint, Some(fingerprint("a")));
    assert_eq!(last_run, run.last_run());
    assert_eq!(store.last_run("install", &worktree), Some(last_run));
}

#[test]
fn start_that_cannot_be_saved_is_an_error() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    fs::write(workspace.folder("state"), "a file where a folder belongs").unwrap();
    let mut store = workspace.store();

    let error = store
        .begin_run("install", &worktree, Some(&fingerprint("a")))
        .unwrap_err()
        .to_string();

    assert_cannot_save(&workspace, &error);
}

#[test]
fn end_and_unsaved_changes_that_cannot_be_saved_are_errors() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let mut store = workspace.store();
    let run = store
        .begin_run("install", &worktree, Some(&fingerprint("a")))
        .unwrap();
    fs::remove_file(workspace.results_path()).expect("the start was saved");
    fs::create_dir(workspace.results_path()).unwrap();

    let finish_error = store
        .finish_run(&run, &finished(RunEnding::Fail, "a"), KEEP)
        .unwrap_err()
        .to_string();
    store.record("lint", &fingerprint("a"), result(StepOutcome::Fail, 1));
    let save_error = store.save(KEEP).unwrap_err().to_string();

    assert_cannot_save(&workspace, &finish_error);
    assert_cannot_save(&workspace, &save_error);
}

#[test]
fn retried_pass_does_not_replace_a_newer_failure() {
    for clock_is_behind in [false, true] {
        let workspace = Workspace::new();
        if clock_is_behind {
            workspace.put_sequence_ahead_of_the_clock();
        }
        let passing = workspace.worktree("passing");
        let failing = workspace.worktree("failing");
        let mut store = workspace.store();
        let run = store
            .begin_run("install", &passing, Some(&fingerprint("a")))
            .unwrap();
        let passed = finished(RunEnding::Pass, "a");
        workspace.while_nothing_can_be_saved(|| {
            store.finish_run(&run, &passed, KEEP).unwrap_err();
        });
        run_step(
            &mut workspace.store(),
            "install",
            &failing,
            "a",
            RunEnding::Fail,
        );

        let outcome = store.finish_run(&run, &passed, KEEP).unwrap();

        assert_eq!(outcome, LastRunOutcome::Pass);
        assert_eq!(
            saved_result(&workspace, "install", "a"),
            Some(StepOutcome::Fail),
            "clock is behind: {clock_is_behind}"
        );
        assert_eq!(
            store.latest("install", &fingerprint("a")).unwrap().result,
            StepOutcome::Fail
        );
        assert_eq!(
            saved_last_run(&workspace, "install", &passing),
            Some(LastRunOutcome::Pass)
        );
    }
}

#[test]
fn pass_that_waited_for_the_lock_does_not_replace_a_newer_failure() {
    for clock_is_behind in [false, true] {
        let workspace = Workspace::new();
        if clock_is_behind {
            workspace.put_sequence_ahead_of_the_clock();
        }
        let mut quick = workspace.store();
        let quick_run = quick
            .begin_run(
                "install",
                &workspace.worktree("failing"),
                Some(&fingerprint("a")),
            )
            .unwrap();
        let mut waiting = workspace.store();
        let waiting_run = waiting
            .begin_run(
                "install",
                &workspace.worktree("passing"),
                Some(&fingerprint("a")),
            )
            .unwrap();
        let earlier = waiting
            .begin_run(
                "lint",
                &workspace.worktree("passing"),
                Some(&fingerprint("a")),
            )
            .unwrap();
        let passed = finished(RunEnding::Pass, "a");

        waiting.complete_run(&earlier, &passed).unwrap();
        waiting.complete_run(&waiting_run, &passed).unwrap();
        quick
            .finish_run(&quick_run, &finished(RunEnding::Fail, "a"), KEEP)
            .unwrap();
        waiting.finish_run(&waiting_run, &passed, KEEP).unwrap();

        assert_eq!(
            saved_result(&workspace, "install", "a"),
            Some(StepOutcome::Fail),
            "clock is behind: {clock_is_behind}"
        );
    }
}

#[test]
fn failure_that_waited_for_the_lock_is_not_hidden_by_an_older_pass() {
    let workspace = Workspace::new();
    workspace.put_sequence_ahead_of_the_clock();
    let mut failing = workspace.store();
    let failing_run = failing
        .begin_run(
            "install",
            &workspace.worktree("failing"),
            Some(&fingerprint("a")),
        )
        .unwrap();
    let mut passing = workspace.store();
    let earlier = passing
        .begin_run(
            "lint",
            &workspace.worktree("passing"),
            Some(&fingerprint("a")),
        )
        .unwrap();
    let passing_run = passing
        .begin_run(
            "install",
            &workspace.worktree("passing"),
            Some(&fingerprint("a")),
        )
        .unwrap();
    let passed = finished(RunEnding::Pass, "a");
    let failed = finished(RunEnding::Fail, "a");

    passing.complete_run(&earlier, &passed).unwrap();
    passing.complete_run(&passing_run, &passed).unwrap();
    failing.complete_run(&failing_run, &failed).unwrap();
    passing.finish_run(&passing_run, &passed, KEEP).unwrap();
    failing.finish_run(&failing_run, &failed, KEEP).unwrap();

    assert_eq!(
        saved_result(&workspace, "install", "a"),
        Some(StepOutcome::Fail)
    );
}

#[test]
fn retried_failure_does_not_replace_a_newer_pass() {
    let workspace = Workspace::new();
    let failing = workspace.worktree("failing");
    let mut store = workspace.store();
    let run = store
        .begin_run("install", &failing, Some(&fingerprint("a")))
        .unwrap();
    let failed = finished(RunEnding::Fail, "a");
    workspace.while_nothing_can_be_saved(|| {
        store.finish_run(&run, &failed, KEEP).unwrap_err();
    });
    run_step(
        &mut workspace.store(),
        "install",
        &workspace.worktree("passing"),
        "a",
        RunEnding::Pass,
    );

    store.finish_run(&run, &failed, KEEP).unwrap();

    assert_eq!(
        saved_result(&workspace, "install", "a"),
        Some(StepOutcome::Pass)
    );
    assert_eq!(
        saved_last_run(&workspace, "install", &failing),
        Some(LastRunOutcome::Fail)
    );
}

#[test]
fn end_that_could_not_be_saved_counts_at_once_and_is_saved_later() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let mut store = workspace.store();
    run_step(&mut store, "install", &worktree, "a", RunEnding::Pass);
    let run = store
        .begin_run("install", &worktree, Some(&fingerprint("a")))
        .unwrap();
    let failed = finished(RunEnding::Fail, "a");

    workspace.while_nothing_can_be_saved(|| {
        store.finish_run(&run, &failed, KEEP).unwrap_err();
        store.finish_run(&run, &failed, KEEP).unwrap_err();
    });

    let unsaved = store.latest("install", &fingerprint("a")).cloned().unwrap();
    assert_eq!(unsaved.result, StepOutcome::Fail);
    assert_eq!(
        store.last_run("install", &worktree).unwrap().outcome,
        LastRunOutcome::Fail
    );
    assert_eq!(
        saved_result(&workspace, "install", "a"),
        Some(StepOutcome::Pass)
    );
    store.refresh();
    assert_eq!(store.latest("install", &fingerprint("a")), Some(&unsaved));

    store.begin_run("lint", &worktree, None).unwrap();

    assert_eq!(
        workspace.store().latest("install", &fingerprint("a")),
        Some(&unsaved)
    );
    assert_eq!(
        saved_last_run(&workspace, "install", &worktree),
        Some(LastRunOutcome::Fail)
    );
}

#[test]
fn retry_after_the_end_was_saved_does_not_count_as_a_new_result() {
    let workspace = Workspace::new();
    let mut store = workspace.store();
    let run = store
        .begin_run(
            "install",
            &workspace.worktree("passing"),
            Some(&fingerprint("a")),
        )
        .unwrap();
    let passed = finished(RunEnding::Pass, "a");
    store.finish_run(&run, &passed, KEEP).unwrap();
    run_step(
        &mut workspace.store(),
        "install",
        &workspace.worktree("failing"),
        "a",
        RunEnding::Fail,
    );

    store.finish_run(&run, &passed, KEEP).unwrap();

    assert_eq!(
        saved_result(&workspace, "install", "a"),
        Some(StepOutcome::Fail)
    );
}

#[test]
fn start_is_an_error_when_no_order_is_left() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let full = json!({"version": 1, "sequence": u64::MAX, "steps": {}, "last_runs": {}});
    workspace.write_results(&full.to_string());

    let error = workspace
        .store()
        .begin_run("install", &worktree, None)
        .unwrap_err()
        .to_string();

    assert_cannot_save(&workspace, &error);
    assert!(
        error.contains("its event numbers are used up, so remove it to start again"),
        "{error}"
    );
    assert_eq!(workspace.saved_json(), full);
}

#[test]
fn start_replaces_a_last_run_that_is_ahead_of_the_saved_sequence() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    run_step(
        &mut workspace.store(),
        "install",
        &worktree,
        "a",
        RunEnding::Pass,
    );
    let ahead = (Utc::now() + TimeDelta::days(1)).timestamp_micros() as u64;
    let mut damaged = workspace.saved_json();
    damaged.as_object_mut().unwrap().remove("sequence");
    damaged["last_runs"]["install"][worktree.path().to_string_lossy().as_ref()]["event_order"] =
        json!(ahead);
    workspace.write_results(&damaged.to_string());

    let run = workspace
        .store()
        .begin_run("install", &worktree, Some(&fingerprint("a")))
        .unwrap();

    assert_eq!(run.last_run().event_order, ahead + 1);
    assert_eq!(
        saved_last_run(&workspace, "install", &worktree),
        Some(LastRunOutcome::Running)
    );
}

#[cfg(unix)]
#[test]
fn folder_that_cannot_be_flushed_does_not_stop_a_run() {
    use std::os::unix::fs::PermissionsExt;

    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let state_folder = workspace.folder("state");
    fs::create_dir(&state_folder).unwrap();
    fs::set_permissions(&state_folder, fs::Permissions::from_mode(0o300)).unwrap();

    let started = workspace.store().begin_run("install", &worktree, None);

    fs::set_permissions(&state_folder, fs::Permissions::from_mode(0o700)).unwrap();
    started.unwrap();
    assert_eq!(
        saved_last_run(&workspace, "install", &worktree),
        Some(LastRunOutcome::Running)
    );
}

#[test]
fn refresh_reads_other_saves_and_keeps_unsaved_changes() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let mut waiting = workspace.store();
    run_step(&mut waiting, "install", &worktree, "a", RunEnding::Pass);
    let unsaved = waiting.next_order().unwrap();
    waiting.record(
        "lint",
        &fingerprint("b"),
        result(StepOutcome::Pass, unsaved),
    );
    run_step(
        &mut workspace.store(),
        "install",
        &worktree,
        "a",
        RunEnding::Fail,
    );

    waiting.refresh();

    let install = waiting.latest("install", &fingerprint("a")).unwrap();
    assert_eq!(install.result, StepOutcome::Fail);
    assert_eq!(
        waiting.last_run("install", &worktree).unwrap().outcome,
        LastRunOutcome::Fail
    );
    let lint = waiting.latest("lint", &fingerprint("b")).unwrap();
    assert_eq!(lint.completion_order, unsaved);
    assert_eq!(saved_result(&workspace, "lint", "b"), None);

    waiting.save(KEEP).unwrap();
    assert_eq!(
        saved_result(&workspace, "lint", "b"),
        Some(StepOutcome::Pass)
    );
    assert_eq!(
        saved_result(&workspace, "install", "a"),
        Some(StepOutcome::Fail)
    );
}

#[test]
fn results_that_cannot_be_read_are_not_replaced() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    fs::create_dir_all(workspace.results_path().join("nested")).unwrap();
    let mut store = workspace.store();

    assert!(store.begin_run("install", &worktree, None).is_err());

    assert!(workspace.results_path().join("nested").is_dir());
}

#[test]
fn crash_between_start_and_finish_keeps_unfinished_state() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let mut crashed = workspace.store();
    run_step(&mut crashed, "install", &worktree, "a", RunEnding::Pass);
    crashed
        .begin_run("install", &worktree, Some(&fingerprint("a")))
        .unwrap();
    drop(crashed);

    let mut next = workspace.store();
    run_step(&mut next, "lint", &worktree, "a", RunEnding::Pass);

    assert_eq!(
        saved_last_run(&workspace, "install", &worktree),
        Some(LastRunOutcome::Running)
    );
    assert_eq!(
        saved_result(&workspace, "install", "a"),
        Some(StepOutcome::Pass)
    );
}

#[test]
fn late_finish_cannot_overwrite_newer_run_state() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let mut first = workspace.store();
    let mut second = workspace.store();
    let first_run = first
        .begin_run("install", &worktree, Some(&fingerprint("a")))
        .unwrap();
    let second_run = second
        .begin_run("install", &worktree, Some(&fingerprint("b")))
        .unwrap();

    let outcome = first
        .finish_run(&first_run, &finished(RunEnding::Pass, "a"), KEEP)
        .unwrap();

    assert_eq!(outcome, LastRunOutcome::Pass);
    assert_eq!(
        workspace.store().last_run("install", &worktree),
        Some(second_run.last_run())
    );
    assert_eq!(
        saved_result(&workspace, "install", "a"),
        Some(StepOutcome::Pass)
    );

    second
        .finish_run(&second_run, &finished(RunEnding::Fail, "b"), KEEP)
        .unwrap();
    assert_eq!(
        saved_last_run(&workspace, "install", &worktree),
        Some(LastRunOutcome::Fail)
    );
}

#[test]
fn late_finish_still_replaces_an_older_completed_result() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    let mut slow = workspace.store();
    let slow_run = slow
        .begin_run("install", &worktree, Some(&fingerprint("a")))
        .unwrap();
    run_step(
        &mut workspace.store(),
        "install",
        &worktree,
        "a",
        RunEnding::Pass,
    );

    slow.finish_run(&slow_run, &finished(RunEnding::Fail, "a"), KEEP)
        .unwrap();

    assert_eq!(
        saved_result(&workspace, "install", "a"),
        Some(StepOutcome::Fail)
    );
    assert_eq!(
        saved_last_run(&workspace, "install", &worktree),
        Some(LastRunOutcome::Pass)
    );
}

#[test]
fn recreated_worktree_at_same_path_has_no_old_local_evidence() {
    let workspace = Workspace::new();
    let old = workspace.worktree("feature");
    let mut store = workspace.store();
    run_step(&mut store, "install", &old, "a", RunEnding::Pass);
    let unfinished = store
        .begin_run("build", &old, Some(&fingerprint("b")))
        .unwrap();
    assert_eq!(
        saved_last_run(&workspace, "install", &old),
        Some(LastRunOutcome::Pass)
    );
    replace_folder(
        &workspace.folder("feature"),
        &workspace.folder("moved-away"),
    );
    let new = workspace.worktree("feature");

    assert_eq!(old.path(), new.path());
    assert_eq!(saved_last_run(&workspace, "install", &new), None);

    store
        .finish_run(&unfinished, &finished(RunEnding::Pass, "b"), KEEP)
        .unwrap();
    assert_eq!(saved_last_run(&workspace, "build", &new), None);
    assert_eq!(workspace.saved_json()["last_runs"], json!({}));
    assert_eq!(
        saved_result(&workspace, "install", "a"),
        Some(StepOutcome::Pass)
    );
}

#[test]
fn changed_fingerprint_during_run_does_not_become_valid_success() {
    let known = |name: &str| Some(fingerprint(name));
    for (before, after) in [
        (known("a"), known("b")),
        (known("a"), None),
        (None, known("a")),
        (None, None),
    ] {
        let workspace = Workspace::new();
        let worktree = workspace.worktree("main");
        let mut store = workspace.store();
        let run = store
            .begin_run("install", &worktree, before.as_ref())
            .unwrap();
        let passed = FinishedRun {
            fingerprint_after: after.clone(),
            ..finished(RunEnding::Pass, "a")
        };

        let outcome = store.finish_run(&run, &passed, KEEP).unwrap();

        let case = format!("{before:?} {after:?}");
        assert_eq!(outcome, LastRunOutcome::Unverified, "{case}");
        assert_eq!(
            saved_last_run(&workspace, "install", &worktree),
            Some(LastRunOutcome::Unverified),
            "{case}"
        );
        assert_eq!(saved_result(&workspace, "install", "a"), None, "{case}");
        assert_eq!(saved_result(&workspace, "install", "b"), None, "{case}");
    }
}

#[test]
fn failure_with_changed_inputs_counts_against_the_starting_fingerprint() {
    for after in [Some(fingerprint("b")), None] {
        let workspace = Workspace::new();
        let worktree = workspace.worktree("main");
        let mut store = workspace.store();
        run_step(&mut store, "install", &worktree, "a", RunEnding::Pass);

        let run = store
            .begin_run("install", &worktree, Some(&fingerprint("a")))
            .unwrap();
        let failed = FinishedRun {
            fingerprint_after: after.clone(),
            ..finished(RunEnding::Fail, "a")
        };
        let outcome = store.finish_run(&run, &failed, KEEP).unwrap();

        assert_eq!(outcome, LastRunOutcome::Unverified, "{after:?}");
        assert_eq!(
            saved_last_run(&workspace, "install", &worktree),
            Some(LastRunOutcome::Unverified),
            "{after:?}"
        );
        assert_eq!(
            saved_result(&workspace, "install", "a"),
            Some(StepOutcome::Fail),
            "{after:?}"
        );
        assert_eq!(saved_result(&workspace, "install", "b"), None, "{after:?}");
    }
}

#[test]
fn saved_file_holds_only_the_documented_fields() {
    let workspace = Workspace::new();
    let worktree = workspace.worktree("main");
    run_step(
        &mut workspace.store(),
        "lint",
        &worktree,
        "a",
        RunEnding::Pass,
    );

    let saved = workspace.saved_json();
    let field_names = |value: &Value| -> Vec<String> {
        let mut names: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
        names.sort();
        names
    };
    let record = &saved["steps"]["lint"]["tree-a"];
    let last_run = &saved["last_runs"]["lint"][worktree.path().to_string_lossy().as_ref()];

    assert_eq!(
        field_names(&saved),
        ["last_runs", "sequence", "steps", "version"]
    );
    assert_eq!(saved["version"], 1);
    assert_eq!(
        field_names(record),
        [
            "completion_order",
            "duration_ms",
            "exit_code",
            "last_used_at",
            "recorded_at",
            "result"
        ]
    );
    assert_eq!(record["result"], "pass");
    assert_eq!(
        field_names(last_run),
        [
            "event_order",
            "fingerprint",
            "outcome",
            "run_id",
            "started_at",
            "updated_at",
            "worktree_instance"
        ]
    );
    assert_eq!(last_run["outcome"], "pass");
}

#[test]
fn changed_files_are_kept_only_for_an_unverified_run() {
    let files = |digest: &str| {
        std::collections::BTreeMap::from([("stamp.txt".to_string(), digest.to_string())])
    };
    let changed = ChangedFiles::between(&files("1"), &files("2"), 3);
    assert!(changed.is_some());
    for (after, expected) in [("b", changed.clone()), ("a", None)] {
        let workspace = Workspace::new();
        let worktree = workspace.worktree("main");
        let mut store = workspace.store();
        let run = store
            .begin_run("install", &worktree, Some(&fingerprint("a")))
            .unwrap();
        let passed = FinishedRun {
            changed_files: changed.clone(),
            ..finished(RunEnding::Pass, after)
        };

        store.finish_run(&run, &passed, KEEP).unwrap();

        let store = workspace.store();
        let last_run = store.last_run("install", &worktree).unwrap();
        assert_eq!(last_run.changed_files, expected);
    }
}
