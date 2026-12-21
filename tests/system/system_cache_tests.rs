//! Comprehensive system tests for `bivvy cache`.
//!
//! Tests cache management subcommands: `list`, `stats`, `clear`, and their
//! flag variants.  Each test is isolated by setting `HOME` and
//! `XDG_CACHE_HOME` to a temp directory so the cache is deterministic.
//!
//! When a test needs a non-empty cache, it seeds entries directly through
//! `bivvy::cache::CacheStore` pointing at the same isolated directory the
//! spawned binary will read from.
#![cfg(unix)]

use super::helpers::*;
use assert_cmd::cargo::cargo_bin;
use bivvy::cache::CacheStore;
use expectrl::Session;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;

/// Compute the cache directory that a child `bivvy` process will use when
/// spawned with the given `HOME` and `XDG_CACHE_HOME` set to `home`.
///
/// This mirrors `bivvy::cache::default_cache_dir()` on both macOS and
/// Linux so tests can seed entries the binary will actually read.
fn isolated_cache_dir(home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        home.join("Library")
            .join("Caches")
            .join("bivvy")
            .join("templates")
    }
    #[cfg(not(target_os = "macos"))]
    {
        home.join("bivvy").join("templates")
    }
}

/// Build a `CacheStore` pointing at the isolated cache dir for `home`.
fn isolated_store(home: &Path) -> CacheStore {
    let dir = isolated_cache_dir(home);
    std::fs::create_dir_all(&dir).unwrap();
    CacheStore::new(dir)
}

/// Spawn `bivvy` in a PTY with `HOME` and `XDG_CACHE_HOME` overridden.
///
/// This isolates the cache from the user's real `~/.cache/bivvy/` (or
/// `~/Library/Caches/bivvy/` on macOS), giving each test a
/// deterministically empty cache — or a deterministically seeded one
/// when combined with [`isolated_store`].
fn spawn_cache_isolated(args: &[&str], home: &Path) -> Session {
    let bin = cargo_bin("bivvy");
    let mut cmd = Command::new(bin);
    cmd.args(args);
    cmd.env("HOME", home);
    cmd.env("XDG_CACHE_HOME", home);
    cmd.env_remove("XDG_DATA_HOME");
    let mut session = Session::spawn(cmd).expect("Failed to spawn bivvy");
    session.set_expect_timeout(Some(Duration::from_secs(30)));
    session
}

/// Run `bivvy cache <subcommand>` non-interactively under the isolated
/// environment and return `(stdout, stderr, exit_code)`.
///
/// Used for help / error tests where we want deterministic captured
/// output suitable for snapshotting.
fn run_cache_isolated(args: &[&str], home: &Path) -> (String, String, i32) {
    let bin = cargo_bin("bivvy");
    let output = Command::new(bin)
        .args(args)
        .env("HOME", home)
        .env("XDG_CACHE_HOME", home)
        .env_remove("XDG_DATA_HOME")
        .output()
        .expect("Failed to run bivvy");
    let stdout = strip_ansi(&String::from_utf8_lossy(&output.stdout));
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    let code = output.status.code().unwrap_or(-1);
    (stdout, stderr, code)
}

/// `cache stats` on an empty isolated cache prints the header, every
/// documented field with zero values, a location line, and exits 0.
#[test]
fn cache_stats_empty_shows_all_fields_and_exits_zero() {
    let home = TempDir::new().unwrap();
    let mut s = spawn_cache_isolated(&["cache", "stats"], home.path());

    s.expect("Cache Statistics:").unwrap();
    s.expect("  Total entries: 0").unwrap();
    s.expect("  Fresh: 0").unwrap();
    s.expect("  Expired: 0").unwrap();
    s.expect("  Total size: 0 bytes").unwrap();
    s.expect("  Location: ").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);
}

/// `cache stats` on a cache seeded with one fresh and one expired entry
/// reports both correctly, reports the combined byte total, and exits 0.
#[test]
fn cache_stats_with_fresh_and_expired_entries() {
    let home = TempDir::new().unwrap();

    let store = isolated_store(home.path());
    store
        .store("http:https://example.com", "rust-fresh", "12345", 3600)
        .unwrap();
    store
        .store("http:https://example.com", "rust-old", "abc", 0)
        .unwrap();

    let mut s = spawn_cache_isolated(&["cache", "stats"], home.path());

    s.expect("Cache Statistics:").unwrap();
    s.expect("  Total entries: 2").unwrap();
    s.expect("  Fresh: 1").unwrap();
    s.expect("  Expired: 1").unwrap();
    s.expect("  Total size: 8 bytes").unwrap();
    s.expect("  Location: ").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);
}

