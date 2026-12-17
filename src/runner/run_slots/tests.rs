use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::config::{
    ByteSize, DiskFloorConfig, LoadLimitConfig, ResourceLimitAction, RunSlotsSettings, SlotWeight,
    SlotWeightKeyword, TimeoutValue,
};

struct SequenceProbe {
    disk_values: Mutex<VecDeque<io::Result<u64>>>,
    load_values: Mutex<VecDeque<io::Result<f64>>>,
    default_disk: u64,
    default_load: f64,
}

impl SequenceProbe {
    fn healthy() -> Self {
        Self {
            disk_values: Mutex::new(VecDeque::new()),
            load_values: Mutex::new(VecDeque::new()),
            default_disk: 100 * 1_073_741_824,
            default_load: 0.5,
        }
    }

    fn with_disk_sequence(values: Vec<io::Result<u64>>, default_disk: u64) -> Self {
        Self {
            disk_values: Mutex::new(values.into()),
            load_values: Mutex::new(VecDeque::new()),
            default_disk,
            default_load: 0.5,
        }
    }

    fn with_load_sequence(values: Vec<io::Result<f64>>, default_load: f64) -> Self {
        Self {
            disk_values: Mutex::new(VecDeque::new()),
            load_values: Mutex::new(values.into()),
            default_disk: 100 * 1_073_741_824,
            default_load,
        }
    }
}

impl ResourceProbe for SequenceProbe {
    fn free_disk_bytes(&self, _path: &Path) -> io::Result<u64> {
        let mut q = self.disk_values.lock().unwrap();
        q.pop_front().unwrap_or(Ok(self.default_disk))
    }

    fn load_average_1m(&self) -> io::Result<f64> {
        let mut q = self.load_values.lock().unwrap();
        q.pop_front().unwrap_or(Ok(self.default_load))
    }
}

fn base_policy(dir: &Path, budget: Option<u32>) -> RunSlotsPolicy {
    RunSlotsPolicy {
        slots_dir: dir.to_path_buf(),
        budget,
        wait_timeout: Some(Duration::from_secs(5)),
        disk: None,
        load: None,
        default_weight: SlotWeight::Units(1),
        poll_interval: Duration::from_millis(10),
    }
}

fn make_request(step: &str, weight: Option<SlotWeight>, root: &Path) -> SlotRequest {
    SlotRequest {
        step: step.to_string(),
        workflow: "gate".to_string(),
        worktree: root.to_path_buf(),
        weight,
    }
}

#[test]
fn acquires_and_releases_weighted_slots_and_tracks_active_metadata() {
    let temp = TempDir::new().unwrap();
    let policy = base_policy(temp.path(), Some(4));
    let probe = SequenceProbe::healthy();
    let never_cancel = || false;

    let req1 = make_request("build", Some(SlotWeight::Units(2)), temp.path());
    let SlotAcquireOutcome::Acquired(Some(guard1)) =
        acquire_for_step_with_probe(&policy, &req1, &probe, &never_cancel, None).unwrap()
    else {
        panic!("expected slot guard");
    };
    assert_eq!(guard1.weight(), 2);
    assert_eq!(guard1.slot_indices(), vec![0, 1]);

    let active = inspect_active_slots(temp.path(), 4).unwrap();
    assert_eq!(active.len(), 2);
    assert_eq!(active[0].1.as_ref().unwrap().step, "build");

    let req2 = make_request("lint", Some(SlotWeight::Units(2)), temp.path());
    let SlotAcquireOutcome::Acquired(Some(guard2)) =
        acquire_for_step_with_probe(&policy, &req2, &probe, &never_cancel, None).unwrap()
    else {
        panic!("expected second slot guard");
    };
    assert_eq!(guard2.slot_indices(), vec![2, 3]);

    drop(guard1);
    let active_after_drop = inspect_active_slots(temp.path(), 4).unwrap();
    assert_eq!(active_after_drop.len(), 2);
    assert_eq!(active_after_drop[0].0, 2);

    drop(guard2);
    assert!(inspect_active_slots(temp.path(), 4).unwrap().is_empty());
}

