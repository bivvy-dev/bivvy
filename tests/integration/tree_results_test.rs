//! End-to-end CLI tests for shared-baseline and per-worktree diff step result keying.

use std::fs;
use std::path::Path;

#[cfg(unix)]
use std::time::Duration;

use tempfile::TempDir;

use crate::support::{bivvy_cmd, init_git_project, parse_json_stdout, run_git};
#[cfg(unix)]
use crate::support::{spawn_bivvy_run, wait_until};

fn read_run_count(path: &Path) -> usize {
    fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

fn find_step<'a>(report: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    report["steps"]
        .as_array()
        .expect("steps array")
        .iter()
        .find(|s| s["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("step '{name}' not found in report: {report}"))
}

fn init_tree_repo(repo: &Path, home: &Path, config: &str) {
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(repo.join("docs")).unwrap();
    fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    fs::write(repo.join("src/lib.rs"), "pub fn v1() {}\n").unwrap();
    fs::write(repo.join("docs/guide.md"), "# Guide v1\n").unwrap();
    init_git_project(repo, home, config);
}

#[test]
fn shared_baseline_on_main_skips_unchanged_inputs_and_runs_changed_inputs_across_worktrees() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let main_repo = temp.path().join("repo-main");
    let wt_docs = temp.path().join("wt-docs");
    let wt_src = temp.path().join("wt-src");
    let counts = temp.path().join("counts");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&main_repo).unwrap();
    fs::create_dir_all(&counts).unwrap();

    let rust_count = counts.join("rust.log");
    let docs_count = counts.join("docs.log");

    let config = format!(
        r#"
app_name: demo
settings:
  state:
    mode: tree
    baseline_branch: main
steps:
  rust-tests:
    command: "printf 'run\n' >> '{r}'"
    input_files:
      - "src/**"
      - "Cargo.toml"
  docs-check:
    command: "printf 'run\n' >> '{d}'"
    input_files:
      - "docs/**"
workflows:
  default:
    steps: [rust-tests, docs-check]
"#,
        r = rust_count.display(),
        d = docs_count.display()
    );
    init_tree_repo(&main_repo, &home, &config);

    let out_main = bivvy_cmd(&main_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out_main.status.code(), Some(0));
    let json_main = parse_json_stdout(&out_main);
    assert_eq!(find_step(&json_main, "rust-tests")["ran"], true);
    assert_eq!(find_step(&json_main, "docs-check")["ran"], true);
    assert_eq!(read_run_count(&rust_count), 1);
    assert_eq!(read_run_count(&docs_count), 1);

    assert!(
        !home.join(".bivvy").join("projects").exists(),
        "tree mode must not create per-folder entries under ~/.bivvy/projects"
    );
    let repos_dir = home.join(".bivvy").join("repos");
    assert!(repos_dir.exists());
    assert_eq!(fs::read_dir(&repos_dir).unwrap().count(), 1);

    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "docs-branch",
            wt_docs.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(wt_docs.join("docs/guide.md"), "# Guide v2\n").unwrap();
    run_git(&wt_docs, &home, &["add", "docs/guide.md"]);
    run_git(&wt_docs, &home, &["commit", "-m", "Update docs"]);

    let out_docs = bivvy_cmd(&wt_docs, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out_docs.status.code(), Some(0));
    let json_docs = parse_json_stdout(&out_docs);
    assert_eq!(find_step(&json_docs, "rust-tests")["ran"], false);
    assert_eq!(
        find_step(&json_docs, "rust-tests")["decision"],
        "reused_recorded_result"
    );
    assert_eq!(find_step(&json_docs, "docs-check")["ran"], true);
    assert_eq!(find_step(&json_docs, "docs-check")["decision"], "passed");
    assert_eq!(read_run_count(&rust_count), 1);
    assert_eq!(read_run_count(&docs_count), 2);

    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "src-branch",
            wt_src.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(wt_src.join("src/lib.rs"), "pub fn v2() {}\n").unwrap();
    run_git(&wt_src, &home, &["add", "src/lib.rs"]);
    run_git(&wt_src, &home, &["commit", "-m", "Update rust"]);

    let out_src = bivvy_cmd(&wt_src, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out_src.status.code(), Some(0));
    let json_src = parse_json_stdout(&out_src);
    assert_eq!(find_step(&json_src, "rust-tests")["ran"], true);
    assert_eq!(find_step(&json_src, "rust-tests")["decision"], "passed");
    assert_eq!(find_step(&json_src, "docs-check")["ran"], false);
    assert_eq!(
        find_step(&json_src, "docs-check")["decision"],
        "reused_recorded_result"
    );
    assert_eq!(read_run_count(&rust_count), 2);
    assert_eq!(read_run_count(&docs_count), 2);

    let out_src_rerun = bivvy_cmd(&wt_src, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out_src_rerun.status.code(), Some(0));
    let json_src_rerun = parse_json_stdout(&out_src_rerun);
    assert_eq!(find_step(&json_src_rerun, "rust-tests")["ran"], false);
    assert_eq!(find_step(&json_src_rerun, "docs-check")["ran"], false);
    assert_eq!(read_run_count(&rust_count), 2);
    assert_eq!(read_run_count(&docs_count), 2);

    assert!(!home.join(".bivvy").join("projects").exists());
    assert_eq!(fs::read_dir(&repos_dir).unwrap().count(), 1);
}