/// `cache list` on an empty cache prints the empty message and exits 0.
#[test]
fn cache_list_empty_shows_message_and_exits_zero() {
    let home = TempDir::new().unwrap();
    let mut s = spawn_cache_isolated(&["cache", "list"], home.path());

    s.expect("Cache is empty").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);
}

/// `cache list --verbose` on empty cache prints the empty message.
#[test]
fn cache_list_verbose_empty_exits_zero() {
    let home = TempDir::new().unwrap();
    let mut s = spawn_cache_isolated(&["cache", "list", "--verbose"], home.path());

    s.expect("Cache is empty").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);
}

/// `cache list --json` on empty cache prints the empty message.
#[test]
fn cache_list_json_empty_exits_zero() {
    let home = TempDir::new().unwrap();
    let mut s = spawn_cache_isolated(&["cache", "list", "--json"], home.path());

    s.expect("Cache is empty").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);
}

/// `cache list --verbose --json` on empty cache prints the empty message.
#[test]
fn cache_list_verbose_and_json_empty_exits_zero() {
    let home = TempDir::new().unwrap();
    let mut s = spawn_cache_isolated(&["cache", "list", "--verbose", "--json"], home.path());

    s.expect("Cache is empty").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);
}

/// `cache list` on a seeded cache prints one entry-count header line per
/// template and the fresh/expired status for each.
#[test]
fn cache_list_shows_seeded_entries_with_status() {
    let home = TempDir::new().unwrap();
    let store = isolated_store(home.path());
    store
        .store("http:https://example.com", "cargo-setup", "content", 3600)
        .unwrap();
    store
        .store("http:https://example.com", "git-hooks", "content", 0)
        .unwrap();

    let mut s = spawn_cache_isolated(&["cache", "list"], home.path());

    let text = read_to_eof(&mut s);
    assert!(
        text.contains("2 cached entries:"),
        "Expected count header, got:\n{text}"
    );
    assert!(
        text.contains("  cargo-setup [fresh] "),
        "Expected fresh cargo-setup entry, got:\n{text}"
    );
    assert!(
        text.contains("  git-hooks [expired] expired"),
        "Expected expired git-hooks entry, got:\n{text}"
    );
    assert_exit_code(&s, 0);
}

/// `cache list --verbose` on a seeded cache prints every documented
/// verbose field (Status, TTL, Size) for each entry.
#[test]
fn cache_list_verbose_shows_all_fields_for_seeded_entry() {
    let home = TempDir::new().unwrap();
    let store = isolated_store(home.path());
    store
        .store("http:https://example.com", "rust-toolchain", "hello", 3600)
        .unwrap();

    let mut s = spawn_cache_isolated(&["cache", "list", "--verbose"], home.path());

    s.expect("1 cached entries:").unwrap();
    s.expect("  rust-toolchain (http:https://example.com)")
        .unwrap();
    s.expect("    Status: fresh").unwrap();
    s.expect("    TTL: ").unwrap();
    s.expect("    Size: 5 bytes").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);
}

/// `cache list --json` on a seeded cache emits parseable JSON describing
/// the entries.  We parse it to catch structural regressions instead of
/// string matching.
#[test]
fn cache_list_json_output_is_parseable_and_correct() {
    let home = TempDir::new().unwrap();
    let store = isolated_store(home.path());
    store
        .store("http:https://example.com", "alpha", "aaa", 3600)
        .unwrap();
    store
        .store("http:https://example.com", "beta", "bbbbb", 3600)
        .unwrap();

    let (stdout, _stderr, code) = run_cache_isolated(&["cache", "list", "--json"], home.path());
    assert_eq!(code, 0, "cache list --json should exit 0, stdout: {stdout}");

    let start = stdout.find('[').expect("JSON array not found in stdout");
    let end = stdout
        .rfind(']')
        .expect("JSON array end not found in stdout");
    let json_slice = &stdout[start..=end];
    let parsed: serde_json::Value =
        serde_json::from_str(json_slice).expect("list --json must emit valid JSON");

    let arr = parsed.as_array().expect("JSON root must be an array");
    assert_eq!(arr.len(), 2, "expected exactly 2 entries");

    for entry in arr {
        assert!(entry.get("source_id").is_some(), "missing source_id");
        assert!(
            entry.get("template_name").is_some(),
            "missing template_name"
        );
        assert!(entry.get("metadata").is_some(), "missing metadata block");
    }

    let names: Vec<&str> = arr
        .iter()
        .map(|e| e["template_name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"alpha"));
    assert!(names.contains(&"beta"));
}

/// `cache clear --expired` on an empty cache reports 0 cleared entries
/// and exits 0.
#[test]
fn cache_clear_expired_on_empty_cache_reports_zero() {
    let home = TempDir::new().unwrap();
    let mut s = spawn_cache_isolated(&["cache", "clear", "--expired"], home.path());

    s.expect("Cleared 0 expired entries").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);
}

/// `cache clear --expired` on a seeded cache removes only expired entries
/// and leaves fresh ones intact.
#[test]
fn cache_clear_expired_removes_only_expired() {
    let home = TempDir::new().unwrap();
    let store = isolated_store(home.path());
    store
        .store("http:https://example.com", "keep-me", "fresh", 3600)
        .unwrap();
    store
        .store("http:https://example.com", "drop-me", "stale", 0)
        .unwrap();

    let mut s = spawn_cache_isolated(&["cache", "clear", "--expired"], home.path());
    s.expect("Cleared 1 expired entries").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);

    let remaining = store.list().unwrap();
    assert_eq!(remaining.len(), 1, "only fresh entry should remain");
    assert_eq!(remaining[0].template_name, "keep-me");
}