#[test]
fn zero_weight_bypasses_slot_budget_and_excess_weight_clamps_to_budget() {
    let temp = TempDir::new().unwrap();
    let policy = base_policy(temp.path(), Some(3));
    let probe = SequenceProbe::healthy();
    let never_cancel = || false;

    let heavy_req = make_request("full-suite", Some(SlotWeight::Units(10)), temp.path());
    let SlotAcquireOutcome::Acquired(Some(heavy_guard)) =
        acquire_for_step_with_probe(&policy, &heavy_req, &probe, &never_cancel, None).unwrap()
    else {
        panic!("expected full budget guard");
    };
    assert_eq!(heavy_guard.weight(), 3);

    let zero_req = make_request("meta-check", Some(SlotWeight::Units(0)), temp.path());
    let SlotAcquireOutcome::Acquired(zero_guard) =
        acquire_for_step_with_probe(&policy, &zero_req, &probe, &never_cancel, None).unwrap()
    else {
        panic!("expected zero-weight acquisition to succeed immediately");
    };
    assert!(zero_guard.is_none());

    drop(heavy_guard);

    let all_req = make_request(
        "all-budget",
        Some(SlotWeight::Keyword(SlotWeightKeyword::All)),
        temp.path(),
    );
    let SlotAcquireOutcome::Acquired(Some(all_guard)) =
        acquire_for_step_with_probe(&policy, &all_req, &probe, &never_cancel, None).unwrap()
    else {
        panic!("expected 'all' weight guard");
    };
    assert_eq!(all_guard.weight(), 3);
}

#[test]
fn concurrent_weighted_threads_never_exceed_budget() {
    let temp = TempDir::new().unwrap();
    let budget: u32 = 4;
    let policy = Arc::new(base_policy(temp.path(), Some(budget)));
    let active_weight = Arc::new(AtomicU32::new(0));
    let peak_weight = Arc::new(AtomicU32::new(0));

    let weights = [4u32, 2, 2, 1, 3, 1, 2, 4, 1, 2];
    let mut handles = Vec::new();

    for (idx, weight) in weights.into_iter().enumerate() {
        let policy = Arc::clone(&policy);
        let active_weight = Arc::clone(&active_weight);
        let peak_weight = Arc::clone(&peak_weight);
        let root = temp.path().to_path_buf();

        handles.push(std::thread::spawn(move || {
            let probe = SequenceProbe::healthy();
            let req = make_request(
                &format!("step-{idx}"),
                Some(SlotWeight::Units(weight)),
                &root,
            );
            let SlotAcquireOutcome::Acquired(Some(_guard)) =
                acquire_for_step_with_probe(&policy, &req, &probe, &|| false, None).unwrap()
            else {
                panic!("expected guard");
            };

            let now = active_weight.fetch_add(weight, Ordering::SeqCst) + weight;
            peak_weight.fetch_max(now, Ordering::SeqCst);
            assert!(
                now <= budget,
                "active weight {now} exceeded configured budget {budget}"
            );

            std::thread::sleep(Duration::from_millis(25));
            active_weight.fetch_sub(weight, Ordering::SeqCst);
        }));
    }

    for handle in handles {
        handle.join().unwrap();
    }

    assert_eq!(active_weight.load(Ordering::SeqCst), 0);
    assert!(peak_weight.load(Ordering::SeqCst) <= budget);
    assert!(peak_weight.load(Ordering::SeqCst) >= 2);
}

