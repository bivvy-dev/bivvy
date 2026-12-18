//! Fallback persistence for cancelled runs when the holder process cannot record
//! its own cancelled outcome.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use chrono::Utc;

use crate::error::Result;
use crate::logging::{
    default_log_dir, BivvyEvent, EventConsumer, EventLogger, RetentionPolicy, StepOutcomeKind,
};
use crate::state::{ProjectId, StateStore, StepStatus as PersistedStepStatus};

use super::RunLockInfo;

pub(super) fn record_cancelled_fallback(project_root: &Path, info: &RunLockInfo) -> Result<()> {
    let elapsed_ms = Utc::now()
        .signed_duration_since(info.started_at)
        .num_milliseconds()
        .max(0) as u64;
    let duration = Duration::from_millis(elapsed_ms);

    let resolve_for_dir = |dir: &Path| {
        if let Ok(cfg) = crate::config::load_for_run(dir, &info.workflow)
            .or_else(|_| crate::config::load_project_config(dir))
        {
            ProjectId::for_config(dir, &cfg)
        } else {
            ProjectId::from_path(dir)
        }
    };
    let project_id = resolve_for_dir(&info.worktree).or_else(|_| resolve_for_dir(project_root))?;
    let (mut state, _) = StateStore::load(&project_id)?;
    state.record_step_result(&info.step, PersistedStepStatus::Cancelled, duration);
    state.save(&project_id)?;

    let step_outcome = BivvyEvent::StepOutcome {
        name: info.step.clone(),
        outcome: StepOutcomeKind::Cancelled,
        detail: Some("Cancelled".to_string()),
        duration_ms: Some(elapsed_ms),
    };
    let workflow_completed = BivvyEvent::WorkflowCompleted {
        name: info.workflow.clone(),
        success: false,
        aborted: false,
        cancelled: true,
        steps_run: 1,
        steps_skipped: 0,
        duration_ms: elapsed_ms,
    };
    let session_ended = BivvyEvent::SessionEnded {
        exit_code: 130,
        duration_ms: elapsed_ms,
    };

    if let Some(ref log_path) = info.log_path {
        if log_path.exists() {
            if let Err(err) = append_events_to_log(
                log_path,
                info,
                &[step_outcome, workflow_completed, session_ended],
            ) {
                tracing::warn!(
                    "Failed to append cancelled events to {}: {err}",
                    log_path.display()
                );
            }
            return Ok(());
        }
    }

    let session_id = format!(
        "sess_{}_{}",
        Utc::now().format("%Y%m%d%H%M%S"),
        &project_id.hash()[..8]
    );
    match EventLogger::new(default_log_dir(), &session_id, RetentionPolicy::default()) {
        Ok(mut logger) => {
            logger.on_event(&BivvyEvent::SessionStarted {
                command: "run".to_string(),
                args: vec![info.workflow.clone()],
                version: crate::updates::version::VERSION.to_string(),
                os: Some(std::env::consts::OS.to_string()),
                working_directory: Some(info.worktree.display().to_string()),
            });
            logger.on_event(&step_outcome);
            logger.on_event(&workflow_completed);
            logger.on_event(&session_ended);
            if let Err(err) = logger.flush() {
                tracing::warn!(
                    "Failed to flush fallback cancellation log for step '{}': {err}",
                    info.step
                );
            }
        }
        Err(err) => {
            tracing::warn!(
                "Failed to create fallback cancellation log for step '{}': {err}",
                info.step
            );
        }
    }

    Ok(())
}

