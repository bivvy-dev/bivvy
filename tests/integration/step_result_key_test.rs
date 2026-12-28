//! End-to-end CLI tests for per-step result key inputs (`result_key`).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tempfile::TempDir;

use crate::support::{bivvy_cmd, init_git_project, parse_json_stdout, run_git};

const PUBLISH: &[&str] = &["--workflow", "release"];

struct KeyProject {
    temp: TempDir,
    home: PathBuf,
    repo: PathBuf,
}

impl KeyProject {
    fn new(steps_yaml: &str) -> Self {
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        let repo = temp.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/lib.rs"), "pub fn v1() {}\n").unwrap();
        let config = format!(
            "app_name: key-demo\nsettings:\n  state:\n    mode: tree\n{}",
            steps_yaml.replace("LOGS", &temp.path().display().to_string())
        );
        init_git_project(&repo, &home, &config);
        Self { temp, home, repo }
    }

    fn run(&self, dir: &Path, message: Option<&str>, args: &[&str]) -> (Option<i32>, Value) {
        let mut command = bivvy_cmd(dir, &self.home);
        command.env_remove("COMMIT_MESSAGE");
        if let Some(message) = message {
            command.env("COMMIT_MESSAGE", message);
        }
        let output = command
            .args(["run", "--non-interactive", "--json"])
            .args(args)
            .output()
            .unwrap();
        (output.status.code(), parse_json_stdout(&output))
    }

    fn run_count(&self, step: &str) -> usize {
        fs::read_to_string(self.temp.path().join(format!("{step}.log")))
            .map(|log| log.lines().count())
            .unwrap_or(0)
    }

    fn add_feature_worktree(&self) -> PathBuf {
        let worktree = self.temp.path().join("feature");
        run_git(
            &self.repo,
            &self.home,
            &[
                "worktree",
                "add",
                "-b",
                "feature",
                worktree.to_str().unwrap(),
            ],
        );
        fs::write(worktree.join("src/feature.rs"), "pub fn feature() {}\n").unwrap();
        self.commit_all(&worktree, "Add feature");
        worktree
    }

    fn commit_all(&self, dir: &Path, message: &str) {
        run_git(dir, &self.home, &["add", "."]);
        run_git(dir, &self.home, &["commit", "-m", message]);
    }
}

