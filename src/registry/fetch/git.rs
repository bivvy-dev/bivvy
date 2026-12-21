//! Git template fetching.
//!
//! Provides functionality for cloning and updating git repositories
//! to fetch templates, with support for specific refs and update detection.

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::git_version::GitVersion;
use crate::config::connect_guard::{
    check_git_source_address, ConnectRefusal, HostLookup, PinnedGitAddress, UrlSource,
};

/// Parse the SHA from `git ls-remote` stdout.
///
/// Extracted into a free function so the byte-level parsing is testable
/// without spawning git. Returns `Ok(None)` when the output is empty
/// (caller treats as "candidate didn't match"). Returns `Err` when the
/// bytes are not valid UTF-8 — surfacing the failure instead of silently
/// substituting `U+FFFD` and parsing garbage as a SHA.
pub(crate) fn parse_ls_remote_sha(stdout: &[u8]) -> Result<Option<String>> {
    let text = std::str::from_utf8(stdout).context("git ls-remote output was not valid UTF-8")?;
    Ok(text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().next())
        .map(|sha| sha.to_string()))
}

/// Allowed URL schemes for git clone operations.
///
/// Only secure transport protocols are permitted as defense-in-depth:
/// - `https://` -- encrypted HTTP transport
/// - `ssh://` -- SSH transport
/// - `git://` -- native git protocol
/// - `git@` -- SCP-style SSH shorthand (e.g. `git@github.com:org/repo.git`)
///
/// Rejected schemes include `file://` (local filesystem access), `ftp://`,
/// and plain `http://` (unencrypted, vulnerable to MITM).
///
/// URLs containing a backslash are rejected too, because git and the URL
/// parser that checks the host disagree on where such a host ends.
pub fn validate_git_url(url: &str) -> Result<()> {
    reject_backslashes(url)?;

    if url.starts_with("git@") {
        return Ok(());
    }

    const ALLOWED_SCHEMES: &[&str] = &["https://", "ssh://", "git://"];

    for scheme in ALLOWED_SCHEMES {
        if url.starts_with(scheme) {
            return Ok(());
        }
    }

    bail!(
        "Unsupported git URL scheme: {url}\n\
         Allowed schemes: https://, ssh://, git://, and git@ (SCP-style shorthand)"
    );
}

/// A git URL that contains a backslash.
///
/// The URL parser ends an `https://` host at a backslash, but git does not,
/// so the host Bivvy checks could differ from the host git connects to.
#[derive(Debug, thiserror::Error)]
#[error("Git URL must not contain backslashes: {url}\nUse forward slashes in the URL")]
pub(crate) struct GitUrlWithBackslash {
    url: String,
}

/// Reject a git URL that contains a backslash.
pub(crate) fn reject_backslashes(url: &str) -> std::result::Result<(), GitUrlWithBackslash> {
    if url.contains('\\') {
        return Err(GitUrlWithBackslash {
            url: url.to_string(),
        });
    }
    Ok(())
}

fn git_command(pinned_address: Option<&PinnedGitAddress>) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command.args(["-c", "http.followRedirects=false"]);
    let resolve_entries = pinned_address.map(PinnedGitAddress::curl_resolve_entries);
    for entry in resolve_entries.into_iter().flatten() {
        command
            .arg("-c")
            .arg(format!("http.curloptResolve={entry}"));
    }
    command
}