#[test]
fn exact_tree_reused_after_rebase_and_promoted_to_baseline_on_main() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let main_repo = temp.path().join("repo-main");
    let wt_a = temp.path().join("wt-a");
    let wt_b = temp.path().join("wt-b");
    let wt_c = temp.path().join("wt-c");
    let count_file = temp.path().join("rust.log");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&main_repo).unwrap();

    let config = format!(
        r#"
app_name: demo
settings:
  state:
    mode: tree
steps:
  rust-tests:
    command: "printf 'run\n' >> '{}'"
    input_files:
      - "src/**"
workflows:
  default:
    steps: [rust-tests]
"#,
        count_file.display()
    );
    init_tree_repo(&main_repo, &home, &config);

    let out = bivvy_cmd(&main_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(read_run_count(&count_file), 1);

    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "feat",
            wt_a.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(wt_a.join("src/lib.rs"), "pub fn feature() {}\n").unwrap();
    run_git(&wt_a, &home, &["add", "src/lib.rs"]);
    run_git(&wt_a, &home, &["commit", "-m", "Feature commit"]);

    let out_a = bivvy_cmd(&wt_a, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out_a.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&out_a), "rust-tests")["ran"],
        true
    );
    assert_eq!(read_run_count(&count_file), 2);

    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "feat-rebased",
            wt_b.to_str().unwrap(),
            "feat",
        ],
    );
    let sha_before = run_git(&wt_b, &home, &["rev-parse", "HEAD"]);
    run_git(
        &wt_b,
        &home,
        &["commit", "--amend", "-m", "Rebased merge-turn commit"],
    );
    let sha_after = run_git(&wt_b, &home, &["rev-parse", "HEAD"]);
    assert_ne!(sha_before, sha_after);

    let out_b = bivvy_cmd(&wt_b, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out_b.status.code(), Some(0));
    let json_b = parse_json_stdout(&out_b);
    assert_eq!(find_step(&json_b, "rust-tests")["ran"], false);
    assert_eq!(
        find_step(&json_b, "rust-tests")["decision"],
        "reused_recorded_result"
    );
    assert_eq!(read_run_count(&count_file), 2);

    run_git(&main_repo, &home, &["merge", "--ff-only", "feat-rebased"]);
    let out_main_after_merge = bivvy_cmd(&main_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out_main_after_merge.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&out_main_after_merge), "rust-tests")["ran"],
        false
    );
    assert_eq!(read_run_count(&count_file), 2);

    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "after-merge",
            wt_c.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(wt_c.join("docs/guide.md"), "# Updated after merge\n").unwrap();
    let out_c_docs = bivvy_cmd(&wt_c, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out_c_docs.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&out_c_docs), "rust-tests")["ran"],
        false
    );
    assert_eq!(read_run_count(&count_file), 2);

    fs::write(wt_c.join("src/extra.rs"), "pub fn extra() {}\n").unwrap();
    let out_c_src = bivvy_cmd(&wt_c, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out_c_src.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&out_c_src), "rust-tests")["ran"],
        true
    );
    assert_eq!(read_run_count(&count_file), 3);
}

