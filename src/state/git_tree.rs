//! Git folder lookup and input pattern matching.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::config::state::has_wildcards;
use crate::sys::glob_match_path;

const TEMP_DIR_ATTEMPTS: usize = 32;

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

/// Return all paths in `changed_paths` that match the step's configured `input_globs`.
///
/// When `input_globs` is empty, every changed path matches. Patterns starting with
/// `!` exclude paths matched by earlier patterns; if only exclusion patterns are
/// provided, every path starts included before exclusions are applied.
pub fn matching_input_paths(changed_paths: &[String], input_globs: &[String]) -> Vec<String> {
    if changed_paths.is_empty() {
        return Vec::new();
    }
    if input_globs.is_empty() {
        return changed_paths.to_vec();
    }

    let parsed = compile_glob_rules(input_globs);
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

fn compile_glob_rules(input_globs: &[String]) -> Vec<(bool, String)> {
    input_globs
        .iter()
        .filter_map(|raw| parse_glob_rule(raw))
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

fn parse_glob_rule(raw: &str) -> Option<(bool, String)> {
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

    Some((is_negated, normalized))
}

fn pattern_matches_path(pattern: &str, path: &str) -> bool {
    if pattern == "." || pattern == "**" {
        return true;
    }
    if glob_match_path(pattern, path) {
        return true;
    }
    if !has_wildcards(pattern) {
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

pub(super) struct TempDirGuard(pub(super) PathBuf);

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

pub(super) fn create_unique_temp_dir() -> Option<PathBuf> {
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
    let output = Command::new("git")
        .args(args)
        .current_dir(project_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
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
    fn worktrees_share_a_common_dir() {
        let temp = TempDir::new().unwrap();
        let main_dir = temp.path().join("main");
        let wt_dir = temp.path().join("wt-feature");
        fs::create_dir_all(&main_dir).unwrap();
        init_sample_repo(&main_dir);
        let path = wt_dir.to_str().unwrap();
        run_git(&main_dir, &["worktree", "add", "-b", "feature", path]);

        let common_dir = resolve_git_common_dir(&main_dir);

        assert!(common_dir.is_some());
        assert_eq!(common_dir, resolve_git_common_dir(&wt_dir));
    }

    #[test]
    fn folder_outside_git_has_no_common_dir() {
        let temp = TempDir::new().unwrap();
        assert!(resolve_git_common_dir(temp.path()).is_none());
    }

    #[test]
    fn input_glob_matching_handles_globs_dirs_and_negations() {
        let paths = ["src/lib.rs", "src/generated/out.rs", "docs/guide.md"].map(str::to_string);

        for (globs, matching) in [
            (
                vec!["src/**", "Cargo.toml"],
                vec!["src/lib.rs", "src/generated/out.rs"],
            ),
            (vec!["lib/**"], vec![]),
            (vec!["src"], vec!["src/lib.rs", "src/generated/out.rs"]),
            (vec!["./src/"], vec!["src/lib.rs", "src/generated/out.rs"]),
            (vec!["src/**", "!src/generated/**"], vec!["src/lib.rs"]),
            (vec!["!docs/**", "!src/generated/**"], vec!["src/lib.rs"]),
            (
                vec![],
                vec!["src/lib.rs", "src/generated/out.rs", "docs/guide.md"],
            ),
        ] {
            let globs: Vec<String> = globs.into_iter().map(str::to_string).collect();
            assert_eq!(matching_input_paths(&paths, &globs), matching, "{globs:?}");
        }
    }
}
