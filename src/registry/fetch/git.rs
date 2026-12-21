//! Git template fetching.
//!
//! Provides functionality for cloning and updating git repositories
//! to fetch templates, with support for specific refs and update detection.

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::git_pin::{
    base_git_command, has_configured_http_proxy, PinnedCommandPlan, SshBaseCommand,
};
use super::git_version::GitVersion;
use crate::config::connect_guard::{
    check_git_source_address, ConnectRefusal, HostLookup, PinnedGitAddress, PinnedGitTransport,
    UrlSource,
};

/// Parse the SHA from `git ls-remote` stdout.
///
/// Extracted into a free function so the byte-level parsing is testable
/// without spawning git. Returns `Ok(None)` when the output is empty
/// (caller treats as "candidate didn't match"). Returns `Err` when the
/// bytes are not valid UTF-8 - surfacing the failure instead of silently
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
    #[cfg(test)]
    http_proxy_override: Option<bool>,
    #[cfg(test)]
    ssh_base_override: Option<SshBaseCommand>,
    #[cfg(test)]
    git_config_global_override: Option<PathBuf>,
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
            #[cfg(test)]
            http_proxy_override: None,
            #[cfg(test)]
            ssh_base_override: None,
            #[cfg(test)]
            git_config_global_override: None,
        }
    }

    /// Act as if `version` of git is installed in unit tests, without running git.
    #[cfg(test)]
    pub(crate) fn with_installed_git_version_for_tests(mut self, version: GitVersion) -> Self {
        self.installed_git_version = OnceLock::from(Some(version));
        self
    }

    /// Act as if the git version could not be read in unit tests.
    #[cfg(test)]
    pub(crate) fn with_unknown_git_version_for_tests(mut self) -> Self {
        self.installed_git_version = OnceLock::from(None);
        self
    }

    /// Control whether an HTTP proxy appears configured in unit tests.
    #[cfg(test)]
    pub(crate) fn with_http_proxy_configured_for_tests(mut self, configured: bool) -> Self {
        self.http_proxy_override = Some(configured);
        self
    }

    /// Use `program` instead of `ssh` in unit tests.
    #[cfg(test)]
    pub(crate) fn with_ssh_program_for_tests(mut self, program: impl Into<String>) -> Self {
        self.ssh_base_override = Some(SshBaseCommand::Program(program.into()));
        self
    }

    /// Use `command` as a shell SSH command (such as `GIT_SSH_COMMAND`) in unit tests.
    #[cfg(test)]
    pub(crate) fn with_ssh_shell_command_for_tests(mut self, command: impl Into<String>) -> Self {
        self.ssh_base_override = Some(SshBaseCommand::ShellCommand(command.into()));
        self
    }

    /// Isolate git commands from system and user git config files in unit tests.
    #[cfg(test)]
    pub(crate) fn with_isolated_git_config_for_tests(mut self, dir: &Path) -> Self {
        let empty_config = dir.join("empty-gitconfig");
        let _ = std::fs::write(&empty_config, "");
        self.git_config_global_override = Some(empty_config);
        self
    }

    fn apply_test_git_config(&self, _cmd: &mut std::process::Command) {
        #[cfg(test)]
        if let Some(config_path) = &self.git_config_global_override {
            _cmd.env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", config_path);
        }
    }

    fn installed_git_version(&self) -> Option<GitVersion> {
        *self
            .installed_git_version
            .get_or_init(detect_installed_git_version)
    }

    fn git_supports_curlopt_resolve(&self) -> bool {
        match self.installed_git_version() {
            Some(version) if version.supports_curlopt_resolve() => true,
            Some(version) => {
                tracing::debug!(
                    "git {version} is older than 2.37; pinning https git sources through a local CONNECT proxy"
                );
                false
            }
            None => false,
        }
    }

    fn http_proxy_configured(&self, url: &str) -> bool {
        #[cfg(test)]
        if let Some(configured) = self.http_proxy_override {
            return configured;
        }
        has_configured_http_proxy(url)
    }

    fn ssh_base_command(&self) -> SshBaseCommand {
        #[cfg(test)]
        if let Some(base) = &self.ssh_base_override {
            return base.clone();
        }
        SshBaseCommand::resolve()
    }

    fn prepare_command_plan(
        &self,
        url: &str,
        pinned_address: Option<&PinnedGitAddress>,
    ) -> Result<PinnedCommandPlan> {
        let is_https =
            pinned_address.is_some_and(|pin| pin.transport() == PinnedGitTransport::Https);
        let is_ssh = pinned_address.is_some_and(|pin| pin.transport() == PinnedGitTransport::Ssh);
        let supports_curlopt_resolve = is_https && self.git_supports_curlopt_resolve();
        let http_proxy_configured =
            is_https && !supports_curlopt_resolve && self.http_proxy_configured(url);
        let ssh_base = if is_ssh {
            self.ssh_base_command()
        } else {
            SshBaseCommand::Program("ssh".to_string())
        };
        PinnedCommandPlan::prepare(
            url,
            pinned_address,
            supports_curlopt_resolve,
            http_proxy_configured,
            ssh_base,
        )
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
    /// Returns the checked addresses to pin git to when the source is named by
    /// a downloaded config and uses a host name.
    pub(crate) fn check_source_address(
        &self,
        url: &str,
        source: &UrlSource,
    ) -> std::result::Result<Option<PinnedGitAddress>, ConnectRefusal> {
        check_git_source_address(url, source, &self.host_lookup)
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
            self.update_repo(url, &repo_path, git_ref, pinned_address)?;
        } else {
            self.clone_repo(url, &repo_path, git_ref, pinned_address)?;
        }

        let commit_sha = self.get_head_sha(&repo_path)?;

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
            let output = base_git_command()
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

        let plan = self.prepare_command_plan(url, pinned_address)?;
        let path_text = path.to_string_lossy().into_owned();
        let output = plan.run_git(|cmd| {
            self.apply_test_git_config(cmd);
            cmd.args(["clone", "--depth", "1"]);
            if let Some(r) = git_ref {
                cmd.args(["--branch", r]);
            }
            cmd.args([url, &path_text]);
        })?;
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
        url: &str,
        path: &PathBuf,
        git_ref: Option<&str>,
        pinned_address: Option<&PinnedGitAddress>,
    ) -> Result<()> {
        let plan = self.prepare_command_plan(url, pinned_address)?;
        let output = plan.run_git(|cmd| {
            self.apply_test_git_config(cmd);
            cmd.args(["fetch", "origin"]).current_dir(path);
        })?;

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

        let output = base_git_command()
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

    fn get_head_sha(&self, path: &PathBuf) -> Result<String> {
        let output = base_git_command()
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
    use super::super::git_pin::test_helpers::{
        git_ssh_command_env, make_executable, shell_path, ssh_base_with_config,
    };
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
            PinnedGitTransport::Https,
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

    fn prepared_command(
        url: &str,
        pinned: Option<&PinnedGitAddress>,
        supports_curlopt_resolve: bool,
        http_proxy_configured: bool,
    ) -> std::process::Command {
        let plan = PinnedCommandPlan::prepare(
            url,
            pinned,
            supports_curlopt_resolve,
            http_proxy_configured,
            SshBaseCommand::Program("ssh".to_string()),
        )
        .unwrap();
        plan.build_command(0)
    }

    #[test]
    fn git_commands_for_a_pinned_source_resolve_its_host_to_the_checked_address() {
        let command = prepared_command(
            "https://templates.example/org/templates.git",
            Some(&pinned_templates_address()),
            true,
            false,
        );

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
        let command = prepared_command(
            "https://templates.example/org/templates.git",
            None,
            true,
            false,
        );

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
    fn https_sources_named_by_downloaded_config_are_also_pinned_on_git_older_than_2_37() {
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_on_git(&temp, GitVersion::new(2, 36, 6));

        let checked = fetcher.check_source_address(
            "https://templates.example/org/templates.git",
            &named_by_downloaded_config(),
        );

        assert_eq!(checked, Ok(Some(pinned_templates_address())));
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
    fn ssh_and_git_protocol_sources_named_by_downloaded_config_are_pinned() {
        let temp = TempDir::new().unwrap();
        let fetcher = fetcher_on_git(&temp, GitVersion::new(2, 50, 1));
        let address = vec![std::net::IpAddr::from([203, 0, 113, 10])];

        for (url, transport, port) in [
            (
                "ssh://git@templates.example/org/templates.git",
                PinnedGitTransport::Ssh,
                22,
            ),
            (
                "ssh://git@templates.example:2222/org/templates.git",
                PinnedGitTransport::Ssh,
                2222,
            ),
            (
                "git@templates.example:org/templates.git",
                PinnedGitTransport::Ssh,
                22,
            ),
            (
                "git://templates.example/org/templates.git",
                PinnedGitTransport::Git,
                9418,
            ),
        ] {
            let checked = fetcher.check_source_address(url, &named_by_downloaded_config());

            assert_eq!(
                checked,
                Ok(Some(PinnedGitAddress::new(
                    transport,
                    "templates.example",
                    port,
                    address.clone()
                ))),
                "{url}"
            );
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
            PinnedGitTransport::Https,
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
            PinnedGitTransport::Https,
            "templates.example",
            443,
            vec![
                std::net::IpAddr::from([203, 0, 113, 10]),
                std::net::IpAddr::from([203, 0, 113, 11]),
            ],
        );

        let command = prepared_command(
            "https://templates.example/org/templates.git",
            Some(&pinned),
            true,
            false,
        );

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
        for (pinned, supports_curlopt) in [
            (None, true),
            (Some(pinned_templates_address()), true),
            (Some(pinned_templates_address()), false),
        ] {
            let command = prepared_command(
                "https://templates.example/org/templates.git",
                pinned.as_ref(),
                supports_curlopt,
                false,
            );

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

    fn init_existing_clone(fetcher: &GitFetcher, url: &str) {
        let existing_clone = fetcher.repo_path(url);
        std::fs::create_dir_all(&existing_clone).unwrap();
        for args in [
            vec!["init", "--quiet"],
            vec!["remote", "add", "origin", url],
        ] {
            let status = std::process::Command::new("git")
                .args(&args)
                .current_dir(&existing_clone)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        }
    }

    fn accept_with_timeout(
        listener: &std::net::TcpListener,
        timeout: std::time::Duration,
    ) -> std::net::TcpStream {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    return stream;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "timed out waiting for connection to checked address"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => panic!("unexpected accept error: {error}"),
            }
        }
    }

    fn capture_single_tcp_request() -> (u16, std::thread::JoinHandle<Vec<u8>>) {
        use std::io::Read;
        use std::net::{Ipv4Addr, TcpListener};

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let mut stream = accept_with_timeout(&listener, std::time::Duration::from_secs(5));
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut buf = [0u8; 2048];
            let count = stream.read(&mut buf).unwrap_or(0);
            buf[..count].to_vec()
        });
        (port, handle)
    }

    fn write_isolated_ssh_wrapper(dir: &Path) -> PathBuf {
        let empty_config = dir.join("empty-ssh-config");
        std::fs::write(&empty_config, "").unwrap();
        let script_path = dir.join("isolated-ssh.sh");
        std::fs::write(
            &script_path,
            format!(
                "#!/bin/sh\nexec ssh -F '{}' \"$@\"\n",
                shell_path(&empty_config)
            ),
        )
        .unwrap();
        make_executable(&script_path);
        script_path
    }

    #[test]
    fn pinned_ssh_url_clone_connects_to_checked_address_without_dns() {
        let (port, handle) = capture_single_tcp_request();
        let temp = TempDir::new().unwrap();
        let isolated_ssh = write_isolated_ssh_wrapper(temp.path());
        let fetcher = GitFetcher::new(temp.path().join("clones"))
            .with_isolated_git_config_for_tests(temp.path())
            .with_ssh_program_for_tests(isolated_ssh.to_string_lossy().replace('\\', "/"));
        let pinned = PinnedGitAddress::new(
            PinnedGitTransport::Ssh,
            "templates.example",
            port,
            vec![
                "::1".parse().unwrap(),
                std::net::IpAddr::from([127, 0, 0, 1]),
            ],
        );
        let url = format!("ssh://git@templates.example:{port}/org/templates.git");

        let result = fetcher.fetch_checked_source(&url, None, Some(&pinned));

        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("Git clone failed: "));
        let banner = handle.join().unwrap();
        assert!(
            banner.starts_with(b"SSH-2.0-"),
            "expected SSH client banner on checked address, got: {:?}",
            String::from_utf8_lossy(&banner)
        );
    }

    #[test]
    fn pinned_ssh_url_update_connects_to_checked_address_without_dns() {
        let (port, handle) = capture_single_tcp_request();
        let temp = TempDir::new().unwrap();
        let isolated_ssh = write_isolated_ssh_wrapper(temp.path());
        let fetcher = GitFetcher::new(temp.path().join("clones"))
            .with_isolated_git_config_for_tests(temp.path())
            .with_ssh_program_for_tests(isolated_ssh.to_string_lossy().replace('\\', "/"));
        let url = format!("ssh://git@templates.example:{port}/org/templates.git");
        init_existing_clone(&fetcher, &url);
        let pinned = PinnedGitAddress::new(
            PinnedGitTransport::Ssh,
            "templates.example",
            port,
            vec![std::net::IpAddr::from([127, 0, 0, 1])],
        );

        let result = fetcher.fetch_checked_source(&url, None, Some(&pinned));

        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("Git fetch failed: "));
        let banner = handle.join().unwrap();
        assert!(
            banner.starts_with(b"SSH-2.0-"),
            "expected SSH client banner on checked address, got: {:?}",
            String::from_utf8_lossy(&banner)
        );
    }

    #[test]
    fn pinned_ssh_command_preserves_host_key_verification_for_original_hostname() {
        let temp = TempDir::new().unwrap();
        let ssh_base = ssh_base_with_config(
            temp.path(),
            "Host templates.example\n  CanonicalizeHostname yes\n",
        );

        for (port, url, expected_alias) in [
            (
                22u16,
                "ssh://git@templates.example/org/templates.git",
                "templates.example",
            ),
            (
                2222u16,
                "ssh://git@templates.example:2222/org/templates.git",
                "[templates.example]:2222",
            ),
        ] {
            let pinned = PinnedGitAddress::new(
                PinnedGitTransport::Ssh,
                "templates.example",
                port,
                vec![std::net::IpAddr::from([203, 0, 113, 10])],
            );
            let plan =
                PinnedCommandPlan::prepare(url, Some(&pinned), true, false, ssh_base.clone())
                    .unwrap();
            let ssh_cmd = git_ssh_command_env(&plan.build_command(0));

            assert!(!ssh_cmd
                .to_ascii_lowercase()
                .contains("stricthostkeychecking"));
            assert!(!ssh_cmd.to_ascii_lowercase().contains("userknownhostsfile"));

            let port_arg = if port == 22 {
                String::new()
            } else {
                format!(" -p {port}")
            };
            let shell_invocation = format!("{ssh_cmd} -G{port_arg} git@templates.example");
            let output = std::process::Command::new("sh")
                .args(["-c", &shell_invocation])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "evaluating GIT_SSH_COMMAND with ssh -G failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.lines().any(|line| line == "hostname 203.0.113.10"),
                "expected checked IP hostname, got:\n{stdout}"
            );
            assert!(
                stdout
                    .lines()
                    .any(|line| line == format!("hostkeyalias {expected_alias}")),
                "expected original host key alias {expected_alias}, got:\n{stdout}"
            );
            assert!(
                stdout
                    .lines()
                    .any(|line| line == "canonicalizehostname false"),
                "expected CanonicalizeHostname disabled, got:\n{stdout}"
            );
            assert!(
                !stdout.lines().any(|line| line == "stricthostkeychecking no"
                    || line == "stricthostkeychecking off"),
                "host key verification must stay enabled, got:\n{stdout}"
            );
        }
    }

    #[test]
    fn pinned_ssh_host_key_alias_matches_custom_port_in_ssh_config() {
        let temp = TempDir::new().unwrap();
        let ssh_base = ssh_base_with_config(temp.path(), "Host templates.example\n  Port 2222\n");
        let pinned = PinnedGitAddress::new(
            PinnedGitTransport::Ssh,
            "templates.example",
            22,
            vec![std::net::IpAddr::from([203, 0, 113, 10])],
        );

        let plan = PinnedCommandPlan::prepare(
            "git@templates.example:org/templates.git",
            Some(&pinned),
            true,
            false,
            ssh_base,
        )
        .unwrap();
        let ssh_cmd = git_ssh_command_env(&plan.build_command(0));

        let output = std::process::Command::new("sh")
            .args(["-c", &format!("{ssh_cmd} -G git@templates.example")])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "ssh -G failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.lines().any(|line| line == "port 2222"),
            "expected ssh_config port 2222, got:\n{stdout}"
        );
        assert!(
            stdout.lines().any(|line| line == "hostname 203.0.113.10"),
            "expected checked IP hostname, got:\n{stdout}"
        );
        assert!(
            stdout
                .lines()
                .any(|line| line == "hostkeyalias [templates.example]:2222"),
            "expected bracketed HostKeyAlias matching ssh_config port 2222, got:\n{stdout}"
        );
    }

    #[test]
    fn pinned_ssh_keeps_user_configured_host_key_alias() {
        let temp = TempDir::new().unwrap();
        let ssh_base = ssh_base_with_config(
            temp.path(),
            "Host templates.example\n  HostKeyAlias team-templates\n",
        );
        let pinned = PinnedGitAddress::new(
            PinnedGitTransport::Ssh,
            "templates.example",
            22,
            vec![std::net::IpAddr::from([203, 0, 113, 10])],
        );

        let plan = PinnedCommandPlan::prepare(
            "git@templates.example:org/templates.git",
            Some(&pinned),
            true,
            false,
            ssh_base,
        )
        .unwrap();
        let ssh_cmd = git_ssh_command_env(&plan.build_command(0));

        let output = std::process::Command::new("sh")
            .args(["-c", &format!("{ssh_cmd} -G git@templates.example")])
            .output()
            .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.lines().any(|line| line == "hostname 203.0.113.10"));
        assert!(stdout
            .lines()
            .any(|line| line == "hostkeyalias team-templates"));
    }

    #[test]
    fn pinned_ssh_respects_user_ssh_config_hostname_override() {
        let temp = TempDir::new().unwrap();
        let ssh_base = ssh_base_with_config(
            temp.path(),
            "Host templates.example\n  Hostname ssh.templates.example\n  Port 443\n",
        );
        let pinned = PinnedGitAddress::new(
            PinnedGitTransport::Ssh,
            "templates.example",
            22,
            vec![std::net::IpAddr::from([203, 0, 113, 10])],
        );

        for url in [
            "git@templates.example:org/templates.git",
            "ssh://git@[templates.example]/org/templates.git",
        ] {
            let plan =
                PinnedCommandPlan::prepare(url, Some(&pinned), true, false, ssh_base.clone())
                    .unwrap();
            let command = plan.build_command(0);

            assert_eq!(
                command_arguments(&command),
                ["-c", "http.followRedirects=false"],
                "{url}"
            );
            assert!(
                command.get_envs().all(|(k, _)| k != "GIT_SSH_COMMAND"),
                "{url}"
            );
        }
    }

    fn write_ssh_recorder_script(dir: &Path, log_path: &Path) -> PathBuf {
        let script_path = dir.join("fake-ssh.sh");
        let escaped_log = shell_path(log_path);
        let script = format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" -G \"*)\n    printf 'port 22\\n'\n    exit 0\n    ;;\nesac\nprintf '%s\\n' \"$*\" >> '{escaped_log}'\ncase \"$*\" in\n  *Hostname=203.0.113.10*)\n    printf 'ssh: connect to host 203.0.113.10 port 22: Connection refused\\n' >&2\n    exit 255\n    ;;\n  *)\n    printf 'Host key verification failed.\\n' >&2\n    exit 255\n    ;;\nesac\n"
        );
        std::fs::write(&script_path, script).unwrap();
        make_executable(&script_path);
        script_path
    }

    #[test]
    fn pinned_scp_ssh_clone_and_update_use_checked_address_and_original_host_key_alias() {
        let temp = TempDir::new().unwrap();
        let log_path = temp.path().join("ssh-calls.log");
        let fake_ssh = write_ssh_recorder_script(temp.path(), &log_path);
        let fetcher = GitFetcher::new(temp.path().join("clones"))
            .with_isolated_git_config_for_tests(temp.path())
            .with_ssh_program_for_tests(fake_ssh.to_string_lossy().replace('\\', "/"));
        let url = "git@templates.example:org/templates.git";
        let pinned = PinnedGitAddress::new(
            PinnedGitTransport::Ssh,
            "templates.example",
            22,
            vec![
                std::net::IpAddr::from([203, 0, 113, 10]),
                std::net::IpAddr::from([203, 0, 113, 11]),
                std::net::IpAddr::from([203, 0, 113, 12]),
            ],
        );

        let clone_result = fetcher.fetch_checked_source(url, None, Some(&pinned));
        assert!(clone_result
            .unwrap_err()
            .to_string()
            .contains("Host key verification failed."));

        let calls: Vec<String> = std::fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(
            calls.len(),
            2,
            "expected retry on connect failure and stop on host key failure, got: {calls:?}"
        );
        assert!(calls[0].contains("-o Hostname=203.0.113.10"));
        assert!(calls[0].contains("-o HostKeyAlias=templates.example"));
        assert!(calls[0].contains("-o CanonicalizeHostname=no"));
        assert!(calls[0].contains("git@templates.example"));
        assert!(calls[1].contains("-o Hostname=203.0.113.11"));
        assert!(calls[1].contains("-o HostKeyAlias=templates.example"));
        assert!(calls[1].contains("git@templates.example"));

        std::fs::write(&log_path, "").unwrap();
        init_existing_clone(&fetcher, url);
        let update_pin = PinnedGitAddress::new(
            PinnedGitTransport::Ssh,
            "templates.example",
            22,
            vec![std::net::IpAddr::from([203, 0, 113, 11])],
        );

        let update_result = fetcher.fetch_checked_source(url, None, Some(&update_pin));
        assert!(update_result
            .unwrap_err()
            .to_string()
            .starts_with("Git fetch failed: "));
        let update_log = std::fs::read_to_string(&log_path).unwrap();
        assert!(update_log.contains("-o Hostname=203.0.113.11"));
        assert!(update_log.contains("-o HostKeyAlias=templates.example"));
        assert!(update_log.contains("git@templates.example"));
    }

    #[test]
    fn pinned_ssh_preserves_custom_user_ssh_command_flags() {
        let temp = TempDir::new().unwrap();
        let log_path = temp.path().join("ssh-custom-calls.log");
        let fake_ssh = write_ssh_recorder_script(temp.path(), &log_path);
        let custom_ssh = format!("'{}' -i /tmp/custom-identity", shell_path(&fake_ssh));
        let fetcher = GitFetcher::new(temp.path().join("clones"))
            .with_isolated_git_config_for_tests(temp.path())
            .with_ssh_shell_command_for_tests(custom_ssh);
        let pinned = PinnedGitAddress::new(
            PinnedGitTransport::Ssh,
            "templates.example",
            22,
            vec![std::net::IpAddr::from([203, 0, 113, 11])],
        );

        let result = fetcher.fetch_checked_source(
            "git@templates.example:org/templates.git",
            None,
            Some(&pinned),
        );

        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Host key verification failed."));
        let logged = std::fs::read_to_string(&log_path).unwrap();
        assert!(logged.contains("-i /tmp/custom-identity"));
        assert!(logged.contains("-o Hostname=203.0.113.11"));
        assert!(logged.contains("-o HostKeyAlias=templates.example"));
        assert!(logged.contains("-o CanonicalizeHostname=no"));
    }

    #[test]
    fn pinned_git_protocol_clone_connects_to_checked_address_and_keeps_host_header() {
        let (port, handle) = capture_single_tcp_request();
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"))
            .with_isolated_git_config_for_tests(temp.path());
        let pinned = PinnedGitAddress::new(
            PinnedGitTransport::Git,
            "templates.example",
            port,
            vec![
                "::1".parse().unwrap(),
                std::net::IpAddr::from([127, 0, 0, 1]),
            ],
        );
        let url = format!("git://Templates.Example:{port}/org/templates.git");

        let result = fetcher.fetch_checked_source(&url, None, Some(&pinned));

        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("Git clone failed: "));
        let request = handle.join().unwrap();
        let expected_needle =
            format!("git-upload-pack /org/templates.git\0host=templates.example:{port}\0");
        assert!(
            request
                .windows(expected_needle.len())
                .any(|window| window == expected_needle.as_bytes()),
            "expected rewritten git:// request with original host, got: {:?}",
            String::from_utf8_lossy(&request)
        );
    }

    #[test]
    fn pinned_git_protocol_update_connects_to_checked_address_without_dns() {
        let (port, handle) = capture_single_tcp_request();
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"))
            .with_isolated_git_config_for_tests(temp.path());
        let url = format!("git://templates.example:{port}/org/templates.git");
        init_existing_clone(&fetcher, &url);
        let pinned = PinnedGitAddress::new(
            PinnedGitTransport::Git,
            "templates.example",
            port,
            vec![std::net::IpAddr::from([127, 0, 0, 1])],
        );

        let result = fetcher.fetch_checked_source(&url, None, Some(&pinned));

        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("Git fetch failed: "));
        let request = handle.join().unwrap();
        let expected_needle =
            format!("git-upload-pack /org/templates.git\0host=templates.example:{port}\0");
        assert!(
            request
                .windows(expected_needle.len())
                .any(|window| window == expected_needle.as_bytes()),
            "expected rewritten git:// fetch request with original host, got: {:?}",
            String::from_utf8_lossy(&request)
        );
    }

    fn start_local_git_protocol_server(
        bare_repo: PathBuf,
    ) -> (u16, std::thread::JoinHandle<String>) {
        use std::io::Read;
        use std::net::{Ipv4Addr, TcpListener};
        use std::process::Stdio;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let mut stream = accept_with_timeout(&listener, std::time::Duration::from_secs(5));
            let mut len_buf = [0u8; 4];
            stream.read_exact(&mut len_buf).unwrap();
            let total_len =
                usize::from_str_radix(std::str::from_utf8(&len_buf).unwrap(), 16).unwrap();
            let mut payload = vec![0u8; total_len - 4];
            stream.read_exact(&mut payload).unwrap();
            let received = String::from_utf8_lossy(&payload).into_owned();

            let mut child = std::process::Command::new("git")
                .args(["upload-pack", "--strict"])
                .arg(&bare_repo)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();

            let mut child_stdin = child.stdin.take().unwrap();
            let mut child_stdout = child.stdout.take().unwrap();
            let mut stream_reader = stream.try_clone().unwrap();
            let to_child = std::thread::spawn(move || {
                let _ = std::io::copy(&mut stream_reader, &mut child_stdin);
            });
            let _ = std::io::copy(&mut child_stdout, &mut stream);
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let _ = to_child.join();
            let _ = child.wait();
            received
        });
        (port, handle)
    }

    #[test]
    fn pinned_git_protocol_full_clone_succeeds_through_proxy_and_keeps_original_remote_url() {
        let _lock = GIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = TempDir::new().unwrap();
        let bare_path = create_bare_repo(temp.path());
        let (port, server_handle) = start_local_git_protocol_server(bare_path);

        let fetcher = GitFetcher::new(temp.path().join("clones"));
        let url = format!("git://templates.example:{port}/org/templates.git");
        let pinned = PinnedGitAddress::new(
            PinnedGitTransport::Git,
            "templates.example",
            port,
            vec![std::net::IpAddr::from([127, 0, 0, 1])],
        );

        let result = fetcher
            .fetch_checked_source(&url, Some("main"), Some(&pinned))
            .unwrap();

        assert!(result.local_path.join("templates/node.yml").exists());
        assert_eq!(result.commit_sha.len(), 40);

        let received = server_handle.join().unwrap();
        assert!(
            received.contains(&format!("host=templates.example:{port}\0")),
            "expected original host in git:// handshake, got: {received:?}"
        );

        let stored_url = std::process::Command::new("git")
            .args(["remote", "get-url", "origin"])
            .current_dir(&result.local_path)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&stored_url.stdout).trim(), url);
    }

    #[test]
    fn pinned_https_clone_on_git_older_than_2_37_connects_only_to_checked_address_with_sni() {
        let (port, handle) = capture_single_tcp_request();
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"))
            .with_isolated_git_config_for_tests(temp.path())
            .with_installed_git_version_for_tests(GitVersion::new(2, 36, 6))
            .with_http_proxy_configured_for_tests(false);
        let pinned = PinnedGitAddress::new(
            PinnedGitTransport::Https,
            "templates.example",
            port,
            vec![
                "::1".parse().unwrap(),
                std::net::IpAddr::from([127, 0, 0, 1]),
            ],
        );
        let url = format!("https://templates.example:{port}/org/templates.git");

        let result = fetcher.fetch_checked_source(&url, None, Some(&pinned));

        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("Git clone failed: "));
        let client_hello = handle.join().unwrap();
        assert!(
            client_hello.first() == Some(&0x16),
            "expected TLS ClientHello on checked address, got: {client_hello:?}"
        );
        assert!(
            client_hello
                .windows(b"templates.example".len())
                .any(|window| window == b"templates.example"),
            "expected TLS SNI to preserve original hostname"
        );
    }

    #[test]
    fn pinned_https_update_with_unknown_git_version_connects_only_to_checked_address() {
        let (port, handle) = capture_single_tcp_request();
        let temp = TempDir::new().unwrap();
        let fetcher = GitFetcher::new(temp.path().join("clones"))
            .with_isolated_git_config_for_tests(temp.path())
            .with_unknown_git_version_for_tests()
            .with_http_proxy_configured_for_tests(false);
        let url = format!("https://templates.example:{port}/org/templates.git");
        init_existing_clone(&fetcher, &url);
        let pinned = PinnedGitAddress::new(
            PinnedGitTransport::Https,
            "templates.example",
            port,
            vec![std::net::IpAddr::from([127, 0, 0, 1])],
        );

        let result = fetcher.fetch_checked_source(&url, None, Some(&pinned));

        assert!(result
            .unwrap_err()
            .to_string()
            .starts_with("Git fetch failed: "));
        let client_hello = handle.join().unwrap();
        assert_eq!(client_hello.first(), Some(&0x16));
        assert!(client_hello
            .windows(b"templates.example".len())
            .any(|window| window == b"templates.example"));
    }

    #[test]
    fn old_git_leaves_user_http_proxy_untouched_when_one_is_configured() {
        let command = prepared_command(
            "https://templates.example/org/templates.git",
            Some(&pinned_templates_address()),
            false,
            true,
        );

        assert_eq!(
            command_arguments(&command),
            ["-c", "http.followRedirects=false"]
        );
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
            PinnedGitTransport::Https,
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
