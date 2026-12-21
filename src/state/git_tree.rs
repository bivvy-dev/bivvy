//! Git worktree inspection, tree snapshotting, and diff input matching.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

use crate::sys::glob_match_path;

const TEMP_DIR_ATTEMPTS: usize = 32;

/// Git repository metadata for a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeGitContext {
    /// Canonical repository worktree root (`git rev-parse --show-toplevel`).
    pub repo_root: PathBuf,
    /// Canonical shared git common directory (`git rev-parse --git-common-dir`).
    pub common_dir: PathBuf,
    /// Relative path from `repo_root` to `project_root` using `/` separators,
    /// or `None` when `project_root` is `repo_root`.
    pub project_subpath: Option<String>,
}

/// Inspect git metadata for `project_root`. Returns `None` outside a git repository.
pub fn inspect_worktree(project_root: &Path) -> Option<WorktreeGitContext> {
    let repo_root_raw = run_git_trimmed(project_root, &["rev-parse", "--show-toplevel"])?;
    let repo_root = canonicalize_or_keep(&PathBuf::from(repo_root_raw));
    let common_dir = resolve_git_common_dir(project_root)?;
    let abs_project = canonicalize_or_keep(project_root);

    let project_subpath = abs_project.strip_prefix(&repo_root).ok().and_then(|rel| {
        let normalized = normalize_slashes(&rel.to_string_lossy());
        let trimmed = normalized.trim_matches('/');
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });

    Some(WorktreeGitContext {
        repo_root,
        common_dir,
        project_subpath,
    })
}

/// Resolve the canonical shared git common directory (`--git-common-dir`).
///
/// All worktrees belonging to the same repository resolve to the identical path.
pub fn resolve_git_common_dir(project_root: &Path) -> Option<PathBuf> {
    let raw = run_git_trimmed(project_root, &["rev-parse", "--git-common-dir"])?;
    let path = PathBuf::from(raw);
    let abs = if path.is_absolute() {
        path
    } else {
        project_root.join(path)
    };
    Some(canonicalize_or_keep(&abs))
}

/// Capture the full non-ignored working tree OID for `project_root`.
///
/// Uses an isolated temporary `GIT_INDEX_FILE` so the repository's live git index
/// and `index.lock` are never modified or contended. Includes committed, staged,
/// unstaged, and untracked non-ignored files while respecting `.gitignore`.
/// Returns `None` outside a git repository or if git fails.
pub fn capture_worktree_tree(project_root: &Path) -> Option<String> {
    let repo_root_raw = run_git_trimmed(project_root, &["rev-parse", "--show-toplevel"])?;
    let repo_root = PathBuf::from(repo_root_raw);
    let index_path = resolve_git_index_path(&repo_root);

    let temp_dir = create_unique_temp_dir()?;
    let _cleanup = TempDirGuard(temp_dir.clone());
    let temp_index = temp_dir.join("index");

    if let Some(ref src_index) = index_path {
        if src_index.exists() {
            if let Err(err) = copy_index_preserving_modified_time(src_index, &temp_index) {
                tracing::debug!(
                    "Failed to copy git index {} to {}: {err}",
                    src_index.display(),
                    temp_index.display()
                );
                return None;
            }
        }
    }

    let env = [("GIT_INDEX_FILE", temp_index.as_os_str())];
    if !run_git_status_with_env(&repo_root, &["add", "-A"], &env) {
        return None;
    }

    run_git_trimmed_with_env(&repo_root, &["write-tree"], &env)
}