/// `cache clear --force` on an empty cache reports already-empty and
/// exits 0.
#[test]
fn cache_clear_force_on_empty_cache_reports_already_empty() {
    let home = TempDir::new().unwrap();
    let mut s = spawn_cache_isolated(&["cache", "clear", "--force"], home.path());

    s.expect("Cache is already empty").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);
}

/// Bare `cache clear` on an empty cache reports already-empty without
/// prompting and exits 0.
#[test]
fn cache_clear_bare_on_empty_cache_does_not_prompt() {
    let home = TempDir::new().unwrap();
    let mut s = spawn_cache_isolated(&["cache", "clear"], home.path());

    s.expect("Cache is already empty").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);
}

/// `cache clear --force` on a seeded cache clears every entry without
/// prompting, reports the count, and exits 0.  The side effect is
/// verified by reading the store back.
#[test]
fn cache_clear_force_wipes_seeded_cache() {
    let home = TempDir::new().unwrap();
    let store = isolated_store(home.path());
    store
        .store("http:https://example.com", "one", "x", 3600)
        .unwrap();
    store
        .store("http:https://example.com", "two", "y", 3600)
        .unwrap();
    store
        .store("http:https://example.com", "three", "z", 3600)
        .unwrap();

    let mut s = spawn_cache_isolated(&["cache", "clear", "--force"], home.path());
    s.expect("Cleared 3 entries").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);

    let remaining = store.list().unwrap();
    assert!(
        remaining.is_empty(),
        "cache clear --force should leave store empty, found {remaining:?}"
    );
}

/// After clearing expired on an empty cache, stats still report zero.
/// This verifies both phases independently (clear, then stats).
#[test]
fn cache_stats_after_clear_expired_shows_zero() {
    let home = TempDir::new().unwrap();

    let mut s = spawn_cache_isolated(&["cache", "clear", "--expired"], home.path());
    s.expect("Cleared 0 expired entries").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);

    let mut s = spawn_cache_isolated(&["cache", "stats"], home.path());
    s.expect("Cache Statistics:").unwrap();
    s.expect("  Total entries: 0").unwrap();
    s.expect("  Fresh: 0").unwrap();
    s.expect("  Expired: 0").unwrap();
    s.expect("  Total size: 0 bytes").unwrap();
    s.expect("  Location: ").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);
}

/// Full lifecycle against a seeded cache: `stats` shows the seeded count,
/// `clear --force` wipes it, and `list` then reports empty.
#[test]
fn cache_full_lifecycle_on_seeded_cache() {
    let home = TempDir::new().unwrap();
    let store = isolated_store(home.path());
    store
        .store("http:https://example.com", "lifecycle-a", "xx", 3600)
        .unwrap();
    store
        .store("http:https://example.com", "lifecycle-b", "yyyy", 3600)
        .unwrap();

    let mut s = spawn_cache_isolated(&["cache", "stats"], home.path());
    s.expect("Cache Statistics:").unwrap();
    s.expect("  Total entries: 2").unwrap();
    s.expect("  Fresh: 2").unwrap();
    s.expect("  Expired: 0").unwrap();
    s.expect("  Total size: 6 bytes").unwrap();
    s.expect("  Location: ").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);

    let mut s = spawn_cache_isolated(&["cache", "clear", "--force"], home.path());
    s.expect("Cleared 2 entries").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);

    let mut s = spawn_cache_isolated(&["cache", "list"], home.path());
    s.expect("Cache is empty").unwrap();
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);

    assert!(store.list().unwrap().is_empty());
}

