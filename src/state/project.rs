//! Project identification and hashing.
//!
//! This module provides unique project identification using SHA256 hashing
//! of the project path and git remote URL.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

use crate::error::Result;

use super::git_tree::resolve_git_common_dir;

/// Where a project's persistent state directory is stored under `~/.bivvy/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageScope {
    /// Per-folder directory under `~/.bivvy/projects/{hash}/`.
    Project,
    /// Repo-shared directory under `~/.bivvy/repos/{hash}/`.
    Repo,
}

/// Unique identifier for a project or shared git repository.
///
/// In folder mode (default), projects are identified by a combination of their
/// absolute path and git remote URL (if available). In repo/tree mode, all
/// worktrees of the same git repository share one identifier derived from the
/// canonical git common directory.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProjectId {
    /// SHA256 hash of project identification data.
    hash: String,
    /// Absolute path to the project root.
    path: PathBuf,
    /// Git remote URL if available.
    git_remote: Option<String>,
    /// Whether state lives under `~/.bivvy/projects/` or `~/.bivvy/repos/`.
    scope: StorageScope,
}

impl ProjectId {
    /// Create a folder-scoped `ProjectId` from a project path.
    ///
    /// The path will be canonicalized to an absolute path. Git remote
    /// detection is attempted using system git.
    ///
    /// # Errors
    ///
    /// Returns an error if the path cannot be canonicalized (e.g., doesn't exist).
    pub fn from_path(path: &Path) -> Result<Self> {
        let abs_path = path.canonicalize().map_err(crate::error::BivvyError::Io)?;

        let git_remote = Self::detect_git_remote(&abs_path);
        let hash = Self::compute_hash(&abs_path, git_remote.as_deref());

        Ok(Self {
            hash,
            path: abs_path,
            git_remote,
            scope: StorageScope::Project,
        })
    }

    /// Create a repo-scoped `ProjectId` shared across all worktrees of a git repo.
    ///
    /// Falls back to [`Self::from_path`] when `path` is not inside a git repository.
    ///
    /// # Errors
    ///
    /// Returns an error if `path` cannot be canonicalized.
    pub fn from_repo(path: &Path) -> Result<Self> {
        let abs_path = path.canonicalize().map_err(crate::error::BivvyError::Io)?;
        let Some(common_dir) = resolve_git_common_dir(&abs_path) else {
            return Self::from_path(&abs_path);
        };

        let git_remote = Self::detect_git_remote(&abs_path);
        let hash = Self::compute_repo_hash(&common_dir);

        Ok(Self {
            hash,
            path: abs_path,
            git_remote,
            scope: StorageScope::Repo,
        })
    }

    /// Resolve a `ProjectId` according to `config.settings.state.mode`.
    ///
    /// Uses [`Self::from_repo`] when tree mode is enabled, and [`Self::from_path`]
    /// for default per-folder mode.
    ///
    /// # Errors
    ///
    /// Returns an error if `path` cannot be canonicalized.
    pub fn for_config(path: &Path, config: &crate::config::BivvyConfig) -> Result<Self> {
        if config.settings.state.is_tree_mode() {
            Self::from_repo(path)
        } else {
            Self::from_path(path)
        }
    }

    /// Return the storage scope (`Project` or `Repo`).
    pub fn scope(&self) -> StorageScope {
        self.scope
    }

    /// Return whether this identifier is shared across all worktrees of a git repo.
    pub fn is_repo_scoped(&self) -> bool {
        matches!(self.scope, StorageScope::Repo)
    }

    /// Get the state directory for this project or repository.
    pub fn state_dir(&self) -> PathBuf {
        let subdir = match self.scope {
            StorageScope::Project => "projects",
            StorageScope::Repo => "repos",
        };
        crate::sys::home_dir()
            .unwrap_or_else(|| PathBuf::from("~"))
            .join(".bivvy")
            .join(subdir)
            .join(&self.hash)
    }

    /// Get the path to the recorded step results file.
    pub fn step_results_path(&self) -> PathBuf {
        self.state_dir().join("step-results.json")
    }

    /// Return the legacy per-folder `ProjectId` for this worktree path when
    /// currently repo-scoped, so legacy state can be migrated without loss.
    pub fn legacy_folder_id(&self) -> Option<Self> {
        if !self.is_repo_scoped() {
            return None;
        }
        Self::from_path(&self.path).ok()
    }

    /// Get the hash as a string.
    ///
    /// This is a 16-character hex string (8 bytes of SHA256).
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Get the project path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Get the git remote URL if available.
    pub fn git_remote(&self) -> Option<&str> {
        self.git_remote.as_deref()
    }

    /// Get the project name (directory name).
    pub fn name(&self) -> &str {
        self.path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
    }