#[test]
fn wait_timeout_zero_and_positive_report_holders_and_block() {
    let temp = TempDir::new().unwrap();
    let policy_hold = base_policy(temp.path(), Some(2));
    let probe = SequenceProbe::healthy();

    let hold_req = make_request("heavy-tests", Some(SlotWeight::Units(2)), temp.path());
    let SlotAcquireOutcome::Acquired(Some(_guard)) =
        acquire_for_step_with_probe(&policy_hold, &hold_req, &probe, &|| false, None).unwrap()
    else {
        panic!("expected holder guard");
    };

    let mut immediate_policy = base_policy(temp.path(), Some(2));
    immediate_policy.wait_timeout = Some(Duration::ZERO);
    let req_zero = make_request("other", Some(SlotWeight::Units(1)), temp.path());
    let err_zero =
        acquire_for_step_with_probe(&immediate_policy, &req_zero, &probe, &|| false, None)
            .err()
            .unwrap();
    let msg_zero = err_zero.to_string();
    assert!(msg_zero.contains("heavy-tests"), "got: {msg_zero}");
    assert!(msg_zero.contains("wait_timeout is 0"), "got: {msg_zero}");

    let mut short_policy = base_policy(temp.path(), Some(2));
    short_policy.wait_timeout = Some(Duration::from_millis(60));
    let events: Arc<Mutex<Vec<SlotWaitEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    let cb: WaitStatusCallback = Arc::new(move |ev| {
        events_cb.lock().unwrap().push(ev.clone());
    });

    let req_wait = make_request("waiting-step", Some(SlotWeight::Units(1)), temp.path());
    let err_wait =
        acquire_for_step_with_probe(&short_policy, &req_wait, &probe, &|| false, Some(&cb))
            .err()
            .unwrap();
    let msg_wait = err_wait.to_string();
    assert!(msg_wait.contains("timed out"), "got: {msg_wait}");
    assert!(msg_wait.contains("heavy-tests"), "got: {msg_wait}");

    let recorded = events.lock().unwrap();
    assert!(!recorded.is_empty(), "expected at least one waiting event");
    match &recorded[0] {
        SlotWaitEvent::Waiting(status) => {
            assert_eq!(status.step, "waiting-step");
            assert_eq!(status.reason.category(), "slots");
            let text = status.message();
            assert!(text.contains("Waiting for 1/2 run slot"), "got: {text}");
            assert!(text.contains("heavy-tests"), "got: {text}");
        }
        other => panic!("expected Waiting event, got {other:?}"),
    }
}

#[test]
fn stale_waiter_and_stale_meta_files_do_not_block_acquisition() {
    let temp = TempDir::new().unwrap();
    let waiters_dir = temp.path().join("waiters");
    std::fs::create_dir_all(&waiters_dir).unwrap();
    std::fs::write(
        waiters_dir.join("w-00000000000000000001-99999-000000-deadbeef.lock"),
        "",
    )
    .unwrap();
    std::fs::write(
        temp.path().join("slot-0.meta"),
        r#"{"holder_id":"dead","pid":99999,"workflow":"old","step":"crashed","weight":1,"started_at":"2026-01-01T00:00:00Z","worktree":"/tmp"}"#,
    )
    .unwrap();

    let policy = base_policy(temp.path(), Some(2));
    let probe = SequenceProbe::healthy();
    let req = make_request("fresh-step", Some(SlotWeight::Units(2)), temp.path());

    let SlotAcquireOutcome::Acquired(Some(guard)) =
        acquire_for_step_with_probe(&policy, &req, &probe, &|| false, None).unwrap()
    else {
        panic!("expected acquisition past stale files");
    };
    assert_eq!(guard.weight(), 2);
    assert!(
        !waiters_dir
            .join("w-00000000000000000001-99999-000000-deadbeef.lock")
            .exists(),
        "stale waiter lock should be removed automatically"
    );
}