#[test]
fn failed_results_are_never_treated_as_pass_and_do_not_overwrite_baseline() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let main_repo = temp.path().join("repo-main");
    let wt_feat = temp.path().join("wt-feat");
    let wt_docs = temp.path().join("wt-docs");
    let flag_file = temp.path().join("should_fail");
    let count_file = temp.path().join("runs.log");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&main_repo).unwrap();
    fs::write(&flag_file, "1").unwrap();

    let config = format!(
        r#"
app_name: demo
settings:
  state:
    mode: tree
steps:
  check-step:
    command: "printf 'run\n' >> '{c}'; test ! -f '{f}'"
    input_files:
      - "src/**"
  soft-fail:
    command: "printf 'soft\n' >> '{c}'; exit 1"
    allow_failure: true
    input_files:
      - "src/**"
workflows:
  default:
    steps: [check-step]
  soft:
    steps: [soft-fail]
"#,
        c = count_file.display(),
        f = flag_file.display()
    );
    init_tree_repo(&main_repo, &home, &config);

    let fail1 = bivvy_cmd(&main_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(fail1.status.code(), Some(1));
    assert_eq!(read_run_count(&count_file), 1);

    let fail2 = bivvy_cmd(&main_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(fail2.status.code(), Some(1));
    assert_eq!(
        find_step(&parse_json_stdout(&fail2), "check-step")["ran"],
        true
    );
    assert_eq!(read_run_count(&count_file), 2);

    fs::remove_file(&flag_file).unwrap();
    let pass_main = bivvy_cmd(&main_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(pass_main.status.code(), Some(0));
    assert_eq!(read_run_count(&count_file), 3);

    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "feat",
            wt_feat.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(wt_feat.join("src/lib.rs"), "pub fn broken() {}\n").unwrap();
    fs::write(&flag_file, "1").unwrap();
    let feat_fail = bivvy_cmd(&wt_feat, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(feat_fail.status.code(), Some(1));
    assert_eq!(read_run_count(&count_file), 4);

    let feat_retry = bivvy_cmd(&wt_feat, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(feat_retry.status.code(), Some(1));
    assert_eq!(
        find_step(&parse_json_stdout(&feat_retry), "check-step")["ran"],
        true
    );
    assert_eq!(read_run_count(&count_file), 5);

    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "docs",
            wt_docs.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(wt_docs.join("docs/guide.md"), "# Force fail tree\n").unwrap();
    let force_fail_docs = bivvy_cmd(&wt_docs, &home)
        .args(["run", "--non-interactive", "--force-all", "--json"])
        .output()
        .unwrap();
    assert_eq!(force_fail_docs.status.code(), Some(1));
    assert_eq!(read_run_count(&count_file), 6);

    let after_force_fail_docs = bivvy_cmd(&wt_docs, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(after_force_fail_docs.status.code(), Some(1));
    assert_eq!(
        find_step(&parse_json_stdout(&after_force_fail_docs), "check-step")["ran"],
        true
    );
    assert_eq!(read_run_count(&count_file), 7);

    let soft1 = bivvy_cmd(&main_repo, &home)
        .args(["run", "-w", "soft", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(soft1.status.code(), Some(1));
    let soft2 = bivvy_cmd(&main_repo, &home)
        .args(["run", "-w", "soft", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(soft2.status.code(), Some(1));
    assert_eq!(
        find_step(&parse_json_stdout(&soft2), "soft-fail")["ran"],
        true
    );
}

#[test]
fn key_configuration_controls_env_commands_environment_workflow_and_settings_isolation() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let main_repo = temp.path().join("repo-main");
    let count_file = temp.path().join("runs.log");
    let ver_file = temp.path().join("tool-ver");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&main_repo).unwrap();
    fs::write(&ver_file, "1.0.0\n").unwrap();

    let config = format!(
        r#"
app_name: demo
settings:
  state:
    mode: tree
    key:
      platform: true
      settings: true
      environment: true
      workflow: true
      env:
        - BUILD_PROFILE
      commands:
        - "cat '{v}'"
steps:
  build:
    command: "printf 'run\n' >> '{c}'"
    input_files:
      - "src/**"
workflows:
  default:
    steps: [build]
  alt:
    steps: [build]
"#,
        c = count_file.display(),
        v = ver_file.display()
    );
    init_tree_repo(&main_repo, &home, &config);

    let r1 = bivvy_cmd(&main_repo, &home)
        .env("BUILD_PROFILE", "dev")
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(r1.status.code(), Some(0));
    assert_eq!(find_step(&parse_json_stdout(&r1), "build")["ran"], true);

    let r2 = bivvy_cmd(&main_repo, &home)
        .env("BUILD_PROFILE", "dev")
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(r2.status.code(), Some(0));
    assert_eq!(find_step(&parse_json_stdout(&r2), "build")["ran"], false);

    let r_env = bivvy_cmd(&main_repo, &home)
        .env("BUILD_PROFILE", "release")
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(r_env.status.code(), Some(0));
    assert_eq!(find_step(&parse_json_stdout(&r_env), "build")["ran"], true);

    let r_bivvy_env = bivvy_cmd(&main_repo, &home)
        .env("BUILD_PROFILE", "dev")
        .args(["run", "--env", "ci", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(r_bivvy_env.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&r_bivvy_env), "build")["ran"],
        true
    );

    let r_wf = bivvy_cmd(&main_repo, &home)
        .env("BUILD_PROFILE", "dev")
        .args(["run", "-w", "alt", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(r_wf.status.code(), Some(0));
    assert_eq!(find_step(&parse_json_stdout(&r_wf), "build")["ran"], true);

    fs::write(&ver_file, "2.0.0\n").unwrap();
    let r_cmd = bivvy_cmd(&main_repo, &home)
        .env("BUILD_PROFILE", "dev")
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(r_cmd.status.code(), Some(0));
    assert_eq!(find_step(&parse_json_stdout(&r_cmd), "build")["ran"], true);
}

#[test]
fn parallel_mode_and_dirty_main_and_untracked_files_behave_correctly() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let main_repo = temp.path().join("repo-main");
    let wt = temp.path().join("wt");
    let counts = temp.path().join("counts");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&main_repo).unwrap();
    fs::create_dir_all(&counts).unwrap();

    let rust_count = counts.join("rust.log");
    let docs_count = counts.join("docs.log");

    let config = format!(
        r#"
app_name: demo
settings:
  parallel: true
  max_parallel: 2
  state:
    mode: tree
steps:
  rust:
    command: "printf 'run\n' >> '{r}'"
    input_files:
      - "src/**"
  docs:
    command: "printf 'run\n' >> '{d}'"
    input_files:
      - "docs/**"
workflows:
  default:
    steps: [rust, docs]
"#,
        r = rust_count.display(),
        d = docs_count.display()
    );
    init_tree_repo(&main_repo, &home, &config);

    fs::write(main_repo.join("src/lib.rs"), "pub fn dirty_main() {}\n").unwrap();
    let dirty_out = bivvy_cmd(&main_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(dirty_out.status.code(), Some(0));
    assert_eq!(read_run_count(&rust_count), 1);

    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "feat",
            wt.to_str().unwrap(),
            "main",
        ],
    );
    let wt_before_clean_main = bivvy_cmd(&wt, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(wt_before_clean_main.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&wt_before_clean_main), "rust")["ran"],
        true,
        "dirty run on main must not establish shared main baseline"
    );

    run_git(&main_repo, &home, &["checkout", "--", "src/lib.rs"]);
    let clean_main_out = bivvy_cmd(&main_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(clean_main_out.status.code(), Some(0));

    fs::create_dir_all(wt.join("target")).unwrap();
    fs::write(wt.join("target/build.o"), "ignored").unwrap();
    fs::write(wt.join("docs/guide.md"), "# Parallel docs change\n").unwrap();

    let wt_docs_out = bivvy_cmd(&wt, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(wt_docs_out.status.code(), Some(0));
    let wt_docs_json = parse_json_stdout(&wt_docs_out);
    assert_eq!(find_step(&wt_docs_json, "rust")["ran"], false);
    assert_eq!(find_step(&wt_docs_json, "docs")["ran"], true);

    fs::write(wt.join("src/untracked.rs"), "pub fn untracked() {}\n").unwrap();
    let wt_untracked_out = bivvy_cmd(&wt, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(wt_untracked_out.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&wt_untracked_out), "rust")["ran"],
        true
    );
}

#[test]
fn folder_mode_stays_default_and_migrates_without_loss_when_opting_in() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let count_file = temp.path().join("runs.log");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();

    let legacy_config = format!(
        r#"
app_name: demo
steps:
  setup:
    command: "printf 'run\n' >> '{}'"
workflows:
  default:
    steps: [setup]
"#,
        count_file.display()
    );
    init_tree_repo(&repo, &home, &legacy_config);

    let legacy_1 = bivvy_cmd(&repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(legacy_1.status.code(), Some(0));
    assert_eq!(read_run_count(&count_file), 1);

    let legacy_2 = bivvy_cmd(&repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(legacy_2.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&legacy_2), "setup")["ran"],
        false
    );
    assert_eq!(read_run_count(&count_file), 1);

    assert!(home.join(".bivvy").join("projects").exists());
    assert!(!home.join(".bivvy").join("repos").exists());

    let opted_in_config = format!(
        r#"
app_name: demo
settings:
  state:
    mode: tree
steps:
  setup:
    command: "printf 'run\n' >> '{}'"
    input_files:
      - "src/**"
workflows:
  default:
    steps: [setup]
"#,
        count_file.display()
    );
    fs::write(repo.join(".bivvy/config.yml"), &opted_in_config).unwrap();

    let status_out = bivvy_cmd(&repo, &home)
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert_eq!(status_out.status.code(), Some(0));
    let status_json = parse_json_stdout(&status_out);
    assert_eq!(find_step(&status_json, "setup")["status"], "success");

    assert!(home.join(".bivvy").join("repos").exists());
    assert!(home.join(".bivvy").join("projects").exists());
}

#[test]
fn invalid_state_config_exits_with_config_error_and_non_git_falls_back() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let invalid_repo = temp.path().join("invalid");
    let invalid_override_repo = temp.path().join("invalid-override");
    let non_git = temp.path().join("non-git");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(invalid_repo.join(".bivvy")).unwrap();
    fs::create_dir_all(invalid_override_repo.join(".bivvy")).unwrap();
    fs::create_dir_all(non_git.join(".bivvy")).unwrap();

    fs::write(
        invalid_repo.join(".bivvy/config.yml"),
        r#"
app_name: broken
settings:
  state:
    mode: tree
    baseline_branch: ""
    max_entries: 0
steps:
  s:
    command: "true"
    input_files:
      - "!"
workflows:
  default:
    steps: [s]
"#,
    )
    .unwrap();

    let bad = bivvy_cmd(&invalid_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty());
    let bad_err: serde_json::Value = serde_json::from_slice(&bad.stderr).unwrap();
    assert_eq!(bad_err["error"], true);
    assert_eq!(bad_err["code"], 2);
    assert_eq!(bad_err["kind"], "config");
    let bad_msg = bad_err["message"].as_str().unwrap();
    assert!(bad_msg.contains("settings.state.baseline_branch must not be empty"));
    assert!(bad_msg.contains("settings.state.max_entries must be at least 1"));
    assert!(bad_msg.contains(
        "Step 's' input_files[0] is invalid: negated input pattern '!' must include a path or glob"
    ));

    fs::write(
        invalid_override_repo.join(".bivvy/config.yml"),
        r#"
app_name: broken-override
settings:
  state:
    mode: tree
steps:
  s:
    command: "true"
    environments:
      ci:
        input_files:
          - ""
workflows:
  default:
    steps: [s]
    overrides:
      s:
        input_files:
          - "!"
"#,
    )
    .unwrap();

    let bad_override = bivvy_cmd(&invalid_override_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(bad_override.status.code(), Some(2));
    assert!(bad_override.stdout.is_empty());
    let ov_err: serde_json::Value = serde_json::from_slice(&bad_override.stderr).unwrap();
    assert_eq!(ov_err["error"], true);
    assert_eq!(ov_err["code"], 2);
    assert_eq!(ov_err["kind"], "config");
    let ov_msg = ov_err["message"].as_str().unwrap();
    assert!(ov_msg.contains(
        "Step 's' environment 'ci' input_files[0] is invalid: input pattern must not be empty"
    ));
    assert!(ov_msg.contains(
        "Workflow 'default' override for step 's' input_files[0] is invalid: negated input pattern '!' must include a path or glob"
    ));

    fs::write(
        non_git.join(".bivvy/config.yml"),
        r#"
app_name: nongit
settings:
  state:
    mode: tree
steps:
  s:
    command: "true"
    input_files:
      - "src/**"
workflows:
  default:
    steps: [s]
"#,
    )
    .unwrap();

    let ok_non_git = bivvy_cmd(&non_git, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(ok_non_git.status.code(), Some(0));
    assert_eq!(find_step(&parse_json_stdout(&ok_non_git), "s")["ran"], true);
}

#[test]
fn separate_repos_custom_baseline_branch_dry_run_and_empty_inputs_behave_correctly() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let repo_a = temp.path().join("repo-a");
    let repo_b = temp.path().join("repo-b");
    let wt_a = temp.path().join("wt-a");
    let count_a = temp.path().join("count-a.log");
    let count_b = temp.path().join("count-b.log");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo_a).unwrap();
    fs::create_dir_all(&repo_b).unwrap();

    let cfg_a = format!(
        r#"
app_name: repo-a
settings:
  state:
    mode: tree
    baseline_branch: trunk
steps:
  all-files:
    command: "printf 'run\n' >> '{a}'"
workflows:
  default:
    steps: [all-files]
"#,
        a = count_a.display()
    );
    let cfg_b = format!(
        r#"
app_name: repo-b
settings:
  state:
    mode: tree
    baseline_branch: trunk
steps:
  all-files:
    command: "printf 'run\n' >> '{b}'"
workflows:
  default:
    steps: [all-files]
"#,
        b = count_b.display()
    );

    init_tree_repo(&repo_a, &home, &cfg_a);
    run_git(&repo_a, &home, &["branch", "-M", "trunk"]);

    init_tree_repo(&repo_b, &home, &cfg_b);
    run_git(&repo_b, &home, &["branch", "-M", "trunk"]);

    let dry = bivvy_cmd(&repo_a, &home)
        .args(["run", "--dry-run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(dry.status.code(), Some(0));
    assert_eq!(read_run_count(&count_a), 0);

    let run_a1 = bivvy_cmd(&repo_a, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(run_a1.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&run_a1), "all-files")["ran"],
        true
    );
    assert_eq!(read_run_count(&count_a), 1);

    let run_b1 = bivvy_cmd(&repo_b, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(run_b1.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&run_b1), "all-files")["ran"],
        true
    );
    assert_eq!(read_run_count(&count_b), 1);

    run_git(
        &repo_a,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "feat",
            wt_a.to_str().unwrap(),
            "trunk",
        ],
    );
    let wt_same = bivvy_cmd(&wt_a, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(wt_same.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&wt_same), "all-files")["ran"],
        false
    );

    fs::write(
        wt_a.join("docs/guide.md"),
        "# Any file triggers when input_files empty\n",
    )
    .unwrap();
    let wt_diff = bivvy_cmd(&wt_a, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(wt_diff.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&wt_diff), "all-files")["ran"],
        true
    );
    assert_eq!(read_run_count(&count_a), 2);
}

#[test]
fn change_check_snapshots_stay_isolated_per_worktree_in_tree_mode() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let main_repo = temp.path().join("repo-main");
    let wt_b = temp.path().join("wt-b");
    let counts = temp.path().join("counts");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&main_repo).unwrap();
    fs::create_dir_all(&counts).unwrap();

    let install_count = counts.join("install.log");
    let tests_count = counts.join("tests.log");

    let config = format!(
        r#"
app_name: demo
settings:
  state:
    mode: tree
steps:
  install-deps:
    command: "printf 'run\n' >> '{i}'"
    check:
      type: change
      target: Cargo.toml
      on_change: proceed
  rust-tests:
    command: "printf 'run\n' >> '{t}'"
    input_files:
      - "src/**"
workflows:
  default:
    steps: [install-deps, rust-tests]
"#,
        i = install_count.display(),
        t = tests_count.display()
    );
    init_tree_repo(&main_repo, &home, &config);

    let out_main = bivvy_cmd(&main_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out_main.status.code(), Some(0));
    let json_main = parse_json_stdout(&out_main);
    assert_eq!(find_step(&json_main, "install-deps")["ran"], true);
    assert_eq!(find_step(&json_main, "rust-tests")["ran"], true);
    assert_eq!(read_run_count(&install_count), 1);
    assert_eq!(read_run_count(&tests_count), 1);

    let out_main_rerun = bivvy_cmd(&main_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out_main_rerun.status.code(), Some(0));
    let json_main_rerun = parse_json_stdout(&out_main_rerun);
    assert_eq!(find_step(&json_main_rerun, "install-deps")["ran"], false);
    assert_eq!(find_step(&json_main_rerun, "rust-tests")["ran"], false);

    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "wt-b",
            wt_b.to_str().unwrap(),
            "main",
        ],
    );

    let out_wt_b = bivvy_cmd(&wt_b, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out_wt_b.status.code(), Some(0));
    let json_wt_b = parse_json_stdout(&out_wt_b);
    assert_eq!(
        find_step(&json_wt_b, "install-deps")["ran"],
        true,
        "change check baseline must remain scoped to each worktree even on an identical tree"
    );
    assert_eq!(
        find_step(&json_wt_b, "rust-tests")["ran"],
        false,
        "tree-keyed step with unchanged inputs must still be reused"
    );
    assert_eq!(read_run_count(&install_count), 2);
    assert_eq!(read_run_count(&tests_count), 1);

    let out_wt_b_rerun = bivvy_cmd(&wt_b, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(out_wt_b_rerun.status.code(), Some(0));
    let json_wt_b_rerun = parse_json_stdout(&out_wt_b_rerun);
    assert_eq!(find_step(&json_wt_b_rerun, "install-deps")["ran"], false);
    assert_eq!(find_step(&json_wt_b_rerun, "rust-tests")["ran"], false);
    assert_eq!(read_run_count(&install_count), 2);
    assert_eq!(read_run_count(&tests_count), 1);
}