fn append_events_to_log(
    log_path: &Path,
    info: &RunLockInfo,
    events: &[BivvyEvent],
) -> std::io::Result<()> {
    let existing = match fs::read_to_string(log_path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err),
    };
    let mut session_id: Option<String> = None;
    let mut has_session_started = false;
    let mut has_workflow_completed = false;

    for line in existing.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if session_id.is_none() {
            session_id = value
                .get("session")
                .and_then(|s| s.as_str())
                .map(String::from);
        }
        match value.get("type").and_then(|t| t.as_str()) {
            Some("session_started") => has_session_started = true,
            Some("workflow_completed") => has_workflow_completed = true,
            _ => {}
        }
    }

    if has_workflow_completed {
        return Ok(());
    }

    let session_id = session_id.unwrap_or_else(|| format!("sess_{}", info.lock_id));
    let mut file = OpenOptions::new().append(true).open(log_path)?;

    let mut to_write: Vec<BivvyEvent> = Vec::with_capacity(events.len() + 1);
    if !has_session_started {
        to_write.push(BivvyEvent::SessionStarted {
            command: "run".to_string(),
            args: vec![info.workflow.clone()],
            version: crate::updates::version::VERSION.to_string(),
            os: Some(std::env::consts::OS.to_string()),
            working_directory: Some(info.worktree.display().to_string()),
        });
    }
    to_write.extend_from_slice(events);

    for event in &to_write {
        let mut map = serde_json::Map::new();
        map.insert(
            "ts".to_string(),
            serde_json::Value::String(Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()),
        );
        map.insert(
            "session".to_string(),
            serde_json::Value::String(session_id.clone()),
        );
        let ev_value = serde_json::to_value(event).map_err(std::io::Error::other)?;
        if let serde_json::Value::Object(ev_map) = ev_value {
            for (k, v) in ev_map {
                map.insert(k, v);
            }
        }
        let line = serde_json::to_string(&serde_json::Value::Object(map))
            .map_err(std::io::Error::other)?;
        writeln!(file, "{line}")?;
    }
    file.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_lock_info(worktree: &Path) -> RunLockInfo {
        RunLockInfo {
            pid: std::process::id(),
            workflow: "commit-check".to_string(),
            step: "test-suite".to_string(),
            tree: None,
            started_at: Utc::now(),
            worktree: worktree.to_path_buf(),
            child_pid: None,
            child_pgid: None,
            log_path: None,
            lock_id: "fallback01".to_string(),
            tearing_down: false,
        }
    }

    #[test]
    fn append_events_to_empty_log_prepends_session_started_and_is_idempotent() {
        let temp = TempDir::new().unwrap();
        let log_path = temp.path().join("run.jsonl");
        fs::write(&log_path, "").unwrap();

        let info = sample_lock_info(temp.path());
        let events = [
            BivvyEvent::StepOutcome {
                name: "test-suite".to_string(),
                outcome: StepOutcomeKind::Cancelled,
                detail: Some("Cancelled".to_string()),
                duration_ms: Some(10),
            },
            BivvyEvent::WorkflowCompleted {
                name: "commit-check".to_string(),
                success: false,
                aborted: false,
                cancelled: true,
                steps_run: 1,
                steps_skipped: 0,
                duration_ms: 10,
            },
        ];

        append_events_to_log(&log_path, &info, &events).unwrap();
        let first_pass = fs::read_to_string(&log_path).unwrap();
        let lines: Vec<serde_json::Value> = first_pass
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["type"], "session_started");
        assert_eq!(lines[1]["type"], "step_outcome");
        assert_eq!(lines[1]["outcome"], "cancelled");
        assert_eq!(lines[2]["type"], "workflow_completed");
        assert_eq!(lines[2]["cancelled"], true);

        append_events_to_log(&log_path, &info, &events).unwrap();
        assert_eq!(fs::read_to_string(&log_path).unwrap(), first_pass);
    }

    #[test]
    fn record_cancelled_fallback_writes_to_repo_state_in_tree_mode() {
        use crate::state::git_tree::test_support::{init_git_dir, CleanupDir};

        let temp = TempDir::new().unwrap();
        init_git_dir(temp.path());
        fs::create_dir_all(temp.path().join(".bivvy")).unwrap();
        fs::write(
            temp.path().join(".bivvy/config.yml"),
            "app_name: demo\nsettings:\n  state:\n    mode: tree\nsteps:\n  test-suite:\n    command: \"true\"\n",
        )
        .unwrap();

        let repo_id = ProjectId::from_repo(temp.path()).unwrap();
        let folder_id = ProjectId::from_path(temp.path()).unwrap();
        assert!(repo_id.is_repo_scoped());
        let _cleanup_repo = CleanupDir(repo_id.state_dir());
        let _cleanup_folder = CleanupDir(folder_id.state_dir());

        let info = sample_lock_info(temp.path());
        record_cancelled_fallback(temp.path(), &info).unwrap();

        let repo_state_file = StateStore::state_file(&repo_id);
        let folder_state_file = StateStore::state_file(&folder_id);
        assert!(repo_state_file.exists());
        assert!(!folder_state_file.exists());

        let (loaded, _) = StateStore::load(&repo_id).unwrap();
        assert_eq!(
            loaded.get_step("test-suite").map(|s| s.status),
            Some(PersistedStepStatus::Cancelled)
        );
    }

    #[test]
    fn record_cancelled_fallback_falls_back_to_folder_state_when_config_unreadable() {
        use crate::state::git_tree::test_support::{init_git_dir, CleanupDir};

        let temp = TempDir::new().unwrap();
        init_git_dir(temp.path());
        fs::create_dir_all(temp.path().join(".bivvy")).unwrap();
        fs::write(temp.path().join(".bivvy/config.yml"), "not: [valid: yaml").unwrap();

        let repo_id = ProjectId::from_repo(temp.path()).unwrap();
        let folder_id = ProjectId::from_path(temp.path()).unwrap();
        let _cleanup_repo = CleanupDir(repo_id.state_dir());
        let _cleanup_folder = CleanupDir(folder_id.state_dir());

        let info = sample_lock_info(temp.path());
        record_cancelled_fallback(temp.path(), &info).unwrap();

        let folder_state_file = StateStore::state_file(&folder_id);
        let repo_state_file = StateStore::state_file(&repo_id);
        assert!(folder_state_file.exists());
        assert!(!repo_state_file.exists());

        let (loaded, _) = StateStore::load(&folder_id).unwrap();
        assert_eq!(
            loaded.get_step("test-suite").map(|s| s.status),
            Some(PersistedStepStatus::Cancelled)
        );
    }

    #[test]
    fn record_cancelled_fallback_honors_local_config_tree_mode() {
        use crate::state::git_tree::test_support::{init_git_dir, CleanupDir};

        let temp = TempDir::new().unwrap();
        init_git_dir(temp.path());
        fs::create_dir_all(temp.path().join(".bivvy")).unwrap();
        fs::write(
            temp.path().join(".bivvy/config.yml"),
            "app_name: demo\nsteps:\n  test-suite:\n    command: \"true\"\nworkflows:\n  commit-check:\n    steps: [test-suite]\n",
        )
        .unwrap();
        fs::write(
            temp.path().join(".bivvy/config.local.yml"),
            "settings:\n  state:\n    mode: tree\n",
        )
        .unwrap();

        let repo_id = ProjectId::from_repo(temp.path()).unwrap();
        let folder_id = ProjectId::from_path(temp.path()).unwrap();
        assert!(repo_id.is_repo_scoped());
        let _cleanup_repo = CleanupDir(repo_id.state_dir());
        let _cleanup_folder = CleanupDir(folder_id.state_dir());

        let info = sample_lock_info(temp.path());
        record_cancelled_fallback(temp.path(), &info).unwrap();

        let repo_state_file = StateStore::state_file(&repo_id);
        let folder_state_file = StateStore::state_file(&folder_id);
        assert!(repo_state_file.exists());
        assert!(!folder_state_file.exists());

        let (loaded, _) = StateStore::load(&repo_id).unwrap();
        assert_eq!(
            loaded.get_step("test-suite").map(|s| s.status),
            Some(PersistedStepStatus::Cancelled)
        );
    }
}