    fn detect_git_remote(path: &Path) -> Option<String> {
        let output = std::process::Command::new("git")
            .args(["remote", "get-url", "origin"])
            .current_dir(path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;

        if !output.status.success() {
            return None;
        }

        let url = String::from_utf8(output.stdout).ok()?;
        let url = url.trim();
        if url.is_empty() {
            None
        } else {
            Some(url.to_string())
        }
    }

    /// Get the path to the satisfaction cache file for a project.
    ///
    /// Located alongside the state file in `~/.bivvy/projects/{hash}/satisfaction.json`.
    pub fn satisfaction_path(&self) -> PathBuf {
        crate::state::StateStore::state_dir(self).join("satisfaction.json")
    }

    fn compute_hash(path: &Path, git_remote: Option<&str>) -> String {
        let mut hasher = Sha256::new();

        hasher.update(path.to_string_lossy().as_bytes());

        if let Some(remote) = git_remote {
            hasher.update(remote.as_bytes());
        }

        let result = hasher.finalize();
        hex::encode(&result[..8])
    }

    fn compute_repo_hash(common_dir: &Path) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"repo:");
        hasher.update(common_dir.to_string_lossy().as_bytes());
        let result = hasher.finalize();
        hex::encode(&result[..8])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn project_id_from_path() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        assert!(!project.hash().is_empty());
        assert_eq!(project.hash().len(), 16);
    }

    #[test]
    fn project_id_name_is_directory() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        assert!(!project.name().is_empty());
    }

    #[test]
    fn project_id_same_path_same_hash() {
        let temp = TempDir::new().unwrap();
        let project1 = ProjectId::from_path(temp.path()).unwrap();
        let project2 = ProjectId::from_path(temp.path()).unwrap();

        assert_eq!(project1.hash(), project2.hash());
    }

    #[test]
    fn project_id_different_paths_different_hash() {
        let temp1 = TempDir::new().unwrap();
        let temp2 = TempDir::new().unwrap();

        let project1 = ProjectId::from_path(temp1.path()).unwrap();
        let project2 = ProjectId::from_path(temp2.path()).unwrap();

        assert_ne!(project1.hash(), project2.hash());
    }

    #[test]
    fn project_id_nonexistent_path_fails() {
        let result = ProjectId::from_path(Path::new("/nonexistent/path"));
        assert!(result.is_err());
    }

    #[test]
    fn project_id_path_accessor() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        assert!(project.path().is_absolute());
    }

    #[test]
    fn project_id_git_remote_is_none_for_non_git() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        assert!(project.git_remote().is_none());
    }

    #[test]
    fn step_results_have_their_own_file_in_both_modes() {
        use crate::state::git_tree::test_support::init_git_dir;

        let temp = TempDir::new().unwrap();
        init_git_dir(temp.path());

        for (project, scope) in [
            (ProjectId::from_path(temp.path()).unwrap(), "projects"),
            (ProjectId::from_repo(temp.path()).unwrap(), "repos"),
        ] {
            let expected = Path::new(scope)
                .join(project.hash())
                .join("step-results.json");
            assert!(project.step_results_path().ends_with(&expected));
        }
    }

    #[test]
    fn repo_project_id_is_shared_across_worktrees_and_falls_back_outside_git() {
        use crate::state::git_tree::test_support::{init_git_dir, run_git};

        let non_git = TempDir::new().unwrap();
        let fallback = ProjectId::from_repo(non_git.path()).unwrap();
        assert!(!fallback.is_repo_scoped());
        assert_eq!(fallback.scope(), StorageScope::Project);

        let temp = TempDir::new().unwrap();
        let main_dir = temp.path().join("main");
        let wt_dir = temp.path().join("wt");
        let other_repo = temp.path().join("other");
        std::fs::create_dir_all(&main_dir).unwrap();
        std::fs::create_dir_all(&other_repo).unwrap();

        for dir in [&main_dir, &other_repo] {
            init_git_dir(dir);
            std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
            run_git(dir, &["add", "."]);
            run_git(dir, &["commit", "-m", "Init"]);
        }

        run_git(
            &main_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat",
                wt_dir.to_str().unwrap(),
                "main",
            ],
        );

        let id_main = ProjectId::from_repo(&main_dir).unwrap();
        let id_wt = ProjectId::from_repo(&wt_dir).unwrap();
        let id_other = ProjectId::from_repo(&other_repo).unwrap();

        assert!(id_main.is_repo_scoped());
        assert_eq!(id_main.hash(), id_wt.hash());
        assert_eq!(id_main.state_dir(), id_wt.state_dir());
        assert_eq!(id_main.step_results_path(), id_wt.step_results_path());
        assert_ne!(id_main.hash(), id_other.hash());
        assert!(id_main.legacy_folder_id().is_some());

        let mut cfg = crate::config::BivvyConfig::default();
        assert!(!ProjectId::for_config(&main_dir, &cfg)
            .unwrap()
            .is_repo_scoped());
        cfg.settings.state.mode = crate::config::StateMode::Tree;
        assert!(ProjectId::for_config(&main_dir, &cfg)
            .unwrap()
            .is_repo_scoped());
    }
}