#[test]
fn workflow_and_environment_input_files_overrides_control_diff_matching() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let main_repo = temp.path().join("repo-main");
    let wt_docs = temp.path().join("wt-docs");
    let wt_src = temp.path().join("wt-src");
    let count_file = temp.path().join("runs.log");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&main_repo).unwrap();

    let config = format!(
        r#"
app_name: demo
settings:
  environments:
    docs-env: {{}}
  state:
    mode: tree
steps:
  verify:
    command: "printf 'run\n' >> '{c}'"
    input_files:
      - "src/**"
    environments:
      docs-env:
        input_files:
          - "docs/**"
workflows:
  default:
    steps: [verify]
  docs-wf:
    steps: [verify]
    overrides:
      verify:
        input_files:
          - "docs/**"
"#,
        c = count_file.display()
    );
    init_tree_repo(&main_repo, &home, &config);

    let main_default = bivvy_cmd(&main_repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(main_default.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&main_default), "verify")["ran"],
        true
    );

    let main_docs_wf = bivvy_cmd(&main_repo, &home)
        .args(["run", "-w", "docs-wf", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(main_docs_wf.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&main_docs_wf), "verify")["ran"],
        true
    );

    let main_docs_env = bivvy_cmd(&main_repo, &home)
        .args(["run", "--env", "docs-env", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(main_docs_env.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&main_docs_env), "verify")["ran"],
        false,
        "docs-env produces the same effective input_files and settings hash as docs-wf"
    );

    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "docs-edit",
            wt_docs.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(wt_docs.join("docs/guide.md"), "# Updated docs\n").unwrap();

    let wt_docs_default = bivvy_cmd(&wt_docs, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(wt_docs_default.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&wt_docs_default), "verify")["ran"],
        false
    );

    let wt_docs_wf = bivvy_cmd(&wt_docs, &home)
        .args(["run", "-w", "docs-wf", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(wt_docs_wf.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&wt_docs_wf), "verify")["ran"],
        true
    );

    run_git(
        &main_repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "src-edit",
            wt_src.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(wt_src.join("src/lib.rs"), "pub fn v2() {}\n").unwrap();

    let wt_src_wf = bivvy_cmd(&wt_src, &home)
        .args(["run", "-w", "docs-wf", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(wt_src_wf.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&wt_src_wf), "verify")["ran"],
        false
    );

    let wt_src_env = bivvy_cmd(&wt_src, &home)
        .args(["run", "--env", "docs-env", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(wt_src_env.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&wt_src_env), "verify")["ran"],
        false
    );

    let wt_src_default = bivvy_cmd(&wt_src, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(wt_src_default.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&wt_src_default), "verify")["ran"],
        true
    );
}