fn detect_installed_git_version() -> Option<GitVersion> {
    let output = match std::process::Command::new("git").arg("--version").output() {
        Ok(output) => output,
        Err(error) => {
            tracing::debug!("Could not run git --version to read the git version: {error}");
            return None;
        }
    };
    if !output.status.success() {
        tracing::debug!(
            "git --version failed, so the git version is unknown: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return None;
    }
    GitVersion::from_version_output(&String::from_utf8_lossy(&output.stdout))
        .map_err(|error| tracing::debug!("{error}"))
        .ok()
}

/// Fetches templates from git repositories.
pub struct GitFetcher {
    /// Directory for cloned repositories.
    clone_dir: PathBuf,
    host_lookup: HostLookup,
    installed_git_version: OnceLock<Option<GitVersion>>,
}

/// Information about a git fetch.
#[derive(Debug)]
pub struct GitFetchResult {
    /// Path to the fetched content.
    pub local_path: PathBuf,
    /// Current commit SHA.
    pub commit_sha: String,
}

impl GitFetcher {
    /// Create a new git fetcher.
    pub fn new(clone_dir: impl Into<PathBuf>) -> Self {
        Self {
            clone_dir: clone_dir.into(),
            host_lookup: HostLookup::default(),
            installed_git_version: OnceLock::new(),
        }
    }

    /// Act as if `version` of git is installed in unit tests, without running git.
    #[cfg(test)]
    pub(crate) fn with_installed_git_version_for_tests(mut self, version: GitVersion) -> Self {
        self.installed_git_version = OnceLock::from(Some(version));
        self
    }

    fn installed_git_version(&self) -> Option<GitVersion> {
        *self
            .installed_git_version
            .get_or_init(detect_installed_git_version)
    }

    fn git_can_pin_addresses(&self) -> bool {
        match self.installed_git_version() {
            Some(version) if version.supports_curlopt_resolve() => true,
            Some(version) => {
                tracing::debug!(
                    "git {version} is older than 2.37, so git sources are checked before cloning but git is not pinned to the checked address"
                );
                false
            }
            None => false,
        }
    }

    /// Judge `host` as resolving to `resolves_to` in unit tests, without a DNS lookup.
    #[cfg(test)]
    pub(crate) fn with_host_resolving_for_tests(
        self,
        host: &str,
        resolves_to: std::net::IpAddr,
    ) -> Self {
        self.with_host_resolving_to_addresses_for_tests(host, &[resolves_to])
    }

    /// Judge `host` as resolving to each of `addresses` in unit tests, without a DNS lookup.
    #[cfg(test)]
    pub(crate) fn with_host_resolving_to_addresses_for_tests(
        mut self,
        host: &str,
        addresses: &[std::net::IpAddr],
    ) -> Self {
        self.host_lookup = self.host_lookup.with_stand_in_addresses(host, addresses);
        self
    }

    /// Fail every lookup of `host` in unit tests.
    #[cfg(test)]
    pub(crate) fn with_unresolvable_host_for_tests(mut self, host: &str) -> Self {
        self.host_lookup = self.host_lookup.with_unresolvable_stand_in(host);
        self
    }

    /// Check the host of `url`, written in `source`, against the address rules before cloning it.
    ///
    /// Returns the checked address to pin git to when the source is an https
    /// URL named by a downloaded config and the installed git is 2.37 or later.
    pub(crate) fn check_source_address(
        &self,
        url: &str,
        source: &UrlSource,
    ) -> std::result::Result<Option<PinnedGitAddress>, ConnectRefusal> {
        let pinned = check_git_source_address(url, source, &self.host_lookup)?;
        Ok(pinned.filter(|_| self.git_can_pin_addresses()))
    }

    /// Get the clone directory.
    pub fn clone_dir(&self) -> &PathBuf {
        &self.clone_dir
    }

    /// Clone or update a repository.
    ///
    /// Validates the URL scheme before proceeding. Only `https://`, `ssh://`,
    /// `git://`, and `git@` SCP-style URLs are allowed.
    pub fn fetch(&self, url: &str, git_ref: Option<&str>) -> Result<GitFetchResult> {
        validate_git_url(url)?;
        self.fetch_unchecked(url, git_ref)
    }

    /// Internal fetch without URL validation. Production callers must use
    /// [`fetch`](Self::fetch) so the URL scheme is checked first; this is
    /// exposed for integration tests that exercise local bare repositories.
    pub(crate) fn fetch_unchecked(
        &self,
        url: &str,
        git_ref: Option<&str>,
    ) -> Result<GitFetchResult> {
        self.fetch_checked_source(url, git_ref, None)
    }

    /// Clone or update a source whose address check returned `pinned_address`,
    /// so every git command for it connects only to that address.
    pub(crate) fn fetch_checked_source(
        &self,
        url: &str,
        git_ref: Option<&str>,
        pinned_address: Option<&PinnedGitAddress>,
    ) -> Result<GitFetchResult> {
        let repo_path = self.repo_path(url);

        if repo_path.exists() {
            self.update_repo(&repo_path, git_ref, pinned_address)?;
        } else {
            self.clone_repo(url, &repo_path, git_ref, pinned_address)?;
        }

        let commit_sha = self.get_head_sha(&repo_path, pinned_address)?;

        Ok(GitFetchResult {
            local_path: repo_path,
            commit_sha,
        })
    }

    /// Check if a repository has new commits.
    ///
    /// Validates the URL scheme before proceeding.
    pub fn has_updates(&self, url: &str, git_ref: Option<&str>, current_sha: &str) -> Result<bool> {
        validate_git_url(url)?;
        self.has_updates_unchecked(url, git_ref, current_sha)
    }

    /// Internal has_updates without URL validation.
    fn has_updates_unchecked(
        &self,
        url: &str,
        git_ref: Option<&str>,
        current_sha: &str,
    ) -> Result<bool> {
        let remote_sha = self.resolve_ref_unchecked(url, git_ref)?;
        Ok(remote_sha != current_sha)
    }

    /// Get the current commit SHA for a ref using ls-remote.
    ///
    /// Validates the URL scheme before proceeding.
    pub fn resolve_ref(&self, url: &str, git_ref: Option<&str>) -> Result<String> {
        validate_git_url(url)?;
        self.resolve_ref_unchecked(url, git_ref)
    }

    /// Internal resolve_ref without URL validation.
    fn resolve_ref_unchecked(&self, url: &str, git_ref: Option<&str>) -> Result<String> {
        let refspec = git_ref.unwrap_or("HEAD");

        let candidates = if refspec == "HEAD" {
            vec![refspec.to_string()]
        } else {
            vec![
                refspec.to_string(),
                format!("refs/heads/{refspec}"),
                format!("refs/tags/{refspec}"),
            ]
        };

        for candidate in &candidates {
            let output = git_command(None)
                .args(["ls-remote", url, candidate])
                .output()?;

            if !output.status.success() {
                bail!(
                    "Failed to query remote: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }

            if let Some(sha) = parse_ls_remote_sha(&output.stdout)? {
                return Ok(sha);
            }
        }

        bail!("Could not resolve ref '{refspec}' from {url}")
    }

    fn clone_repo(
        &self,
        url: &str,
        path: &Path,
        git_ref: Option<&str>,
        pinned_address: Option<&PinnedGitAddress>,
    ) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let mut cmd = git_command(pinned_address);
        cmd.args(["clone", "--depth", "1"]);

        if let Some(r) = git_ref {
            cmd.args(["--branch", r]);
        }

        cmd.args([url, &path.to_string_lossy()]);

        let output = cmd.output()?;
        if !output.status.success() {
            bail!(
                "Git clone failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        Ok(())
    }

    fn update_repo(
        &self,
        path: &PathBuf,
        git_ref: Option<&str>,
        pinned_address: Option<&PinnedGitAddress>,
    ) -> Result<()> {
        let output = git_command(pinned_address)
            .args(["fetch", "origin"])
            .current_dir(path)
            .output()?;

        if !output.status.success() {
            bail!(
                "Git fetch failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        let refspec = if let Some(r) = git_ref {
            format!("origin/{}", r)
        } else {
            "origin/HEAD".to_string()
        };

        let output = git_command(pinned_address)
            .args(["reset", "--hard", &refspec])
            .current_dir(path)
            .output()?;

        if !output.status.success() {
            bail!(
                "Git reset failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        Ok(())
    }

    fn get_head_sha(
        &self,
        path: &PathBuf,
        pinned_address: Option<&PinnedGitAddress>,
    ) -> Result<String> {
        let output = git_command(pinned_address)
            .args(["rev-parse", "HEAD"])
            .current_dir(path)
            .output()?;

        if !output.status.success() {
            bail!("Git rev-parse failed");
        }

        let stdout = std::str::from_utf8(&output.stdout)
            .context("git rev-parse output was not valid UTF-8")?;
        Ok(stdout.trim().to_string())
    }

    /// Get the local path for a repository.
    ///
    /// Uses a hash of the URL to create a deterministic, unique path.
    pub fn repo_path(&self, url: &str) -> PathBuf {
        let hash = Sha256::digest(url.as_bytes());
        let hash_str = hex::encode(&hash[..8]);
        self.clone_dir.join(hash_str)
    }
}

/// Build a bare git repository under `parent` and seed it with the given
/// `(relative_path, yaml_content)` files, committed on `main`. Returns the
/// path to the bare repository so callers can use it as a clone source.
///
/// This is a shared test helper so multiple modules can exercise the Git
/// remote-template path without duplicating fixture setup.
#[cfg(test)]
pub(crate) fn create_bare_repo_with_templates(parent: &Path, files: &[(&str, &str)]) -> PathBuf {
    let bare_path = parent.join("templates-repo.git");
    let work_dir = parent.join("work");
    std::fs::create_dir_all(&work_dir).unwrap();

    let status = std::process::Command::new("git")
        .args([
            "init",
            "--bare",
            "--initial-branch=main",
            bare_path.to_string_lossy().as_ref(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "bare init failed");

    let status = std::process::Command::new("git")
        .args([
            "clone",
            bare_path.to_string_lossy().as_ref(),
            work_dir.to_string_lossy().as_ref(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "clone failed");

    for (key, val) in [("user.name", "Test"), ("user.email", "test@test.com")] {
        std::process::Command::new("git")
            .args(["config", key, val])
            .current_dir(&work_dir)
            .status()
            .unwrap();
    }

    for (rel_path, content) in files {
        let dest = work_dir.join(rel_path);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&dest, content).unwrap();
    }

    let status = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(&work_dir)
        .status()
        .unwrap();
    assert!(status.success(), "git add failed");

    let status = std::process::Command::new("git")
        .args(["commit", "-m", "Seed templates"])
        .current_dir(&work_dir)
        .status()
        .unwrap();
    assert!(status.success(), "git commit failed");

    let status = std::process::Command::new("git")
        .args(["push", "origin", "HEAD:main"])
        .current_dir(&work_dir)
        .status()
        .unwrap();
    assert!(status.success(), "git push failed");

    bare_path
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tempfile::TempDir;

    static GIT_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn creates_fetcher_with_clone_dir() {
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path());

        assert_eq!(fetcher.clone_dir(), temp.path());
    }

    #[test]
    fn parse_ls_remote_sha_extracts_sha() {
        let stdout = b"abc123def456\trefs/heads/main\n";
        let sha = parse_ls_remote_sha(stdout).unwrap();
        assert_eq!(sha, Some("abc123def456".to_string()));
    }

    #[test]
    fn parse_ls_remote_sha_empty_returns_none() {
        let sha = parse_ls_remote_sha(b"").unwrap();
        assert_eq!(sha, None);
    }

    /// Regression test for M7: invalid UTF-8 in git output must surface
    /// as an explicit error rather than silently being lossy-converted
    /// to U+FFFD and parsed as a SHA.
    #[test]
    fn parse_ls_remote_sha_rejects_invalid_utf8() {
        let stdout: &[u8] = &[0xff, 0xfe, b'\t', b'r', b'e', b'f', b'\n'];
        let result = parse_ls_remote_sha(stdout);
        assert!(result.is_err(), "invalid UTF-8 must error, got: {result:?}");
        let msg = format!("{:#}", result.unwrap_err());
        assert!(
            msg.contains("UTF-8"),
            "error should mention UTF-8, got: {msg}"
        );
    }

    #[test]
    fn git_fetch_result_fields() {
        let result = GitFetchResult {
            local_path: PathBuf::from("/tmp/repo"),
            commit_sha: "abc123def456".to_string(),
        };

        assert_eq!(result.local_path, PathBuf::from("/tmp/repo"));
        assert_eq!(result.commit_sha, "abc123def456");
    }

    #[test]
    fn repo_path_is_deterministic() {
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path());

        let path1 = fetcher.repo_path("https://github.com/org/repo.git");
        let path2 = fetcher.repo_path("https://github.com/org/repo.git");

        assert_eq!(path1, path2);
    }

    #[test]
    fn different_repos_have_different_paths() {
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path());

        let path1 = fetcher.repo_path("https://github.com/org/repo1.git");
        let path2 = fetcher.repo_path("https://github.com/org/repo2.git");

        assert_ne!(path1, path2);
    }

    #[test]
    fn repo_path_is_within_clone_dir() {
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path());

        let path = fetcher.repo_path("https://github.com/org/repo.git");

        assert!(path.starts_with(temp.path()));
    }

    #[test]
    fn repo_path_uses_hex_hash() {
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path());

        let path = fetcher.repo_path("https://github.com/org/repo.git");
        let filename = path.file_name().unwrap().to_string_lossy();

        assert_eq!(filename.len(), 16);
        assert!(filename.chars().all(|c| c.is_ascii_hexdigit()));
    }

    /// Create a bare git repo with an initial commit containing a template file.
    /// Returns the path to the bare repo.
    fn create_bare_repo(parent: &Path) -> PathBuf {
        let bare_path = parent.join("test-repo.git");

        let work_dir = parent.join("work");
        std::fs::create_dir_all(&work_dir).unwrap();

        let output = std::process::Command::new("git")
            .args([
                "init",
                "--bare",
                "--initial-branch=main",
                bare_path.to_string_lossy().as_ref(),
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "bare init failed");

        let output = std::process::Command::new("git")
            .args([
                "clone",
                bare_path.to_string_lossy().as_ref(),
                work_dir.to_string_lossy().as_ref(),
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "clone failed");

        for (key, val) in [("user.name", "Test"), ("user.email", "test@test.com")] {
            let output = std::process::Command::new("git")
                .args(["config", key, val])
                .current_dir(&work_dir)
                .output()
                .unwrap();
            assert!(output.status.success(), "git config {key} failed");
        }

        let templates_dir = work_dir.join("templates");
        std::fs::create_dir_all(&templates_dir).unwrap();
        std::fs::write(
            templates_dir.join("node.yml"),
            "name: node\ncommand: npm install\n",
        )
        .unwrap();

        let output = std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(&work_dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git add failed in create_bare_repo"
        );

        let output = std::process::Command::new("git")
            .args(["commit", "-m", "Initial commit"])
            .current_dir(&work_dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git commit failed in create_bare_repo: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let output = std::process::Command::new("git")
            .args(["push", "origin", "HEAD:main"])
            .current_dir(&work_dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git push failed in create_bare_repo: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        bare_path
    }

    /// Push a new commit to the bare repo.
    fn push_commit_to_bare(parent: &Path, bare_path: &Path) {
        let work_dir = parent.join("work2");

        let output = std::process::Command::new("git")
            .args([
                "clone",
                &bare_path.to_string_lossy(),
                &work_dir.to_string_lossy(),
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "clone for push failed");

        for (key, val) in [("user.name", "Test"), ("user.email", "test@test.com")] {
            std::process::Command::new("git")
                .args(["config", key, val])
                .current_dir(&work_dir)
                .output()
                .unwrap();
        }

        std::fs::write(work_dir.join("new-file.txt"), "new content").unwrap();

        let output = std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(&work_dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "git add failed");

        let output = std::process::Command::new("git")
            .args(["commit", "-m", "Second commit"])
            .current_dir(&work_dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "git commit failed");

        let output = std::process::Command::new("git")
            .args(["push", "origin", "HEAD:main"])
            .current_dir(&work_dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "git push failed");
    }

    #[test]
    fn validate_accepts_https_url() {
        assert!(validate_git_url("https://github.com/org/repo.git").is_ok());
    }

    #[test]
    fn validate_accepts_ssh_url() {
        assert!(validate_git_url("ssh://git@github.com/org/repo.git").is_ok());
    }

    #[test]
    fn validate_accepts_git_protocol_url() {
        assert!(validate_git_url("git://github.com/org/repo.git").is_ok());
    }

    #[test]
    fn validate_accepts_scp_style_url() {
        assert!(validate_git_url("git@github.com:org/repo.git").is_ok());
    }

    #[test]
    fn validate_rejects_file_url() {
        let result = validate_git_url("file:///etc/passwd");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Unsupported git URL scheme"));
        assert!(err.contains("file:///etc/passwd"));
        assert!(err.contains("Allowed schemes"));
    }

    #[test]
    fn validate_rejects_ftp_url() {
        let result = validate_git_url("ftp://example.com/repo.git");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Unsupported git URL scheme"));
    }

    #[test]
    fn validate_rejects_http_url() {
        let result = validate_git_url("http://example.com/repo.git");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Unsupported git URL scheme"));
    }

    #[test]
    fn validate_rejects_url_with_backslash() {
        let err = validate_git_url("https://github.com\\@127.0.0.1/org/repo.git").unwrap_err();
        assert_eq!(
            err.to_string(),
            "Git URL must not contain backslashes: https://github.com\\@127.0.0.1/org/repo.git\nUse forward slashes in the URL"
        );
    }

    #[test]
    fn validate_rejects_bare_path() {
        let result = validate_git_url("/some/local/path/repo.git");
        assert!(result.is_err());
    }

    #[test]
    fn validate_rejects_relative_path() {
        let result = validate_git_url("../relative/repo.git");
        assert!(result.is_err());
    }

    #[test]
    fn fetch_rejects_invalid_url_scheme() {
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"));

        let result = fetcher.fetch("file:///tmp/repo.git", Some("main"));
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Unsupported git URL scheme"));
    }

    #[test]
    fn has_updates_rejects_invalid_url_scheme() {
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"));

        let result = fetcher.has_updates("http://example.com/repo.git", Some("main"), "abc123");
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Unsupported git URL scheme"));
    }

    #[test]
    fn resolve_ref_rejects_invalid_url_scheme() {
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"));

        let result = fetcher.resolve_ref("ftp://example.com/repo.git", Some("main"));
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Unsupported git URL scheme"));
    }

    #[test]
    fn clone_from_local_bare_repo() {
        let _lock = GIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = TempDir::new().unwrap();
        let bare_path = create_bare_repo(temp.path());

        let clone_dir = temp.path().join("clones");
        let fetcher = GitFetcher::new(&clone_dir);

        let result = fetcher
            .fetch_unchecked(&bare_path.to_string_lossy(), Some("main"))
            .unwrap();

        assert!(!result.commit_sha.is_empty());
        assert!(result.local_path.exists());
        assert!(result.local_path.join("templates/node.yml").exists());
    }

    #[test]
    fn has_updates_false_when_no_new_commits() {
        let _lock = GIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = TempDir::new().unwrap();
        let bare_path = create_bare_repo(temp.path());

        let clone_dir = temp.path().join("clones");
        let fetcher = GitFetcher::new(&clone_dir);

        let result = fetcher
            .fetch_unchecked(&bare_path.to_string_lossy(), Some("main"))
            .unwrap();

        let has_updates = fetcher
            .has_updates_unchecked(
                &bare_path.to_string_lossy(),
                Some("main"),
                &result.commit_sha,
            )
            .unwrap();

        assert!(!has_updates);
    }

    #[test]
    fn has_updates_true_after_push() {
        let _lock = GIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = TempDir::new().unwrap();
        let bare_path = create_bare_repo(temp.path());

        let clone_dir = temp.path().join("clones");
        let fetcher = GitFetcher::new(&clone_dir);

        let result = fetcher
            .fetch_unchecked(&bare_path.to_string_lossy(), Some("main"))
            .unwrap();
        let initial_sha = result.commit_sha;

        push_commit_to_bare(temp.path(), &bare_path);

        let has_updates = fetcher
            .has_updates_unchecked(&bare_path.to_string_lossy(), Some("main"), &initial_sha)
            .unwrap();

        assert!(has_updates);
    }

    #[test]
    fn ref_resolution_branch() {
        let _lock = GIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = TempDir::new().unwrap();
        let bare_path = create_bare_repo(temp.path());

        let fetcher = GitFetcher::new(temp.path().join("clones"));

        let sha = fetcher
            .resolve_ref_unchecked(&bare_path.to_string_lossy(), Some("main"))
            .unwrap();

        assert!(!sha.is_empty());
        assert_eq!(sha.len(), 40);
        assert!(sha.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn ref_resolution_tag() {
        let _lock = GIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = TempDir::new().unwrap();
        let bare_path = create_bare_repo(temp.path());

        let work_dir = temp.path().join("tag-work");
        std::process::Command::new("git")
            .args([
                "clone",
                &bare_path.to_string_lossy(),
                &work_dir.to_string_lossy(),
            ])
            .output()
            .unwrap();

        for (key, val) in [("user.name", "Test"), ("user.email", "test@test.com")] {
            std::process::Command::new("git")
                .args(["config", key, val])
                .current_dir(&work_dir)
                .output()
                .unwrap();
        }

        let output = std::process::Command::new("git")
            .args(["tag", "v1.0"])
            .current_dir(&work_dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "tag creation failed");

        let output = std::process::Command::new("git")
            .args(["push", "origin", "v1.0"])
            .current_dir(&work_dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "tag push failed");

        let fetcher = GitFetcher::new(temp.path().join("clones"));

        let sha = fetcher
            .resolve_ref_unchecked(&bare_path.to_string_lossy(), Some("v1.0"))
            .unwrap();

        assert!(!sha.is_empty());
        assert_eq!(sha.len(), 40);
    }

    #[test]
    fn invalid_repo_url_returns_error() {
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"));

        let result = fetcher.fetch("/nonexistent/path/repo.git", Some("main"));
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Unsupported git URL scheme"));
    }

    struct RedirectedRepository<'a> {
        url: String,
        redirect: httpmock::Mock<'a>,
        redirect_target: httpmock::Mock<'a>,
    }

    fn redirected_repository(server: &httpmock::MockServer) -> RedirectedRepository<'_> {
        use httpmock::Method::GET;

        let moved = server.url("/moved.git/info/refs?service=git-upload-pack");
        let redirect = server.mock(|when, then| {
            when.method(GET).path("/templates.git/info/refs");
            then.status(302).header("Location", moved);
        });
        let redirect_target = server.mock(|when, then| {
            when.method(GET).path("/moved.git/info/refs");
            then.status(404);
        });
        RedirectedRepository {
            url: server.url("/templates.git"),
            redirect,
            redirect_target,
        }
    }

    #[test]
    fn clone_does_not_follow_redirects() {
        let server = httpmock::MockServer::start();
        let repository = redirected_repository(&server);
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"));

        let result = fetcher.fetch_unchecked(&repository.url, None);

        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("Git clone failed: "));
        repository.redirect.assert_calls(1);
        repository.redirect_target.assert_calls(0);
    }

    #[test]
    fn ref_lookup_does_not_follow_redirects() {
        let server = httpmock::MockServer::start();
        let repository = redirected_repository(&server);
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"));

        let result = fetcher.resolve_ref_unchecked(&repository.url, None);

        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("Failed to query remote: "));
        repository.redirect.assert_calls(1);
        repository.redirect_target.assert_calls(0);
    }

    #[test]
    fn update_does_not_follow_redirects() {
        let server = httpmock::MockServer::start();
        let repository = redirected_repository(&server);
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"));
        let existing_clone = fetcher.repo_path(&repository.url);
        std::fs::create_dir_all(&existing_clone).unwrap();
        for args in [
            vec!["init", "--quiet"],
            vec!["remote", "add", "origin", repository.url.as_str()],
        ] {
            let status = std::process::Command::new("git")
                .args(&args)
                .current_dir(&existing_clone)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        }

        let result = fetcher.fetch_unchecked(&repository.url, None);

        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("Git fetch failed: "));
        repository.redirect.assert_calls(1);
        repository.redirect_target.assert_calls(0);
    }

    fn pinned_templates_address() -> PinnedGitAddress {
        PinnedGitAddress::new(
            "templates.example",
            443,
            vec![std::net::IpAddr::from([203, 0, 113, 10])],
        )
    }

    fn command_arguments(command: &std::process::Command) -> Vec<String> {
        command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    }

    fn named_by_downloaded_config() -> UrlSource {
        UrlSource::DownloadedConfig {
            config_url: "https://configs.example/bivvy.yml".to_string(),
        }
    }

    fn fetcher_on_git(temp: &TempDir, version: GitVersion) -> GitFetcher {
        GitFetcher::new(temp.path().join("clones"))
            .with_host_resolving_for_tests(
                "templates.example",
                std::net::IpAddr::from([203, 0, 113, 10]),
            )
            .with_installed_git_version_for_tests(version)
    }

    #[test]
    fn git_commands_for_a_pinned_source_resolve_its_host_to_the_checked_address() {
        let command = git_command(Some(&pinned_templates_address()));

        assert_eq!(
            command_arguments(&command),
            [
                "-c",
                "http.followRedirects=false",
                "-c",
                "http.curloptResolve=templates.example:443:203.0.113.10",
            ]
        );
    }

    #[test]
    fn git_commands_without_a_pin_leave_host_resolution_to_git() {
        let command = git_command(None);

        assert_eq!(
            command_arguments(&command),
            ["-c", "http.followRedirects=false"]
        );
    }

    #[test]
    fn https_sources_named_by_downloaded_config_are_pinned_on_git_2_37_and_later() {
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_on_git(&temp, GitVersion::new(2, 37, 0));

        let checked = fetcher.check_source_address(
            "https://templates.example/org/templates.git",
            &named_by_downloaded_config(),
        );

        assert_eq!(checked, Ok(Some(pinned_templates_address())));
    }

    #[test]
    fn https_sources_are_checked_but_not_pinned_on_git_older_than_2_37() {
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_on_git(&temp, GitVersion::new(2, 36, 6));

        let checked = fetcher.check_source_address(
            "https://templates.example/org/templates.git",
            &named_by_downloaded_config(),
        );

        assert_eq!(checked, Ok(None));
    }

    #[test]
    fn git_older_than_2_37_still_refuses_hosts_that_resolve_locally() {
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"))
            .with_host_resolving_for_tests(
                "internal.example",
                std::net::IpAddr::from([10, 0, 0, 5]),
            )
            .with_installed_git_version_for_tests(GitVersion::new(2, 36, 6));

        let checked = fetcher.check_source_address(
            "https://internal.example/org/templates.git",
            &named_by_downloaded_config(),
        );

        assert_eq!(
            checked,
            Err(ConnectRefusal::LocalFromDownloadedConfig {
                url: "https://internal.example/org/templates.git".to_string(),
                host: "internal.example".to_string(),
                address: std::net::IpAddr::from([10, 0, 0, 5]),
                config_url: "https://configs.example/bivvy.yml".to_string(),
            })
        );
    }

    #[test]
    fn sources_named_by_downloaded_config_whose_host_cannot_be_resolved_are_refused() {
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"))
            .with_unresolvable_host_for_tests("templates.example")
            .with_installed_git_version_for_tests(GitVersion::new(2, 50, 1));

        let checked = fetcher.check_source_address(
            "https://templates.example/org/templates.git",
            &named_by_downloaded_config(),
        );

        assert_eq!(
            checked,
            Err(ConnectRefusal::UnresolvedFromDownloadedConfig {
                url: "https://templates.example/org/templates.git".to_string(),
                host: "templates.example".to_string(),
                config_url: "https://configs.example/bivvy.yml".to_string(),
            })
        );
    }

    #[test]
    fn sources_in_users_config_whose_host_cannot_be_resolved_are_left_to_git() {
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"))
            .with_unresolvable_host_for_tests("templates.example")
            .with_installed_git_version_for_tests(GitVersion::new(2, 50, 1));

        let checked = fetcher.check_source_address(
            "https://templates.example/org/templates.git",
            &UrlSource::UserConfig,
        );

        assert_eq!(checked, Ok(None));
    }

    #[test]
    fn ssh_sources_named_by_downloaded_config_are_not_pinned() {
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_on_git(&temp, GitVersion::new(2, 50, 1));

        for url in [
            "ssh://git@templates.example/org/templates.git",
            "git@templates.example:org/templates.git",
            "git://templates.example/org/templates.git",
        ] {
            let checked = fetcher.check_source_address(url, &named_by_downloaded_config());

            assert_eq!(checked, Ok(None), "{url}");
        }
    }

    #[test]
    fn installed_git_version_is_read_from_git() {
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"));

        assert!(fetcher.installed_git_version().is_some());
    }

    #[test]
    fn pinned_clone_connects_to_the_pinned_address_without_resolving_the_host() {
        use httpmock::Method::GET;

        let server = httpmock::MockServer::start();
        let repository = server.mock(|when, then| {
            when.method(GET).path("/templates.git/info/refs");
            then.status(404);
        });
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"));
        let pinned = PinnedGitAddress::new(
            "templates.example",
            server.port(),
            vec![std::net::IpAddr::from([127, 0, 0, 1])],
        );
        let url = format!("http://templates.example:{}/templates.git", server.port());

        let result = fetcher.fetch_checked_source(&url, None, Some(&pinned));

        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("Git clone failed: "));
        repository.assert_calls(1);
    }

    fn fetcher_resolving_templates_host_to(
        temp: &TempDir,
        addresses: &[std::net::IpAddr],
    ) -> GitFetcher {
        GitFetcher::new(temp.path().join("clones"))
            .with_host_resolving_to_addresses_for_tests("templates.example", addresses)
            .with_installed_git_version_for_tests(GitVersion::new(2, 50, 1))
    }

    #[test]
    fn https_sources_named_by_downloaded_config_are_pinned_to_every_checked_address() {
        let temp = TempDir::new().unwrap();
        let addresses = [
            std::net::IpAddr::from([203, 0, 113, 10]),
            "2001:db8::10".parse().unwrap(),
            std::net::IpAddr::from([203, 0, 113, 11]),
        ];
        let fetcher = fetcher_resolving_templates_host_to(&temp, &addresses);

        let pinned = fetcher
            .check_source_address(
                "https://templates.example/org/templates.git",
                &named_by_downloaded_config(),
            )
            .unwrap()
            .expect("https source named by a downloaded config must be pinned");

        assert_eq!(
            pinned.curl_resolve_entries(),
            [
                "templates.example:443:203.0.113.10",
                "templates.example:443:203.0.113.10,[2001:db8::10],203.0.113.11",
            ]
        );
    }

    #[test]
    fn git_commands_for_a_source_pinned_to_several_addresses_list_every_address_last() {
        let pinned = PinnedGitAddress::new(
            "templates.example",
            443,
            vec![
                std::net::IpAddr::from([203, 0, 113, 10]),
                std::net::IpAddr::from([203, 0, 113, 11]),
            ],
        );

        let command = git_command(Some(&pinned));

        assert_eq!(
            command_arguments(&command),
            [
                "-c",
                "http.followRedirects=false",
                "-c",
                "http.curloptResolve=templates.example:443:203.0.113.10",
                "-c",
                "http.curloptResolve=templates.example:443:203.0.113.10,203.0.113.11",
            ]
        );
    }

    #[test]
    fn https_sources_are_refused_when_any_checked_address_is_local() {
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_resolving_templates_host_to(
            &temp,
            &[
                std::net::IpAddr::from([203, 0, 113, 10]),
                std::net::IpAddr::from([127, 0, 0, 1]),
            ],
        );

        let checked = fetcher.check_source_address(
            "https://templates.example/org/templates.git",
            &named_by_downloaded_config(),
        );

        assert_eq!(
            checked,
            Err(ConnectRefusal::LocalFromDownloadedConfig {
                url: "https://templates.example/org/templates.git".to_string(),
                host: "templates.example".to_string(),
                address: std::net::IpAddr::from([127, 0, 0, 1]),
                config_url: "https://configs.example/bivvy.yml".to_string(),
            })
        );
    }

    #[test]
    fn git_commands_leave_tls_verification_on() {
        for pinned in [None, Some(pinned_templates_address())] {
            let command = git_command(pinned.as_ref());

            assert!(
                command
                    .get_envs()
                    .all(|(name, _)| !name.to_string_lossy().starts_with("GIT_SSL")),
                "{pinned:?}"
            );
            assert!(
                command_arguments(&command)
                    .iter()
                    .all(|argument| !argument.to_ascii_lowercase().contains("ssl")),
                "{pinned:?}"
            );
        }
    }

    fn repository_reached_by_its_own_host_name<'a>(
        server: &'a httpmock::MockServer,
    ) -> httpmock::Mock<'a> {
        use httpmock::Method::GET;

        let host_header = format!("templates.example:{}", server.port());
        server.mock(move |when, then| {
            when.method(GET)
                .path("/templates.git/info/refs")
                .header("Host", host_header);
            then.status(404);
        })
    }

    fn pinned_to_unreachable_then_server(server: &httpmock::MockServer) -> PinnedGitAddress {
        PinnedGitAddress::new(
            "templates.example",
            server.port(),
            vec![
                "::1".parse().unwrap(),
                std::net::IpAddr::from([127, 0, 0, 1]),
            ],
        )
    }

    #[test]
    fn pinned_clone_tries_each_checked_address_and_keeps_the_host_name() {
        let server = httpmock::MockServer::start();
        let repository = repository_reached_by_its_own_host_name(&server);
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"));
        let url = format!("http://templates.example:{}/templates.git", server.port());

        let result = fetcher.fetch_checked_source(
            &url,
            None,
            Some(&pinned_to_unreachable_then_server(&server)),
        );

        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("Git clone failed: "));
        repository.assert_calls(1);
    }

    #[test]
    fn pinned_update_of_an_existing_clone_connects_to_the_checked_address() {
        let server = httpmock::MockServer::start();
        let repository = repository_reached_by_its_own_host_name(&server);
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"));
        let url = format!("http://templates.example:{}/templates.git", server.port());
        let existing_clone = fetcher.repo_path(&url);
        std::fs::create_dir_all(&existing_clone).unwrap();
        for args in [
            vec!["init", "--quiet"],
            vec!["remote", "add", "origin", url.as_str()],
        ] {
            let status = std::process::Command::new("git")
                .args(&args)
                .current_dir(&existing_clone)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        }

        let result = fetcher.fetch_checked_source(
            &url,
            None,
            Some(&pinned_to_unreachable_then_server(&server)),
        );

        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("Git fetch failed: "));
        repository.assert_calls(1);
    }

    #[test]
    fn fetch_specific_subdirectory() {
        let _lock = GIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = TempDir::new().unwrap();
        let bare_path = create_bare_repo(temp.path());

        let clone_dir = temp.path().join("clones");
        let fetcher = GitFetcher::new(&clone_dir);

        let result = fetcher
            .fetch_unchecked(&bare_path.to_string_lossy(), Some("main"))
            .unwrap();

        let templates_path = result.local_path.join("templates");
        assert!(templates_path.is_dir());

        let content = std::fs::read_to_string(templates_path.join("node.yml")).unwrap();
        assert!(content.contains("npm install"));
    }
}