/// Return whether `project_root` is cleanly checked out on `baseline_branch`
/// and `tree_oid` matches `HEAD^{tree}`.
pub fn is_clean_on_baseline_branch(
    project_root: &Path,
    baseline_branch: &str,
    tree_oid: &str,
) -> bool {
    let Some(head_tree) = run_git_trimmed(project_root, &["rev-parse", "--verify", "HEAD^{tree}"])
    else {
        return false;
    };
    if head_tree != tree_oid {
        return false;
    }

    if let Some(current_branch) =
        run_git_trimmed(project_root, &["symbolic-ref", "--short", "HEAD"])
    {
        return current_branch == baseline_branch;
    }

    let Some(head_commit) = run_git_trimmed(project_root, &["rev-parse", "--verify", "HEAD"])
    else {
        return false;
    };

    let local_ref = format!("refs/heads/{baseline_branch}");
    if let Some(branch_commit) =
        run_git_trimmed(project_root, &["rev-parse", "--verify", &local_ref])
    {
        return head_commit == branch_commit;
    }

    let remote_ref = format!("refs/remotes/origin/{baseline_branch}");
    if let Some(remote_commit) =
        run_git_trimmed(project_root, &["rev-parse", "--verify", &remote_ref])
    {
        return head_commit == remote_commit;
    }

    false
}