#[cfg(unix)]
#[test]
fn cli_mid_run_edit_does_not_mark_edited_tree_passed_for_change_check_and_unchanged_skips() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let counts = temp.path().join("counts");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&counts).unwrap();

    let run_count = counts.join("runs.log");
    let started_flag = temp.path().join("started");
    let release_flag = temp.path().join("release");

    let config = format!(
        r#"
app_name: demo
steps:
  verify:
    command: "printf 'run\n' >> '{cnt}' && touch '{started}' && while [ ! -f '{release}' ]; do sleep 0.05; done"
    check:
      type: change
      kind: glob
      target: "src/**/*.rs"
      on_change: proceed
workflows:
  default:
    steps: [verify]
"#,
        cnt = run_count.display(),
        started = started_flag.display(),
        release = release_flag.display(),
    );
    init_tree_repo(&repo, &home, &config);

    let child = spawn_bivvy_run(&repo, &home, &["run", "--non-interactive", "--json"]);
    wait_until(Duration::from_secs(10), "step start marker", || {
        started_flag.exists()
    });

    fs::write(repo.join("src/lib.rs"), "pub fn v2_edited_mid_run() {}\n").unwrap();
    fs::write(&release_flag, "go\n").unwrap();

    let first_out = child.wait_with_output().unwrap();
    assert_eq!(first_out.status.code(), Some(0));
    let first_json = parse_json_stdout(&first_out);
    assert_eq!(find_step(&first_json, "verify")["ran"], true);
    assert_eq!(read_run_count(&run_count), 1);

    let second_out = bivvy_cmd(&repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(second_out.status.code(), Some(0));
    let second_json = parse_json_stdout(&second_out);
    assert_eq!(
        find_step(&second_json, "verify")["ran"],
        true,
        "edited tree must not count as passed after mid-run edit"
    );
    assert_eq!(read_run_count(&run_count), 2);

    let third_out = bivvy_cmd(&repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(third_out.status.code(), Some(0));
    let third_json = parse_json_stdout(&third_out);
    assert_eq!(
        find_step(&third_json, "verify")["ran"],
        false,
        "unchanged tree must skip after clean passing run"
    );
    assert_eq!(read_run_count(&run_count), 2);
}

#[cfg(unix)]
#[test]
fn cli_mid_run_edit_does_not_mark_edited_tree_passed_in_tree_mode_and_unchanged_skips() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let counts = temp.path().join("counts");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&counts).unwrap();

    let run_count = counts.join("runs.log");
    let started_flag = temp.path().join("started");
    let release_flag = temp.path().join("release");

    let config = format!(
        r#"
app_name: demo
settings:
  state:
    mode: tree
steps:
  verify:
    command: "printf 'run\n' >> '{cnt}' && touch '{started}' && while [ ! -f '{release}' ]; do sleep 0.05; done"
    input_files:
      - "src/**"
workflows:
  default:
    steps: [verify]
"#,
        cnt = run_count.display(),
        started = started_flag.display(),
        release = release_flag.display(),
    );
    init_tree_repo(&repo, &home, &config);

    let child = spawn_bivvy_run(&repo, &home, &["run", "--non-interactive", "--json"]);
    wait_until(
        Duration::from_secs(10),
        "tree-mode step start marker",
        || started_flag.exists(),
    );

    fs::write(repo.join("src/lib.rs"), "pub fn v2_edited_mid_run() {}\n").unwrap();
    fs::write(&release_flag, "go\n").unwrap();

    let first_out = child.wait_with_output().unwrap();
    assert_eq!(first_out.status.code(), Some(0));
    let first_json = parse_json_stdout(&first_out);
    assert_eq!(find_step(&first_json, "verify")["ran"], true);
    assert_eq!(read_run_count(&run_count), 1);

    let second_out = bivvy_cmd(&repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(second_out.status.code(), Some(0));
    let second_json = parse_json_stdout(&second_out);
    assert_eq!(
        find_step(&second_json, "verify")["ran"],
        true,
        "tree-mode step must re-run on tree edited during previous run"
    );
    assert_eq!(read_run_count(&run_count), 2);

    let third_out = bivvy_cmd(&repo, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(third_out.status.code(), Some(0));
    let third_json = parse_json_stdout(&third_out);
    assert_eq!(
        find_step(&third_json, "verify")["ran"],
        false,
        "tree-mode step must skip when tree was unchanged during passing run"
    );
    assert_eq!(read_run_count(&run_count), 2);
}

#[cfg(unix)]
#[test]
fn cli_mid_run_non_input_edit_records_starting_tree_only_and_sets_baseline() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let wt_feat = temp.path().join("wt-feat");
    let counts = temp.path().join("counts");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&counts).unwrap();

    let run_count = counts.join("runs.log");
    let started_flag = temp.path().join("started");
    let release_flag = temp.path().join("release");

    let config = format!(
        r#"
app_name: demo
settings:
  state:
    mode: tree
steps:
  verify:
    command: "printf 'run\n' >> '{cnt}' && touch '{started}' && while [ ! -f '{release}' ]; do sleep 0.05; done"
    input_files:
      - "src/**"
workflows:
  default:
    steps: [verify]
"#,
        cnt = run_count.display(),
        started = started_flag.display(),
        release = release_flag.display(),
    );
    init_tree_repo(&repo, &home, &config);

    let main_starting_tree = run_git(&repo, &home, &["rev-parse", "HEAD^{tree}"]);

    let child = spawn_bivvy_run(&repo, &home, &["run", "--non-interactive", "--json"]);
    wait_until(Duration::from_secs(10), "main step start marker", || {
        started_flag.exists()
    });
    fs::write(repo.join("docs/guide.md"), "# Guide edited mid-run\n").unwrap();
    fs::write(&release_flag, "go\n").unwrap();

    let main_out = child.wait_with_output().unwrap();
    assert_eq!(main_out.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&main_out), "verify")["ran"],
        true
    );

    let main_after_tree = bivvy::state::git_tree::capture_worktree_tree(&repo).unwrap();
    assert_ne!(main_after_tree, main_starting_tree);

    let repos_dir = home.join(".bivvy").join("repos");
    let results_path = fs::read_dir(&repos_dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|entry| entry.path().join("results.json")))
        .find(|p| p.exists())
        .expect("results.json must exist in repo state dir");

    let read_scope = || -> serde_json::Value {
        let raw = fs::read_to_string(&results_path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        parsed["scopes"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .clone()
    };

    let scope_after_main = read_scope();
    assert_eq!(
        scope_after_main["baseline"]["tree"].as_str(),
        Some(main_starting_tree.as_str()),
        "clean main starting tree must become shared baseline even after mid-run non-input edit"
    );
    assert_eq!(
        scope_after_main["trees"][&main_starting_tree]["outcome"].as_str(),
        Some("passed")
    );
    assert!(
        scope_after_main["trees"].get(&main_after_tree).is_none(),
        "post-run edited tree must not be recorded in exact-tree results"
    );

    run_git(
        &repo,
        &home,
        &[
            "worktree",
            "add",
            "-b",
            "feat",
            wt_feat.to_str().unwrap(),
            "main",
        ],
    );
    fs::write(wt_feat.join("src/lib.rs"), "pub fn feat_v1() {}\n").unwrap();
    let feat_starting_tree = bivvy::state::git_tree::capture_worktree_tree(&wt_feat).unwrap();

    fs::remove_file(&started_flag).unwrap();
    fs::remove_file(&release_flag).unwrap();

    let feat_child = spawn_bivvy_run(&wt_feat, &home, &["run", "--non-interactive", "--json"]);
    wait_until(Duration::from_secs(10), "feat step start marker", || {
        started_flag.exists()
    });
    fs::write(
        wt_feat.join("docs/guide.md"),
        "# Feat guide edited mid-run\n",
    )
    .unwrap();
    fs::write(&release_flag, "go\n").unwrap();

    let feat_out = feat_child.wait_with_output().unwrap();
    assert_eq!(feat_out.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&feat_out), "verify")["ran"],
        true
    );

    let feat_after_tree = bivvy::state::git_tree::capture_worktree_tree(&wt_feat).unwrap();
    assert_ne!(feat_after_tree, feat_starting_tree);

    let scope_after_feat = read_scope();
    assert_eq!(
        scope_after_feat["trees"][&feat_starting_tree]["outcome"].as_str(),
        Some("passed")
    );
    assert!(
        scope_after_feat["trees"].get(&feat_after_tree).is_none(),
        "feature branch edited tree must not be recorded as passed"
    );

    let feat_rerun_out = bivvy_cmd(&wt_feat, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(feat_rerun_out.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&feat_rerun_out), "verify")["ran"],
        true,
        "edited feature tree must re-run because only the starting tree was recorded"
    );

    fs::write(wt_feat.join("docs/guide.md"), "# Guide v1\n").unwrap();
    assert_eq!(
        bivvy::state::git_tree::capture_worktree_tree(&wt_feat).unwrap(),
        feat_starting_tree
    );
    let feat_reverted_out = bivvy_cmd(&wt_feat, &home)
        .args(["run", "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(feat_reverted_out.status.code(), Some(0));
    assert_eq!(
        find_step(&parse_json_stdout(&feat_reverted_out), "verify")["ran"],
        false,
        "reverting to starting feature tree must reuse the recorded starting-tree pass"
    );
}

fn run_json(repo: &Path, home: &Path, extra_args: &[&str]) -> (Option<i32>, serde_json::Value) {
    let mut args = vec!["run", "--non-interactive", "--json"];
    args.extend_from_slice(extra_args);
    let output = bivvy_cmd(repo, home).args(&args).output().unwrap();
    (output.status.code(), parse_json_stdout(&output))
}

#[test]
fn fresh_reruns_reused_tree_results_and_records_new_results() {
    for parallel in [false, true] {
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        let repo = temp.path().join("repo");
        let rust_count = temp.path().join("rust.log");
        let docs_count = temp.path().join("docs.log");
        let toolchain_count = temp.path().join("toolchain.log");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&repo).unwrap();

        let config = format!(
            r#"
app_name: demo
settings:
  parallel: {parallel}
  state:
    mode: tree
steps:
  rust-tests:
    command: "printf 'run\n' >> '{r}'"
    input_files:
      - "src/**"
  docs-check:
    command: "printf 'run\n' >> '{d}'"
    input_files:
      - "docs/**"
  toolchain:
    command: "printf 'run\n' >> '{t}'"
    check:
      type: execution
      command: "git --version"
      validation: success
workflows:
  default:
    steps: [rust-tests, docs-check, toolchain]
"#,
            r = rust_count.display(),
            d = docs_count.display(),
            t = toolchain_count.display()
        );
        init_tree_repo(&repo, &home, &config);

        let (first_code, _) = run_json(&repo, &home, &[]);
        assert_eq!(first_code, Some(0), "parallel={parallel}");
        assert_eq!(read_run_count(&rust_count), 1);
        assert_eq!(read_run_count(&docs_count), 1);

        let (reused_code, reused) = run_json(&repo, &home, &[]);
        assert_eq!(reused_code, Some(0), "parallel={parallel}");
        assert_eq!(
            find_step(&reused, "rust-tests")["decision"],
            "reused_recorded_result"
        );
        assert_eq!(read_run_count(&rust_count), 1);

        let (fresh_code, fresh) = run_json(&repo, &home, &["--fresh"]);
        assert_eq!(fresh_code, Some(0), "parallel={parallel}");
        for step in ["rust-tests", "docs-check"] {
            assert_eq!(find_step(&fresh, step)["ran"], true, "parallel={parallel}");
            assert_eq!(find_step(&fresh, step)["decision"], "passed");
        }
        assert_eq!(read_run_count(&rust_count), 2);
        assert_eq!(read_run_count(&docs_count), 2);
        assert_eq!(find_step(&fresh, "toolchain")["ran"], false);
        assert_eq!(read_run_count(&toolchain_count), 0);

        let (after_code, after_fresh) = run_json(&repo, &home, &[]);
        assert_eq!(after_code, Some(0), "parallel={parallel}");
        for step in ["rust-tests", "docs-check"] {
            assert_eq!(find_step(&after_fresh, step)["ran"], false);
            assert_eq!(
                find_step(&after_fresh, step)["decision"],
                "reused_recorded_result"
            );
        }
        assert_eq!(read_run_count(&rust_count), 2);
        assert_eq!(read_run_count(&docs_count), 2);
    }
}