#[test]
fn disk_floor_refuses_or_delays_as_configured() {
    let temp = TempDir::new().unwrap();
    let mut refuse_policy = base_policy(temp.path(), None);
    refuse_policy.disk = Some(ResolvedDiskFloor {
        min_free_bytes: 10 * 1_073_741_824,
        path: PathBuf::from("/workspace"),
        action: ResourceLimitAction::Refuse,
    });
    let low_disk =
        SequenceProbe::with_disk_sequence(vec![Ok(2 * 1_073_741_824)], 2 * 1_073_741_824);
    let req = make_request("build", None, temp.path());

    let err = acquire_for_step_with_probe(&refuse_policy, &req, &low_disk, &|| false, None)
        .err()
        .unwrap();
    let msg = err.to_string();
    assert!(msg.contains("free disk space"), "got: {msg}");
    assert!(msg.contains("2.0 GiB"), "got: {msg}");
    assert!(msg.contains("10.0 GiB"), "got: {msg}");

    let mut delay_policy = base_policy(temp.path(), None);
    delay_policy.disk = Some(ResolvedDiskFloor {
        min_free_bytes: 10 * 1_073_741_824,
        path: PathBuf::from("/workspace"),
        action: ResourceLimitAction::Delay,
    });
    let recovering_disk = SequenceProbe::with_disk_sequence(
        vec![Ok(3 * 1_073_741_824), Ok(5 * 1_073_741_824)],
        15 * 1_073_741_824,
    );
    let events: Arc<Mutex<Vec<SlotWaitEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    let cb: WaitStatusCallback = Arc::new(move |ev| {
        events_cb.lock().unwrap().push(ev.clone());
    });

    let outcome =
        acquire_for_step_with_probe(&delay_policy, &req, &recovering_disk, &|| false, Some(&cb))
            .unwrap();
    assert!(matches!(outcome, SlotAcquireOutcome::Acquired(None)));
    let recorded = events.lock().unwrap();
    assert!(recorded.iter().any(|ev| matches!(
        ev,
        SlotWaitEvent::Waiting(s) if s.reason.category() == "disk_floor" && s.message().contains("free disk space")
    )));
    assert!(recorded
        .iter()
        .any(|ev| matches!(ev, SlotWaitEvent::Ready { .. })));

    let mut timeout_policy = delay_policy;
    timeout_policy.wait_timeout = Some(Duration::from_millis(40));
    let stuck_disk = SequenceProbe::with_disk_sequence(vec![], 1024);
    let timeout_err =
        acquire_for_step_with_probe(&timeout_policy, &req, &stuck_disk, &|| false, None)
            .err()
            .unwrap();
    assert!(timeout_err.to_string().contains("timed out"));
    assert!(timeout_err.to_string().contains("free disk space"));
}

#[test]
fn load_limit_refuses_or_delays_as_configured() {
    let temp = TempDir::new().unwrap();
    let mut refuse_policy = base_policy(temp.path(), None);
    refuse_policy.load = Some(ResolvedLoadLimit {
        max: 4.0,
        action: ResourceLimitAction::Refuse,
    });
    let high_load = SequenceProbe::with_load_sequence(vec![Ok(9.25)], 9.25);
    let req = make_request("test", None, temp.path());

    let err = acquire_for_step_with_probe(&refuse_policy, &req, &high_load, &|| false, None)
        .err()
        .unwrap();
    let msg = err.to_string();
    assert!(msg.contains("system load average"), "got: {msg}");
    assert!(msg.contains("9.25"), "got: {msg}");
    assert!(msg.contains("4.00"), "got: {msg}");

    let mut delay_policy = base_policy(temp.path(), None);
    delay_policy.load = Some(ResolvedLoadLimit {
        max: 4.0,
        action: ResourceLimitAction::Delay,
    });
    let recovering_load = SequenceProbe::with_load_sequence(vec![Ok(7.5), Ok(5.0)], 2.5);
    let events: Arc<Mutex<Vec<SlotWaitEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    let cb: WaitStatusCallback = Arc::new(move |ev| {
        events_cb.lock().unwrap().push(ev.clone());
    });

    let outcome =
        acquire_for_step_with_probe(&delay_policy, &req, &recovering_load, &|| false, Some(&cb))
            .unwrap();
    assert!(matches!(outcome, SlotAcquireOutcome::Acquired(None)));
    let recorded = events.lock().unwrap();
    assert!(recorded.iter().any(|ev| matches!(
        ev,
        SlotWaitEvent::Waiting(s) if s.reason.category() == "load_limit" && s.message().contains("system load")
    )));

    let mut timeout_policy = delay_policy;
    timeout_policy.wait_timeout = Some(Duration::from_millis(40));
    let stuck_load = SequenceProbe::with_load_sequence(vec![], 12.0);
    let timeout_err =
        acquire_for_step_with_probe(&timeout_policy, &req, &stuck_load, &|| false, None)
            .err()
            .unwrap();
    assert!(timeout_err.to_string().contains("timed out"));
    assert!(timeout_err.to_string().contains("system load"));
}