/// List all file paths that differ between `baseline_tree` and `current_tree`.
///
/// Returns `Some(vec![])` when the two tree OIDs are identical, or `None` if
/// git cannot diff them (for example when a baseline tree object was pruned).
pub fn diff_tree_paths(
    project_root: &Path,
    baseline_tree: &str,
    current_tree: &str,
) -> Option<Vec<String>> {
    if baseline_tree == current_tree {
        return Some(Vec::new());
    }

    let output = Command::new("git")
        .args([
            "-c",
            "core.quotePath=false",
            "diff-tree",
            "-r",
            "--no-renames",
            "--name-only",
            "-z",
            baseline_tree,
            current_tree,
        ])
        .current_dir(project_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let paths = output
        .stdout
        .split(|&b| b == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| normalize_slashes(&String::from_utf8_lossy(slice)))
        .collect();

    Some(paths)
}

/// Return all paths in `changed_paths` that match the step's configured `input_globs`.
///
/// When `input_globs` is empty, every changed path matches. Patterns starting with
/// `!` exclude paths matched by earlier patterns; if only exclusion patterns are
/// provided, every path starts included before exclusions are applied.
pub fn matching_input_paths(
    changed_paths: &[String],
    input_globs: &[String],
    subpath_prefix: Option<&str>,
) -> Vec<String> {
    if changed_paths.is_empty() {
        return Vec::new();
    }
    if input_globs.is_empty() {
        return changed_paths.to_vec();
    }

    let parsed = compile_glob_rules(input_globs, subpath_prefix);
    if parsed.is_empty() {
        return changed_paths.to_vec();
    }

    let has_positive = parsed.iter().any(|(is_negated, _)| !is_negated);

    changed_paths
        .iter()
        .filter(|path| matches_compiled_rules(path, &parsed, has_positive))
        .cloned()
        .collect()
}

/// Compute a deterministic SHA-256 fingerprint of all entries in `tree_oid`
/// matching `input_globs`.
///
/// Returns `None` when `input_globs` is empty (the full tree OID itself is the
/// fingerprint) or when git cannot inspect `tree_oid`.
pub fn compute_inputs_hash(
    project_root: &Path,
    tree_oid: &str,
    input_globs: &[String],
    subpath_prefix: Option<&str>,
) -> Option<String> {
    if input_globs.is_empty() {
        return None;
    }

    let parsed = compile_glob_rules(input_globs, subpath_prefix);
    if parsed.is_empty() {
        return None;
    }
    let has_positive = parsed.iter().any(|(is_negated, _)| !is_negated);

    let output = Command::new("git")
        .args([
            "-c",
            "core.quotePath=false",
            "ls-tree",
            "-r",
            "--full-tree",
            "-z",
            tree_oid,
        ])
        .current_dir(project_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let mut hasher = Sha256::new();
    for entry in output.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let Some(tab_pos) = entry.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = &entry[..tab_pos];
        let raw_path = &entry[tab_pos + 1..];
        let path = normalize_slashes(&String::from_utf8_lossy(raw_path));
        if matches_compiled_rules(&path, &parsed, has_positive) {
            hasher.update(meta);
            hasher.update(b"\t");
            hasher.update(path.as_bytes());
            hasher.update(b"\0");
        }
    }

    Some(hex::encode(hasher.finalize()))
}

fn compile_glob_rules(input_globs: &[String], subpath_prefix: Option<&str>) -> Vec<(bool, String)> {
    input_globs
        .iter()
        .filter_map(|raw| parse_glob_rule(raw, subpath_prefix))
        .collect()
}

fn matches_compiled_rules(path: &str, parsed: &[(bool, String)], has_positive: bool) -> bool {
    let normalized = normalize_slashes(path);
    let mut matched = !has_positive;
    for (is_negated, pattern) in parsed {
        if pattern_matches_path(pattern, &normalized) {
            matched = !*is_negated;
        }
    }
    matched
}

/// Return whether any path in `changed_paths` matches `input_globs`.
pub fn any_path_matches_inputs(
    changed_paths: &[String],
    input_globs: &[String],
    subpath_prefix: Option<&str>,
) -> bool {
    !matching_input_paths(changed_paths, input_globs, subpath_prefix).is_empty()
}

fn parse_glob_rule(raw: &str, subpath_prefix: Option<&str>) -> Option<(bool, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (is_negated, body) = match trimmed.strip_prefix('!') {
        Some(rest) => (true, rest.trim()),
        None => (false, trimmed),
    };
    if body.is_empty() {
        return None;
    }

    let mut normalized = normalize_slashes(body);
    while let Some(stripped) = normalized.strip_prefix("./") {
        normalized = stripped.to_string();
    }
    if let Some(stripped) = normalized.strip_prefix('/') {
        normalized = stripped.to_string();
    }
    if normalized.ends_with('/') {
        normalized.push_str("**");
    }

    if let Some(prefix) = subpath_prefix {
        let clean_prefix = normalize_slashes(prefix);
        let clean_prefix = clean_prefix.trim_matches('/');
        if !clean_prefix.is_empty() {
            normalized = format!("{clean_prefix}/{normalized}");
        }
    }

    Some((is_negated, normalized))
}

fn pattern_matches_path(pattern: &str, path: &str) -> bool {
    if pattern == "." || pattern == "**" {
        return true;
    }
    if glob_match_path(pattern, path) {
        return true;
    }
    let has_wildcards = pattern.contains('*') || pattern.contains('?');
    if !has_wildcards {
        let dir_prefix = format!("{pattern}/");
        if path.starts_with(&dir_prefix) {
            return true;
        }
    }
    false
}

fn normalize_slashes(raw: &str) -> String {
    raw.replace('\\', "/")
}

fn canonicalize_or_keep(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn copy_index_preserving_modified_time(source: &Path, destination: &Path) -> std::io::Result<()> {
    let modified = fs::metadata(source)?.modified()?;
    fs::copy(source, destination)?;
    fs::OpenOptions::new()
        .write(true)
        .open(destination)?
        .set_modified(modified)
}

fn resolve_git_index_path(repo_root: &Path) -> Option<PathBuf> {
    let raw = run_git_trimmed(repo_root, &["rev-parse", "--git-path", "index"])?;
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(repo_root.join(path))
    }
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.0) {
            if err.kind() != std::io::ErrorKind::NotFound {
                tracing::debug!(
                    "Failed to remove temporary git tree directory {}: {err}",
                    self.0.display()
                );
            }
        }
    }
}