#[test]
fn fresh_still_enforces_requires_passed_gate_in_tree_mode() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let lint_fail_marker = temp.path().join("fail_lint");
    let test_count = temp.path().join("test.log");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    fs::write(&lint_fail_marker, "1").unwrap();

    let config = format!(
        r#"
app_name: demo
settings:
  state:
    mode: tree
steps:
  lint:
    command: "test ! -f '{fail}'"
    input_files:
      - "src/**"
  test:
    command: "printf 'run\n' >> '{t}'"
    input_files:
      - "src/**"
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, test]
"#,
        fail = lint_fail_marker.display(),
        t = test_count.display()
    );
    init_tree_repo(&repo, &home, &config);

    let (lint_fail_code, _) = run_json(&repo, &home, &["--only", "lint"]);
    assert_eq!(lint_fail_code, Some(1));

    let (blocked_code, blocked) = run_json(&repo, &home, &["--only", "test", "--fresh"]);
    assert_eq!(blocked_code, Some(6));
    let blocked_test = find_step(&blocked, "test");
    assert_eq!(blocked_test["decision"], "blocked");
    assert_eq!(blocked_test["block_reason"], "required_steps_not_passed");
    assert_eq!(blocked_test["ran"], false);
    assert_eq!(read_run_count(&test_count), 0);

    fs::remove_file(&lint_fail_marker).unwrap();
    let (lint_pass_code, _) = run_json(&repo, &home, &["--only", "lint", "--fresh"]);
    assert_eq!(lint_pass_code, Some(0));

    let (allowed_code, allowed) = run_json(&repo, &home, &["--only", "test", "--fresh"]);
    assert_eq!(allowed_code, Some(0));
    assert_eq!(find_step(&allowed, "test")["ran"], true);
    assert_eq!(find_step(&allowed, "test")["decision"], "passed");
    assert_eq!(read_run_count(&test_count), 1);

    let (reused_code, reused) = run_json(&repo, &home, &["--only", "test"]);
    assert_eq!(reused_code, Some(0));
    assert_eq!(
        find_step(&reused, "test")["decision"],
        "reused_recorded_result"
    );
    assert_eq!(read_run_count(&test_count), 1);

    let (rerun_code, rerun) = run_json(&repo, &home, &["--only", "test", "--fresh"]);
    assert_eq!(rerun_code, Some(0));
    assert_eq!(find_step(&rerun, "test")["ran"], true);
    assert_eq!(read_run_count(&test_count), 2);
}

#[test]
fn fresh_in_folder_mode_still_skips_steps_inside_rerun_window() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let run_count = temp.path().join("runs.log");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();

    let config = format!(
        r#"
app_name: demo
steps:
  build:
    command: "printf 'run\n' >> '{c}'"
    rerun_window: "4h"
workflows:
  default:
    steps: [build]
"#,
        c = run_count.display()
    );
    init_tree_repo(&repo, &home, &config);

    let (first_code, first) = run_json(&repo, &home, &[]);
    assert_eq!(first_code, Some(0));
    assert_eq!(find_step(&first, "build")["ran"], true);
    assert_eq!(read_run_count(&run_count), 1);

    let (fresh_code, fresh) = run_json(&repo, &home, &["--fresh"]);
    assert_eq!(fresh_code, Some(0));
    assert_eq!(find_step(&fresh, "build")["ran"], false);
    assert_eq!(read_run_count(&run_count), 1);
}