#[test]
fn cancellation_aborts_waiting_cleanly() {
    let temp = TempDir::new().unwrap();
    let policy = base_policy(temp.path(), Some(1));
    let probe = SequenceProbe::healthy();

    let hold_req = make_request("holder", Some(SlotWeight::Units(1)), temp.path());
    let SlotAcquireOutcome::Acquired(Some(_guard)) =
        acquire_for_step_with_probe(&policy, &hold_req, &probe, &|| false, None).unwrap()
    else {
        panic!("expected holder guard");
    };

    let cancelled = Arc::new(AtomicBool::new(false));
    let flag_setter = Arc::clone(&cancelled);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(35));
        flag_setter.store(true, Ordering::SeqCst);
    });

    let wait_req = make_request("waiter", Some(SlotWeight::Units(1)), temp.path());
    let outcome = acquire_for_step_with_probe(
        &policy,
        &wait_req,
        &probe,
        &|| cancelled.load(Ordering::SeqCst),
        None,
    )
    .unwrap();
    assert!(matches!(outcome, SlotAcquireOutcome::Cancelled));
}

#[test]
fn policy_from_settings_resolves_paths_and_rejects_invalid_values() {
    let temp = TempDir::new().unwrap();
    assert!(
        RunSlotsPolicy::from_settings(&RunSlotsSettings::default(), None, temp.path())
            .unwrap()
            .is_none()
    );

    let valid = RunSlotsSettings {
        budget: Some(4),
        wait_timeout: Some(TimeoutValue::Duration("2m".into())),
        disk: Some(DiskFloorConfig {
            min_free: ByteSize::Human("5GiB".into()),
            path: Some(PathBuf::from("subdir")),
            action: ResourceLimitAction::Delay,
        }),
        load: Some(LoadLimitConfig {
            max: 6.5,
            action: ResourceLimitAction::Refuse,
        }),
    };
    let policy = RunSlotsPolicy::from_settings(&valid, Some(SlotWeight::Units(2)), temp.path())
        .unwrap()
        .unwrap();
    assert_eq!(policy.budget, Some(4));
    assert_eq!(policy.wait_timeout, Some(Duration::from_secs(120)));
    assert_eq!(
        policy.disk.as_ref().unwrap().path,
        temp.path().join("subdir")
    );
    assert_eq!(policy.effective_weight(None), 2);
    assert_eq!(policy.effective_weight(Some(SlotWeight::Units(3))), 3);

    let invalid = RunSlotsSettings {
        budget: Some(0),
        ..Default::default()
    };
    assert!(matches!(
        RunSlotsPolicy::from_settings(&invalid, None, temp.path()),
        Err(BivvyError::ConfigValidationError { .. })
    ));
}

#[test]
fn system_resource_probes_succeed_on_host() {
    let temp = TempDir::new().unwrap();
    let free = free_disk_bytes(temp.path()).unwrap();
    assert!(free > 0);

    let nested_nonexistent = temp.path().join("does").join("not").join("exist");
    let free_nested = free_disk_bytes(&nested_nonexistent).unwrap();
    assert!(free_nested > 0);

    #[cfg(unix)]
    {
        let load = system_load_average().unwrap();
        assert!(load.is_finite() && load >= 0.0);
    }
}