fn find_step<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["steps"]
        .as_array()
        .expect("steps array")
        .iter()
        .find(|step| step["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("step '{name}' not found in report: {report}"))
}

const MESSAGE_KEYED_STEPS: &str = r#"
steps:
  review:
    command: "printf 'run\n' >> 'LOGS/review.log'"
    input_files: ["src/**"]
    result_key:
      env: [COMMIT_MESSAGE]
  lint:
    command: "printf 'run\n' >> 'LOGS/lint.log'"
    input_files: ["src/**"]
  publish:
    command: "printf 'run\n' >> 'LOGS/publish.log'"
    requires_passed: [lint, review]
    reuse_recorded_result: false
workflows:
  default:
    steps: [review, lint]
  release:
    steps: [publish]
"#;

#[test]
fn changed_env_input_makes_only_the_declaring_step_stale() {
    let project = KeyProject::new(MESSAGE_KEYED_STEPS);

    let (code, _) = project.run(&project.repo, Some("First"), &[]);
    assert_eq!(code, Some(0));

    let (_, unchanged) = project.run(&project.repo, Some("First"), &[]);
    assert_eq!(
        find_step(&unchanged, "review")["decision"],
        "reused_recorded_result"
    );
    assert_eq!(
        find_step(&unchanged, "lint")["decision"],
        "reused_recorded_result"
    );

    let (_, reworded) = project.run(&project.repo, Some("Second"), &[]);
    assert_eq!(find_step(&reworded, "review")["ran"], true);
    assert_eq!(
        find_step(&reworded, "lint")["decision"],
        "reused_recorded_result"
    );

    let (_, unset) = project.run(&project.repo, None, &[]);
    assert_eq!(find_step(&unset, "review")["ran"], true);

    let (_, restored) = project.run(&project.repo, Some("First"), &[]);
    assert_eq!(find_step(&restored, "review")["ran"], false);

    assert_eq!(project.run_count("review"), 3);
    assert_eq!(project.run_count("lint"), 1);
}

#[test]
fn requires_passed_blocks_until_the_step_passes_with_the_current_env_input() {
    let project = KeyProject::new(MESSAGE_KEYED_STEPS);

    project.run(&project.repo, Some("First"), &[]);
    let (code, _) = project.run(&project.repo, Some("First"), PUBLISH);
    assert_eq!(code, Some(0));

    let (code, blocked) = project.run(&project.repo, Some("Second"), PUBLISH);
    assert_eq!(code, Some(6));
    let step = find_step(&blocked, "publish");
    assert_eq!(step["block_reason"], "required_steps_not_passed");
    let reason = step["decision_reason"].as_str().unwrap();
    assert!(reason.contains("'review'"), "reason: {reason}");
    assert!(!reason.contains("'lint'"), "reason: {reason}");
    assert_eq!(project.run_count("publish"), 1);

    project.run(&project.repo, Some("Second"), &["--only", "review"]);
    let (code, _) = project.run(&project.repo, Some("Second"), PUBLISH);
    assert_eq!(code, Some(0));
    assert_eq!(project.run_count("publish"), 2);
}

const DIFF_KEYED_STEPS: &str = r#"
steps:
  review:
    command: "printf 'run\n' >> 'LOGS/review.log'"
    result_key:
      env: [COMMIT_MESSAGE]
      commands: ["git diff --cached --merge-base main"]
      files: false
  tests:
    command: "printf 'run\n' >> 'LOGS/tests.log'"
    input_files: ["src/**"]
  publish:
    command: "printf 'run\n' >> 'LOGS/publish.log'"
    requires_passed: [review]
    reuse_recorded_result: false
workflows:
  default:
    steps: [review, tests]
  release:
    steps: [publish]
"#;

#[test]
fn review_keyed_by_branch_diff_and_message_survives_a_clean_rebase() {
    let project = KeyProject::new(DIFF_KEYED_STEPS);
    let feature = project.add_feature_worktree();
    let message = Some("Add feature");

    let (code, first) = project.run(&feature, message, &[]);
    assert_eq!(code, Some(0));
    assert_eq!(find_step(&first, "review")["ran"], true);
    assert_eq!(find_step(&first, "tests")["ran"], true);

    fs::write(project.repo.join("src/other.rs"), "pub fn other() {}\n").unwrap();
    project.commit_all(&project.repo, "Change main");
    run_git(&feature, &project.home, &["rebase", "main"]);
    assert!(feature.join("src/other.rs").exists());

    let (code, _) = project.run(&feature, message, PUBLISH);
    assert_eq!(code, Some(0));

    let (code, rebased) = project.run(&feature, message, &[]);
    assert_eq!(code, Some(0));
    assert_eq!(
        find_step(&rebased, "review")["decision"],
        "reused_recorded_result"
    );
    assert_eq!(find_step(&rebased, "tests")["ran"], true);

    let (_, reworded) = project.run(&feature, Some("Reword"), &[]);
    assert_eq!(find_step(&reworded, "review")["ran"], true);
    assert_eq!(find_step(&reworded, "tests")["ran"], false);
}

#[test]
fn changed_branch_diff_makes_the_diff_keyed_review_stale() {
    let project = KeyProject::new(DIFF_KEYED_STEPS);
    let feature = project.add_feature_worktree();
    let message = Some("Add feature");
    project.run(&feature, message, &[]);

    fs::write(feature.join("notes.txt"), "more work\n").unwrap();
    run_git(&feature, &project.home, &["add", "notes.txt"]);

    let (code, _) = project.run(&feature, message, PUBLISH);
    assert_eq!(code, Some(6));

    let (_, edited) = project.run(&feature, message, &[]);
    assert_eq!(find_step(&edited, "review")["ran"], true);
    assert_eq!(find_step(&edited, "tests")["ran"], false);
    assert_eq!(project.run_count("review"), 2);
}

#[test]
fn failing_key_command_reruns_the_step_and_keeps_its_dependents_blocked() {
    let project = KeyProject::new(
        r#"
steps:
  review:
    command: "printf 'run\n' >> 'LOGS/review.log'"
    result_key:
      commands: ["git rev-parse --verify missing-branch"]
  lint:
    command: "printf 'run\n' >> 'LOGS/lint.log'"
  publish:
    command: "printf 'run\n' >> 'LOGS/publish.log'"
    requires_passed: [review]
workflows:
  default:
    steps: [review, lint]
  release:
    steps: [publish]
"#,
    );

    project.run(&project.repo, None, &[]);
    let (code, second) = project.run(&project.repo, None, &[]);
    assert_eq!(code, Some(0));
    assert_eq!(find_step(&second, "review")["ran"], true);
    assert_eq!(find_step(&second, "lint")["ran"], false);

    let (code, _) = project.run(&project.repo, None, PUBLISH);
    assert_eq!(code, Some(6));
    assert_eq!(project.run_count("publish"), 0);
}

#[test]
fn key_commands_see_the_steps_environment() {
    let project = KeyProject::new(
        r#"
steps:
  review:
    command: "printf 'run\n' >> 'LOGS/review.log'"
    env_file: LOGS/review.env
    result_key:
      commands: ["git rev-parse --verify $REVIEW_BASE"]
workflows:
  default:
    steps: [review]
"#,
    );
    let env_file = project.temp.path().join("review.env");

    fs::write(&env_file, "REVIEW_BASE=main\n").unwrap();
    project.run(&project.repo, None, &[]);
    let (_, unchanged) = project.run(&project.repo, None, &[]);
    assert_eq!(find_step(&unchanged, "review")["ran"], false);

    fs::write(&env_file, "REVIEW_BASE=main:src\n").unwrap();
    let (_, changed) = project.run(&project.repo, None, &[]);
    assert_eq!(find_step(&changed, "review")["ran"], true);
}

#[test]
fn declared_values_never_reach_recorded_results_or_command_failure_output() {
    let project = KeyProject::new(
        r#"
vars:
  review_ref: fake-ref-value-123
steps:
  review:
    command: "git status"
    result_key:
      env: [COMMIT_MESSAGE]
  audit:
    command: "git status"
    result_key:
      commands: ["git rev-parse --verify ${review_ref}"]
workflows:
  default:
    steps: [review, audit]
"#,
    );

    let output = bivvy_cmd(&project.repo, &project.home)
        .env("COMMIT_MESSAGE", "fake-message-value-456")
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let text = crate::support::combined_output(&output);
    assert!(
        text.contains(
            "Key command 'git rev-parse --verify ${review_ref}' exited with non-zero status"
        ),
        "output: {text}"
    );
    assert!(!text.contains("fake-ref-value-123"), "output: {text}");

    let repos = project.home.join(".bivvy/repos");
    let results: Vec<String> = fs::read_dir(repos)
        .unwrap()
        .filter_map(|entry| {
            fs::read_to_string(entry.unwrap().path().join("step-results.json")).ok()
        })
        .collect();
    assert_eq!(results.len(), 1);
    let saved: Value = serde_json::from_str(&results[0]).unwrap();
    assert_eq!(saved["steps"]["review"].as_object().unwrap().len(), 1);
    assert!(!results[0].contains("fake-message-value-456"));
    assert!(!results[0].contains("fake-ref-value-123"));
}

#[test]
fn workflow_override_replaces_the_result_key_for_reuse_and_requires_passed() {
    let project = KeyProject::new(
        r#"
steps:
  review:
    command: "printf 'run\n' >> 'LOGS/review.log'"
  publish:
    command: "printf 'run\n' >> 'LOGS/publish.log'"
    requires_passed: [review]
    reuse_recorded_result: false
workflows:
  default:
    steps: [review]
  gated:
    steps: [review, publish]
    overrides:
      review:
        result_key:
          env: [COMMIT_MESSAGE]
"#,
    );
    let gated_publish = ["--workflow", "gated", "--only", "publish"];

    project.run(&project.repo, Some("First"), &["--workflow", "gated"]);
    let (code, _) = project.run(&project.repo, Some("First"), &gated_publish);
    assert_eq!(code, Some(0));
    let (code, _) = project.run(&project.repo, Some("Second"), &gated_publish);
    assert_eq!(code, Some(6));

    project.run(&project.repo, Some("First"), &[]);
    let (_, plain) = project.run(&project.repo, Some("Second"), &[]);
    assert_eq!(find_step(&plain, "review")["ran"], false);
}

#[test]
fn result_key_without_any_input_is_refused_with_a_config_error() {
    let project = KeyProject::new(
        r#"
steps:
  review:
    command: "git status"
    result_key:
      files: false
workflows:
  default:
    steps: [review]
"#,
    );

    let output = bivvy_cmd(&project.repo, &project.home)
        .args(["run", "--non-interactive"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let text = crate::support::combined_output(&output);
    assert!(
        text.contains(
            "Step 'review' result_key sets files: false without any env or commands, so its result would never go stale"
        ),
        "output: {text}"
    );
}