/// Snapshot of `bivvy cache list --help`.
#[test]
fn cache_list_help_snapshot() {
    let home = TempDir::new().unwrap();
    let (stdout, _stderr, code) = run_cache_isolated(&["cache", "list", "--help"], home.path());
    assert_eq!(code, 0, "cache list --help should exit 0");
    insta::assert_snapshot!("cache_list_help", stdout);
}

/// Snapshot of `bivvy cache clear --help`.
#[test]
fn cache_clear_help_snapshot() {
    let home = TempDir::new().unwrap();
    let (stdout, _stderr, code) = run_cache_isolated(&["cache", "clear", "--help"], home.path());
    assert_eq!(code, 0, "cache clear --help should exit 0");
    insta::assert_snapshot!("cache_clear_help", stdout);
}

/// Snapshot of `bivvy cache stats --help`.
#[test]
fn cache_stats_help_snapshot() {
    let home = TempDir::new().unwrap();
    let (stdout, _stderr, code) = run_cache_isolated(&["cache", "stats", "--help"], home.path());
    assert_eq!(code, 0, "cache stats --help should exit 0");
    insta::assert_snapshot!("cache_stats_help", stdout);
}

/// `bivvy cache` with no subcommand is an arg-parsing error: clap
/// prints a Usage message to stderr and exits with code 2.  The full
/// stderr is snapshotted to catch wording and flag-list regressions.
#[test]
fn cache_no_subcommand_is_usage_error_with_exit_2() {
    let home = TempDir::new().unwrap();
    let (stdout, stderr, code) = run_cache_isolated(&["cache"], home.path());

    assert_eq!(
        code, 2,
        "missing subcommand should exit 2 (clap usage error), got {code}\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.is_empty(),
        "clap usage errors should write to stderr only, got stdout: {stdout}"
    );
    insta::assert_snapshot!("cache_no_subcommand_stderr", stderr);
}

/// `bivvy cache frobnicate` (unknown subcommand) is a clap error:
/// "unrecognized subcommand" on stderr, exit code 2.
#[test]
fn cache_unknown_subcommand_is_usage_error_with_exit_2() {
    let home = TempDir::new().unwrap();
    let (stdout, stderr, code) = run_cache_isolated(&["cache", "frobnicate"], home.path());

    assert_eq!(
        code, 2,
        "unknown subcommand should exit 2 (clap usage error), got {code}\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.is_empty(),
        "clap usage errors should write to stderr only, got stdout: {stdout}"
    );
    insta::assert_snapshot!("cache_unknown_subcommand_stderr", stderr);
}

/// `bivvy cache list --nope` must be rejected by clap with exit code 2,
/// not silently accepted.  Full stderr is snapshotted so that wording
/// and suggestion-list regressions are caught.
#[test]
fn cache_list_unknown_flag_is_usage_error_with_exit_2() {
    let home = TempDir::new().unwrap();
    let (stdout, stderr, code) = run_cache_isolated(&["cache", "list", "--nope"], home.path());

    assert_eq!(
        code, 2,
        "unknown flag should exit 2 (clap usage error), got {code}\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.is_empty(),
        "clap usage errors should write to stderr only, got stdout: {stdout}"
    );
    insta::assert_snapshot!("cache_list_unknown_flag_stderr", stderr);
}

/// Bare `cache clear` on a populated cache prompts and declining cancels without clearing.
#[test]
fn cache_clear_bare_populated_decline_cancels() {
    let home = TempDir::new().unwrap();
    let store = isolated_store(home.path());
    store
        .store("http:https://example.com", "one", "x", 3600)
        .unwrap();
    store
        .store("http:https://example.com", "two", "y", 3600)
        .unwrap();

    let mut s = spawn_cache_isolated(&["cache", "clear"], home.path());
    wait_and_answer(&s, "Clear 2 cached entries?", KEY_N, "Decline clear prompt");
    wait_for(&s, "Cancelled", "Should print Cancelled after declining");
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);

    assert_eq!(store.list().unwrap().len(), 2);
}

/// Bare `cache clear` on a populated cache prompts and accepting clears all entries.
#[test]
fn cache_clear_bare_populated_accept_clears() {
    let home = TempDir::new().unwrap();
    let store = isolated_store(home.path());
    store
        .store("http:https://example.com", "one", "x", 3600)
        .unwrap();
    store
        .store("http:https://example.com", "two", "y", 3600)
        .unwrap();

    let mut s = spawn_cache_isolated(&["cache", "clear"], home.path());
    wait_and_answer(&s, "Clear 2 cached entries?", KEY_Y, "Accept clear prompt");
    wait_for(&s, "Cleared 2 entries", "Should print Cleared 2 entries");
    s.expect(expectrl::Eof).unwrap();
    assert_exit_code(&s, 0);

    assert!(store.list().unwrap().is_empty());
}