#[test]
fn fifo_waiter_prevents_light_arrivals_from_starving_heavy_waiter() {
    let temp = TempDir::new().unwrap();
    let policy = Arc::new(base_policy(temp.path(), Some(4)));
    let probe = SequenceProbe::healthy();

    let hold_req = make_request("initial-light", Some(SlotWeight::Units(1)), temp.path());
    let SlotAcquireOutcome::Acquired(Some(initial_guard)) =
        acquire_for_step_with_probe(&policy, &hold_req, &probe, &|| false, None).unwrap()
    else {
        panic!("expected initial guard");
    };

    let order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let heavy_waiting = Arc::new(AtomicBool::new(false));

    let p_heavy = Arc::clone(&policy);
    let order_heavy = Arc::clone(&order);
    let heavy_waiting_flag = Arc::clone(&heavy_waiting);
    let root_heavy = temp.path().to_path_buf();
    let heavy_thread = std::thread::spawn(move || {
        let probe = SequenceProbe::healthy();
        let req = make_request("heavy", Some(SlotWeight::Units(4)), &root_heavy);
        let cb: WaitStatusCallback = Arc::new(move |ev| {
            if matches!(ev, SlotWaitEvent::Waiting(_)) {
                heavy_waiting_flag.store(true, Ordering::SeqCst);
            }
        });
        let SlotAcquireOutcome::Acquired(Some(_guard)) =
            acquire_for_step_with_probe(&p_heavy, &req, &probe, &|| false, Some(&cb)).unwrap()
        else {
            panic!("expected heavy guard");
        };
        order_heavy.lock().unwrap().push("heavy");
        std::thread::sleep(Duration::from_millis(30));
    });

    while !heavy_waiting.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(5));
    }

    let light_saw_queue = Arc::new(AtomicBool::new(false));
    let p_light = Arc::clone(&policy);
    let order_light = Arc::clone(&order);
    let light_queue_flag = Arc::clone(&light_saw_queue);
    let root_light = temp.path().to_path_buf();
    let light_thread = std::thread::spawn(move || {
        let probe = SequenceProbe::healthy();
        let req = make_request("late-light", Some(SlotWeight::Units(1)), &root_light);
        let cb: WaitStatusCallback = Arc::new(move |ev| {
            if let SlotWaitEvent::Waiting(status) = ev {
                if let WaitReason::Slots { queued_ahead, .. } = status.reason {
                    if queued_ahead >= 1 && status.message().contains("ahead in queue") {
                        light_queue_flag.store(true, Ordering::SeqCst);
                    }
                }
            }
        });
        let SlotAcquireOutcome::Acquired(Some(_guard)) =
            acquire_for_step_with_probe(&p_light, &req, &probe, &|| false, Some(&cb)).unwrap()
        else {
            panic!("expected light guard");
        };
        order_light.lock().unwrap().push("late-light");
    });

    let deadline = Instant::now() + Duration::from_secs(2);
    while !light_saw_queue.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        light_saw_queue.load(Ordering::SeqCst),
        "expected late light step to observe heavy waiter ahead in queue"
    );

    drop(initial_guard);
    heavy_thread.join().unwrap();
    light_thread.join().unwrap();

    assert_eq!(*order.lock().unwrap(), vec!["heavy", "late-light"]);
}

