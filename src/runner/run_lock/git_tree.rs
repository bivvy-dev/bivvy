//! Lock-free git tree and worktree directory discovery for run locks.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{generate_lock_id, remove_file_logged, LOCK_ACQUIRE_ATTEMPTS};

/// Capture the starting git tree OID for `project_root`.
///
/// Copies the worktree's git index to a temporary file and runs `git write-tree`
/// with `GIT_INDEX_FILE` pointing at that copy so the live index and
/// `index.lock` are never touched. Falls back to
/// `git rev-parse --verify HEAD^{tree}` only when no index file exists.
/// Returns `None` outside git repositories.
pub fn capture_starting_tree(project_root: &Path) -> Option<String> {
    if let Some(index_path) = resolve_git_index_path(project_root) {
        if index_path.exists() {
            return write_tree_from_index_copy(project_root, &index_path);
        }
    }
    run_git_trimmed(project_root, &["rev-parse", "--verify", "HEAD^{tree}"])
}

pub(super) fn resolve_git_dir(project_root: &Path) -> Option<PathBuf> {
    let raw = run_git_trimmed(project_root, &["rev-parse", "--git-dir"])?;
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(project_root.join(path))
    }
}

pub(super) fn resolve_git_index_path(project_root: &Path) -> Option<PathBuf> {
    let raw = run_git_trimmed(project_root, &["rev-parse", "--git-path", "index"])?;
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(project_root.join(path))
    }
}

struct TempIndexGuard(PathBuf);

impl Drop for TempIndexGuard {
    fn drop(&mut self) {
        remove_file_logged(&self.0, "temporary git index copy");
        let mut lock_name = self.0.as_os_str().to_os_string();
        lock_name.push(".lock");
        remove_file_logged(&PathBuf::from(lock_name), "temporary git index lock");
    }
}

fn write_tree_from_index_copy(project_root: &Path, index_path: &Path) -> Option<String> {
    let mut src = match File::open(index_path) {
        Ok(file) => file,
        Err(err) => {
            tracing::debug!(
                "Failed to open git index {} for tree snapshot: {err}",
                index_path.display()
            );
            return None;
        }
    };

    let temp_dir = std::env::temp_dir();
    let mut temp_path = None;
    let mut dst = None;
    for _ in 0..LOCK_ACQUIRE_ATTEMPTS {
        let candidate = temp_dir.join(format!(
            "bivvy-index-{}-{}.tmp",
            std::process::id(),
            generate_lock_id()
        ));
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&candidate)
        {
            Ok(file) => {
                temp_path = Some(candidate);
                dst = Some(file);
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                tracing::debug!(
                    "Failed to create temporary git index {}: {err}",
                    candidate.display()
                );
                return None;
            }
        }
    }

    let (temp_path, mut dst) = (temp_path?, dst?);
    let _cleanup = TempIndexGuard(temp_path.clone());

    if let Err(err) = std::io::copy(&mut src, &mut dst) {
        tracing::debug!(
            "Failed to copy git index {} to {}: {err}",
            index_path.display(),
            temp_path.display()
        );
        return None;
    }
    if let Err(err) = dst.sync_data() {
        tracing::debug!(
            "Failed to sync temporary git index {}: {err}",
            temp_path.display()
        );
    }
    drop(dst);

    run_git_trimmed_with_env(
        project_root,
        &["write-tree"],
        &[("GIT_INDEX_FILE", temp_path.as_os_str())],
    )
}

pub(super) fn run_git_trimmed(project_root: &Path, args: &[&str]) -> Option<String> {
    run_git_trimmed_with_env(project_root, args, &[])
}

fn run_git_trimmed_with_env(
    project_root: &Path,
    args: &[&str],
    envs: &[(&str, &OsStr)],
) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(project_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::run_lock::RunLockGuard;
    use std::fs;
    use tempfile::TempDir;

    fn init_git_repo(dir: &Path) {
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "git {:?} failed", args);
        };
        run(&["init", "--initial-branch=main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "commit.gpgsign", "false"]);
        fs::write(dir.join("hello.txt"), "hello\n").unwrap();
        run(&["add", "hello.txt"]);
        run(&["commit", "-m", "Initial commit"]);
    }

    #[test]
    fn capture_starting_tree_reads_staged_changes_while_index_lock_is_held() {
        let temp = TempDir::new().unwrap();
        init_git_repo(temp.path());

        let head_tree = run_git_trimmed(temp.path(), &["rev-parse", "--verify", "HEAD^{tree}"])
            .expect("HEAD tree");

        fs::write(temp.path().join("hello.txt"), "staged update\n").unwrap();
        let add_status = Command::new("git")
            .args(["add", "hello.txt"])
            .current_dir(temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(add_status.success());

        let expected_staged_tree =
            run_git_trimmed(temp.path(), &["write-tree"]).expect("staged tree");
        assert_ne!(expected_staged_tree, head_tree);

        let index_path = resolve_git_index_path(temp.path()).expect("git index path");
        let index_before = fs::read(&index_path).unwrap();
        let index_lock_path = index_path.with_file_name("index.lock");
        let _held_index_lock = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&index_lock_path)
            .unwrap();

        let guard = RunLockGuard::acquire(temp.path(), "gate", "cargo-test", None).unwrap();
        assert_eq!(
            guard.info().tree.as_deref(),
            Some(expected_staged_tree.as_str())
        );
        assert!(index_lock_path.exists());
        assert_eq!(fs::read(&index_path).unwrap(), index_before);

        drop(guard);
        let _ = fs::remove_file(&index_lock_path);
    }

    #[test]
    fn capture_starting_tree_returns_none_outside_git_repo() {
        let temp = TempDir::new().unwrap();
        assert!(capture_starting_tree(temp.path()).is_none());
    }
}