fn create_unique_temp_dir() -> Option<PathBuf> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..TEMP_DIR_ATTEMPTS {
        let mut rand_bytes = [0u8; 8];
        if crate::sys::random_bytes(&mut rand_bytes).is_err() {
            return None;
        }
        let candidate = base.join(format!("bivvy-tree-{pid}-{}", hex::encode(rand_bytes)));
        match fs::create_dir(&candidate) {
            Ok(()) => return Some(candidate),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                tracing::debug!(
                    "Failed to create temporary git tree directory {}: {err}",
                    candidate.display()
                );
                return None;
            }
        }
    }
    None
}

fn run_git_trimmed(project_root: &Path, args: &[&str]) -> Option<String> {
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

fn run_git_status_with_env(project_root: &Path, args: &[&str], envs: &[(&str, &OsStr)]) -> bool {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(project_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, value) in envs {
        cmd.env(key, value);
    }
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    pub(crate) struct CleanupDir(pub(crate) PathBuf);

    impl Drop for CleanupDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn run_git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {:?} failed", args);
    }

    pub(crate) fn init_git_dir(dir: &Path) {
        run_git(dir, &["init", "--initial-branch=main"]);
        run_git(dir, &["config", "user.email", "test@example.com"]);
        run_git(dir, &["config", "user.name", "Test"]);
        run_git(dir, &["config", "commit.gpgsign", "false"]);
    }

    pub(crate) fn init_sample_repo(dir: &Path) {
        init_git_dir(dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("docs")).unwrap();
        fs::write(dir.join(".gitignore"), "target/\n").unwrap();
        fs::write(dir.join("src/lib.rs"), "pub fn v1() {}\n").unwrap();
        fs::write(dir.join("docs/readme.md"), "# Hello\n").unwrap();
        run_git(dir, &["add", "."]);
        run_git(dir, &["commit", "-m", "Initial commit"]);
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{init_sample_repo, run_git};
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn capture_worktree_tree_tracks_unstaged_and_untracked_and_ignores_gitignored() {
        let temp = TempDir::new().unwrap();
        init_sample_repo(temp.path());

        let clean_tree = capture_worktree_tree(temp.path()).expect("clean tree");
        let head_tree =
            run_git_trimmed(temp.path(), &["rev-parse", "--verify", "HEAD^{tree}"]).unwrap();
        assert_eq!(clean_tree, head_tree);

        fs::create_dir_all(temp.path().join("target")).unwrap();
        fs::write(temp.path().join("target/out.bin"), "ignored").unwrap();
        assert_eq!(
            capture_worktree_tree(temp.path()).unwrap(),
            clean_tree,
            "gitignored files must not change worktree tree"
        );

        fs::write(temp.path().join("src/lib.rs"), "pub fn b() {}\n").unwrap();
        let unstaged_tree = capture_worktree_tree(temp.path()).expect("unstaged tree");
        assert_ne!(unstaged_tree, clean_tree);

        let diff = diff_tree_paths(temp.path(), &clean_tree, &unstaged_tree).unwrap();
        assert_eq!(diff, vec!["src/lib.rs"]);

        fs::write(temp.path().join("src/new.rs"), "pub fn c() {}\n").unwrap();
        let untracked_tree = capture_worktree_tree(temp.path()).expect("untracked tree");
        let diff_with_untracked =
            diff_tree_paths(temp.path(), &clean_tree, &untracked_tree).unwrap();
        assert!(diff_with_untracked.contains(&"src/lib.rs".to_string()));
        assert!(diff_with_untracked.contains(&"src/new.rs".to_string()));

        let status = run_git_trimmed(temp.path(), &["status", "--porcelain"]).unwrap();
        assert!(
            status.contains("?? src/new.rs"),
            "live index must remain untouched"
        );
    }

    #[test]
    fn worktrees_share_common_dir_and_can_diff_trees_across_worktrees() {
        let temp = TempDir::new().unwrap();
        let main_dir = temp.path().join("main");
        let wt_dir = temp.path().join("wt-feature");
        fs::create_dir_all(&main_dir).unwrap();
        init_sample_repo(&main_dir);

        run_git(
            &main_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feature",
                wt_dir.to_str().unwrap(),
                "main",
            ],
        );

        let main_ctx = inspect_worktree(&main_dir).unwrap();
        let wt_ctx = inspect_worktree(&wt_dir).unwrap();
        assert_eq!(main_ctx.common_dir, wt_ctx.common_dir);

        let baseline = capture_worktree_tree(&main_dir).unwrap();
        assert!(is_clean_on_baseline_branch(&main_dir, "main", &baseline));
        assert!(!is_clean_on_baseline_branch(&wt_dir, "main", &baseline));

        fs::write(wt_dir.join("docs/readme.md"), "# Updated\n").unwrap();
        let wt_tree = capture_worktree_tree(&wt_dir).unwrap();
        let diff = diff_tree_paths(&wt_dir, &baseline, &wt_tree).unwrap();
        assert_eq!(diff, vec!["docs/readme.md"]);
    }

    #[test]
    fn is_clean_on_baseline_branch_rejects_dirty_main_and_accepts_detached_main() {
        let temp = TempDir::new().unwrap();
        init_sample_repo(temp.path());

        let clean_tree = capture_worktree_tree(temp.path()).unwrap();
        assert!(is_clean_on_baseline_branch(
            temp.path(),
            "main",
            &clean_tree
        ));

        fs::write(temp.path().join("src/lib.rs"), "pub fn dirty() {}\n").unwrap();
        let dirty_tree = capture_worktree_tree(temp.path()).unwrap();
        assert!(!is_clean_on_baseline_branch(
            temp.path(),
            "main",
            &dirty_tree
        ));

        run_git(temp.path(), &["checkout", "--", "src/lib.rs"]);
        run_git(temp.path(), &["checkout", "--detach", "main"]);
        assert!(is_clean_on_baseline_branch(
            temp.path(),
            "main",
            &clean_tree
        ));
    }

    #[test]
    fn diff_tree_paths_returns_none_for_missing_tree_object() {
        let temp = TempDir::new().unwrap();
        init_sample_repo(temp.path());
        let current = capture_worktree_tree(temp.path()).unwrap();
        let nonexistent = "0000000000000000000000000000000000000000";
        assert!(diff_tree_paths(temp.path(), nonexistent, &current).is_none());
    }

    #[test]
    fn input_glob_matching_handles_globs_dirs_negations_and_subpaths() {
        let changed = vec![
            "src/lib.rs".to_string(),
            "src/generated/out.rs".to_string(),
            "docs/guide.md".to_string(),
        ];

        assert!(!any_path_matches_inputs(
            &["docs/guide.md".to_string()],
            &["src/**".to_string(), "Cargo.toml".to_string()],
            None
        ));
        assert!(any_path_matches_inputs(
            &["src/lib.rs".to_string()],
            &["src".to_string()],
            None
        ));
        assert!(any_path_matches_inputs(
            &["src/lib.rs".to_string()],
            &["./src/".to_string()],
            None
        ));
        assert!(!any_path_matches_inputs(
            &["src/generated/out.rs".to_string()],
            &["src/**".to_string(), "!src/generated/**".to_string()],
            None
        ));
        assert_eq!(
            matching_input_paths(
                &changed,
                &["!docs/**".to_string(), "!src/generated/**".to_string()],
                None
            ),
            vec!["src/lib.rs".to_string()]
        );
        assert!(any_path_matches_inputs(
            &["packages/app/src/main.rs".to_string()],
            &["src/**".to_string()],
            Some("packages/app")
        ));
        assert!(!any_path_matches_inputs(
            &["packages/other/src/main.rs".to_string()],
            &["src/**".to_string()],
            Some("packages/app")
        ));
        assert!(any_path_matches_inputs(&changed, &[], None));
    }

    #[test]
    fn outside_git_repo_returns_none() {
        let temp = TempDir::new().unwrap();
        assert!(inspect_worktree(temp.path()).is_none());
        assert!(capture_worktree_tree(temp.path()).is_none());
    }

    #[test]
    fn compute_inputs_hash_changes_only_when_matching_inputs_change() {
        let temp = TempDir::new().unwrap();
        init_sample_repo(temp.path());

        let t1 = capture_worktree_tree(temp.path()).unwrap();
        let src_globs = vec!["src/**".to_string(), "!src/ignored/**".to_string()];
        assert!(compute_inputs_hash(temp.path(), &t1, &[], None).is_none());

        let h1 = compute_inputs_hash(temp.path(), &t1, &src_globs, None).unwrap();

        fs::write(temp.path().join("docs/readme.md"), "non-input edit\n").unwrap();
        fs::create_dir_all(temp.path().join("src/ignored")).unwrap();
        fs::write(
            temp.path().join("src/ignored/gen.rs"),
            "pub fn ignored() {}\n",
        )
        .unwrap();
        let t2 = capture_worktree_tree(temp.path()).unwrap();
        assert_ne!(t1, t2);
        let h2 = compute_inputs_hash(temp.path(), &t2, &src_globs, None).unwrap();
        assert_eq!(h1, h2);

        fs::write(temp.path().join("src/lib.rs"), "pub fn v2() {}\n").unwrap();
        let t3 = capture_worktree_tree(temp.path()).unwrap();
        let h3 = compute_inputs_hash(temp.path(), &t3, &src_globs, None).unwrap();
        assert_ne!(h1, h3);

        let sub_hash_a =
            compute_inputs_hash(temp.path(), &t3, &["lib.rs".to_string()], Some("src")).unwrap();
        let sub_hash_b =
            compute_inputs_hash(temp.path(), &t2, &["lib.rs".to_string()], Some("src")).unwrap();
        assert_ne!(sub_hash_a, sub_hash_b);
    }

    #[test]
    fn capture_worktree_tree_detects_same_size_edit_with_racily_clean_index_entry() {
        let temp = TempDir::new().unwrap();
        init_sample_repo(temp.path());
        run_git(temp.path(), &["config", "core.trustctime", "false"]);

        let one_hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let lib_path = temp.path().join("src/lib.rs");
        set_mtime(&lib_path, one_hour_ago);
        run_git(temp.path(), &["update-index", "--refresh"]);
        let index_path = resolve_git_index_path(temp.path()).unwrap();
        set_mtime(&index_path, one_hour_ago);

        let clean_tree = capture_worktree_tree(temp.path()).unwrap();
        fs::write(&lib_path, "pub fn v2() {}\n").unwrap();
        set_mtime(&lib_path, one_hour_ago);

        let edited_tree = capture_worktree_tree(temp.path()).unwrap();
        assert_eq!(
            diff_tree_paths(temp.path(), &clean_tree, &edited_tree).unwrap(),
            vec!["src/lib.rs"]
        );
    }

    #[test]
    fn copy_index_preserving_modified_time_keeps_source_mtime() {
        let temp = TempDir::new().unwrap();
        let source = temp.path().join("index");
        let destination = temp.path().join("copy");
        fs::write(&source, "index contents").unwrap();
        let one_hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        set_mtime(&source, one_hour_ago);

        copy_index_preserving_modified_time(&source, &destination).unwrap();

        assert_eq!(fs::read_to_string(&destination).unwrap(), "index contents");
        assert_eq!(
            fs::metadata(&destination).unwrap().modified().unwrap(),
            one_hour_ago
        );
    }

    #[test]
    fn copy_index_preserving_modified_time_fails_for_missing_source() {
        let temp = TempDir::new().unwrap();
        let error = copy_index_preserving_modified_time(
            &temp.path().join("missing"),
            &temp.path().join("copy"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }

    fn set_mtime(path: &Path, modified: std::time::SystemTime) {
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }
}