#[test]
fn probe_io_errors_return_actionable_slot_unavailable_errors() {
    let temp = TempDir::new().unwrap();
    let req = make_request("check", None, temp.path());

    let mut disk_policy = base_policy(temp.path(), None);
    disk_policy.disk = Some(ResolvedDiskFloor {
        min_free_bytes: 1024,
        path: temp.path().to_path_buf(),
        action: ResourceLimitAction::Refuse,
    });
    let bad_disk = SequenceProbe::with_disk_sequence(
        vec![Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "denied",
        ))],
        1024,
    );
    let err = acquire_for_step_with_probe(&disk_policy, &req, &bad_disk, &|| false, None)
        .err()
        .unwrap();
    assert!(err.to_string().contains("could not check free disk space"));

    let mut load_policy = base_policy(temp.path(), None);
    load_policy.load = Some(ResolvedLoadLimit {
        max: 4.0,
        action: ResourceLimitAction::Refuse,
    });
    let bad_load = SequenceProbe::with_load_sequence(
        vec![Err(io::Error::other("load average unavailable"))],
        1.0,
    );
    let err = acquire_for_step_with_probe(&load_policy, &req, &bad_load, &|| false, None)
        .err()
        .unwrap();
    assert!(err
        .to_string()
        .contains("could not check system load average"));

    let unsupported_load = SequenceProbe::with_load_sequence(
        vec![Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not supported on platform",
        ))],
        1.0,
    );
    let outcome =
        acquire_for_step_with_probe(&load_policy, &req, &unsupported_load, &|| false, None)
            .unwrap();
    assert!(matches!(outcome, SlotAcquireOutcome::Acquired(None)));
}

#[test]
fn delayed_resource_check_releases_waiter_ticket_and_large_timeout_does_not_panic() {
    let temp = TempDir::new().unwrap();
    let hold_policy = base_policy(temp.path(), Some(1));
    let healthy = SequenceProbe::healthy();
    let hold_req = make_request("holder", Some(SlotWeight::Units(1)), temp.path());
    let SlotAcquireOutcome::Acquired(Some(holder_guard)) =
        acquire_for_step_with_probe(&hold_policy, &hold_req, &healthy, &|| false, None).unwrap()
    else {
        panic!("expected holder guard");
    };

    let mut delayed_policy = base_policy(temp.path(), Some(1));
    delayed_policy.wait_timeout = Some(Duration::from_secs(u64::MAX / 2));
    delayed_policy.load = Some(ResolvedLoadLimit {
        max: 4.0,
        action: ResourceLimitAction::Delay,
    });

    let load_delayed = Arc::new(AtomicBool::new(false));
    let cancel_delayed = Arc::new(AtomicBool::new(false));
    let load_delayed_cb = Arc::clone(&load_delayed);
    let cancel_delayed_flag = Arc::clone(&cancel_delayed);
    let root_a = temp.path().to_path_buf();
    let delayed_thread = std::thread::spawn(move || {
        let probe = SequenceProbe::with_load_sequence(vec![Ok(1.0)], 9.0);
        let req = make_request("delayed-step", Some(SlotWeight::Units(1)), &root_a);
        let cb: WaitStatusCallback = Arc::new(move |ev| {
            if let SlotWaitEvent::Waiting(status) = ev {
                if status.reason.category() == "load_limit" {
                    load_delayed_cb.store(true, Ordering::SeqCst);
                }
            }
        });
        acquire_for_step_with_probe(
            &delayed_policy,
            &req,
            &probe,
            &|| cancel_delayed_flag.load(Ordering::SeqCst),
            Some(&cb),
        )
        .unwrap()
    });

    let deadline = Instant::now() + Duration::from_secs(2);
    while !load_delayed.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        load_delayed.load(Ordering::SeqCst),
        "expected first step to transition into delayed load check"
    );

    drop(holder_guard);

    let mut eligible_policy = base_policy(temp.path(), Some(1));
    eligible_policy.wait_timeout = Some(Duration::from_millis(500));
    let eligible_req = make_request("eligible", Some(SlotWeight::Units(1)), temp.path());
    let SlotAcquireOutcome::Acquired(Some(eligible_guard)) =
        acquire_for_step_with_probe(&eligible_policy, &eligible_req, &healthy, &|| false, None)
            .unwrap()
    else {
        panic!("expected eligible process not to be blocked by load-delayed step");
    };
    drop(eligible_guard);

    cancel_delayed.store(true, Ordering::SeqCst);
    assert!(matches!(
        delayed_thread.join().unwrap(),
        SlotAcquireOutcome::Cancelled
    ));
}
