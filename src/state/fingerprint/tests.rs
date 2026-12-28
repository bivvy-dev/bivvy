use super::*;
use crate::config::interpolation::InterpolationContext;
use crate::config::{StateSettings, StepConfig};
use crate::state::declared_inputs::DeclaredKeyInputs;
use crate::state::git_tree::test_support::{init_sample_repo, run_git};
use crate::state::input_content::ScanEnvironment;
use crate::steps::ResolvedStep;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

struct StepFixture {
    step: ResolvedStep,
    settings: StateSettings,
    base_env: HashMap<String, String>,
    process_env: HashMap<String, String>,
    platform: &'static str,
    environment: &'static str,
    workflow: &'static str,
    tools: BTreeMap<String, ToolPresence>,
    home: TempDir,
}

impl StepFixture {
    fn new(step_yaml: &str) -> Self {
        let config: StepConfig = serde_yaml::from_str(step_yaml).unwrap();
        Self {
            step: ResolvedStep::from_config("build", &config, None),
            settings: StateSettings::default(),
            base_env: HashMap::new(),
            process_env: HashMap::new(),
            platform: "linux-x86_64",
            environment: "development",
            workflow: "default",
            tools: BTreeMap::new(),
            home: TempDir::new().unwrap(),
        }
    }

    fn with_settings(mut self, settings_yaml: &str) -> Self {
        self.settings = serde_yaml::from_str(settings_yaml).unwrap();
        self
    }

    fn with_process_env(mut self, name: &str, value: &str) -> Self {
        self.process_env.insert(name.to_string(), value.to_string());
        self
    }

    fn with_tool(mut self, tool: &str, presence: ToolPresence) -> Self {
        self.tools.insert(tool.to_string(), presence);
        self
    }

    fn on_platform(mut self, platform: &'static str) -> Self {
        self.platform = platform;
        self
    }

    fn outcome(&self, project_root: &Path) -> FingerprintOutcome {
        let interpolation = InterpolationContext::new()
            .with_project("demo", project_root)
            .with_env(self.process_env.clone());
        let declared_inputs = self.step.execution.result_key.as_ref().map(|result_key| {
            DeclaredKeyInputs::new(
                result_key,
                &self.step,
                &interpolation,
                &self.base_env,
                &self.process_env,
            )
        });
        let request = FingerprintRequest {
            key: KeyComputeInputs {
                step: &self.step,
                input_files: &self.step.execution.input_files,
                declared_inputs: declared_inputs.as_ref(),
                state_settings: &self.settings,
                project_root,
                interpolation: &interpolation,
                step_base_env: &self.base_env,
                process_env: &self.process_env,
                workflow_name: Some(self.workflow),
                active_environment: Some(self.environment),
                platform_override: Some(self.platform),
            },
            tools: &self.tools,
        };
        let environment = ScanEnvironment::isolated(self.home.path());
        match ProjectScan::open(project_root, &environment) {
            Ok(scan) => compute_fingerprint_from(&request, &scan),
            Err(reason) => FingerprintOutcome::Unknown { reason },
        }
    }

    fn known(&self, project_root: &Path) -> (Fingerprint, BTreeMap<String, String>) {
        match self.outcome(project_root) {
            FingerprintOutcome::Known {
                fingerprint,
                file_hashes,
            } => (fingerprint, file_hashes),
            FingerprintOutcome::Unknown { reason } => panic!("fingerprint is unknown: {reason}"),
        }
    }

    fn fingerprint(&self, project_root: &Path) -> Fingerprint {
        self.known(project_root).0
    }

    fn unknown_reason(&self, project_root: &Path) -> String {
        match self.outcome(project_root) {
            FingerprintOutcome::Unknown { reason } => reason,
            FingerprintOutcome::Known { .. } => panic!("fingerprint is known"),
        }
    }
}

fn sample_repo() -> TempDir {
    let temp = TempDir::new().unwrap();
    init_sample_repo(temp.path());
    temp
}

fn write_file(path: PathBuf, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

#[test]
fn same_inputs_in_two_worktrees_share_a_fingerprint() {
    let temp = TempDir::new().unwrap();
    let main = temp.path().join("main");
    let feature = temp.path().join("feature");
    fs::create_dir_all(&main).unwrap();
    init_sample_repo(&main);
    run_git(
        &main,
        &[
            "worktree",
            "add",
            "-b",
            "feature",
            feature.to_str().unwrap(),
        ],
    );

    for step_yaml in [
        "command: cargo build\n",
        "command: cargo build\ninput_files: ['src/**']\n",
    ] {
        let step = StepFixture::new(step_yaml);
        let fingerprint = step.fingerprint(&main);
        assert_eq!(fingerprint, step.fingerprint(&feature));
        write_file(feature.join("src/lib.rs"), "pub fn changed() {}\n");
        assert_ne!(fingerprint, step.fingerprint(&feature));
        run_git(&feature, &["checkout", "--", "src/lib.rs"]);
    }
}

#[test]
fn fingerprint_is_shown_as_tree_and_a_sha256_digest() {
    let repo = sample_repo();
    let fingerprint = StepFixture::new("command: cargo build\n").fingerprint(repo.path());
    let shown = fingerprint.to_string();
    let digest = shown.strip_prefix("tree-").unwrap();
    assert_eq!(digest.len(), 64);
    assert!(digest.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(fingerprint.as_str(), shown);
}

#[test]
fn unlisted_file_change_keeps_the_fingerprint() {
    let repo = sample_repo();
    let step = StepFixture::new("command: cargo build\ninput_files: ['src/**']\n");
    let before = step.fingerprint(repo.path());
    write_file(repo.path().join("docs/readme.md"), "changed");
    assert_eq!(before, step.fingerprint(repo.path()));
}

#[test]
fn listed_file_change_alters_it() {
    let repo = sample_repo();
    let step = StepFixture::new("command: cargo build\ninput_files: ['src/**']\n");
    let (before, hashes_before) = step.known(repo.path());
    write_file(repo.path().join("src/lib.rs"), "changed");
    let (after, hashes_after) = step.known(repo.path());
    assert_ne!(before, after);
    assert_ne!(hashes_before["src/lib.rs"], hashes_after["src/lib.rs"]);
}

#[test]
fn adding_or_deleting_a_matching_file_alters_it() {
    let repo = sample_repo();
    let step = StepFixture::new("command: cargo build\ninput_files: ['src/**']\n");
    let before = step.fingerprint(repo.path());
    write_file(repo.path().join("src/new.rs"), "one");
    assert_ne!(before, step.fingerprint(repo.path()));
    fs::remove_file(repo.path().join("src/new.rs")).unwrap();
    assert_eq!(before, step.fingerprint(repo.path()));
    fs::remove_file(repo.path().join("src/lib.rs")).unwrap();
    assert_ne!(before, step.fingerprint(repo.path()));
}

#[test]
fn previously_absent_selected_path_appearing_changes_key() {
    let repo = sample_repo();
    let step = StepFixture::new("command: yarn install\ninput_files: [yarn.lock]\n");
    let (before, file_hashes) = step.known(repo.path());
    assert!(file_hashes.is_empty());
    write_file(repo.path().join("yarn.lock"), "one");
    assert_ne!(before, step.fingerprint(repo.path()));
}

#[test]
fn no_input_files_uses_tracked_and_untracked_files() {
    let repo = sample_repo();
    let step = StepFixture::new("command: cargo build\n");
    write_file(repo.path().join("untracked.txt"), "one");
    write_file(repo.path().join("target/out.bin"), "one");
    let (before, file_hashes) = step.known(repo.path());
    assert_eq!(
        file_hashes.keys().collect::<Vec<_>>(),
        [
            ".gitignore",
            "docs/readme.md",
            "src/lib.rs",
            "untracked.txt"
        ]
    );

    write_file(repo.path().join("target/out.bin"), "two");
    assert_eq!(before, step.fingerprint(repo.path()));
    write_file(repo.path().join("untracked.txt"), "two");
    let untracked_changed = step.fingerprint(repo.path());
    assert_ne!(before, untracked_changed);
    write_file(repo.path().join("docs/readme.md"), "two");
    assert_ne!(untracked_changed, step.fingerprint(repo.path()));

    let index = fs::read(repo.path().join(".git/index")).unwrap();
    step.fingerprint(repo.path());
    assert_eq!(fs::read(repo.path().join(".git/index")).unwrap(), index);
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(repo.path())
        .output()
        .unwrap();
    let status = String::from_utf8(status.stdout).unwrap();
    assert!(status.contains("?? untracked.txt"), "{status}");
}

#[test]
fn default_inputs_use_working_contents_not_commit() {
    let repo = sample_repo();
    let step = StepFixture::new("command: cargo build\n");
    let committed = step.fingerprint(repo.path());
    write_file(repo.path().join("src/lib.rs"), "changed");
    let edited = step.fingerprint(repo.path());
    assert_ne!(committed, edited);
    run_git(repo.path(), &["add", "."]);
    assert_eq!(edited, step.fingerprint(repo.path()));
    run_git(repo.path(), &["commit", "-m", "Change"]);
    assert_eq!(edited, step.fingerprint(repo.path()));
}

#[test]
fn change_check_never_narrows_the_default_scope() {
    let repo = sample_repo();
    let step = StepFixture::new(
        "command: cargo build\ncheck:\n  type: change\n  target: src/lib.rs\n  on_change: proceed\n",
    );
    let before = step.fingerprint(repo.path());
    write_file(repo.path().join("docs/readme.md"), "changed");
    assert_ne!(before, step.fingerprint(repo.path()));
}

#[test]
fn valid_pattern_matching_nothing_is_known() {
    let repo = sample_repo();
    let step = StepFixture::new("command: bundle install\ninput_files: ['lib/**/*.rb']\n");
    let (fingerprint, file_hashes) = step.known(repo.path());
    assert!(file_hashes.is_empty());
    assert_eq!(fingerprint, step.fingerprint(repo.path()));
}

#[test]
fn input_pattern_change_alters_it() {
    let repo = sample_repo();
    let one = StepFixture::new("command: cargo build\ninput_files: ['src/**']\n");
    let two = StepFixture::new("command: cargo build\ninput_files: ['src/**', 'lib/**']\n");
    assert_ne!(one.fingerprint(repo.path()), two.fingerprint(repo.path()));
}

#[cfg(unix)]
#[test]
fn unreadable_listed_file_is_unknown() {
    use std::os::unix::fs::PermissionsExt;

    let repo = sample_repo();
    let step = StepFixture::new("command: cargo build\ninput_files: ['src/**']\n");
    let locked = repo.path().join("src/lib.rs");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let outcome = step.outcome(repo.path());
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
    let FingerprintOutcome::Unknown { reason } = outcome else {
        panic!("an unreadable input must make the fingerprint unknown");
    };
    assert!(reason.starts_with("could not read input file 'src/lib.rs': "));
}

#[test]
fn failing_key_command_is_unknown() {
    let repo = sample_repo();
    let expected =
        "key command 'git rev-parse missing-ref' failed; fix the command so earlier results can be compared";
    let on_step = StepFixture::new(
        "command: cargo build\nresult_key:\n  commands: ['git rev-parse missing-ref']\n",
    );
    assert_eq!(on_step.unknown_reason(repo.path()), expected);
    let in_settings = StepFixture::new("command: cargo build\n")
        .with_settings("key:\n  commands: ['git rev-parse missing-ref']\n");
    assert_eq!(in_settings.unknown_reason(repo.path()), expected);
}

#[test]
fn shell_value_replacing_a_config_value_alters_it() {
    let repo = sample_repo();
    let step_yaml = "command: cargo build\nenv:\n  BUILD_MODE: debug\n";
    let from_config = StepFixture::new(step_yaml).fingerprint(repo.path());
    let from_shell = StepFixture::new(step_yaml).with_process_env("BUILD_MODE", "release");
    let same_value = StepFixture::new(step_yaml).with_process_env("BUILD_MODE", "debug");
    let unrelated = StepFixture::new(step_yaml).with_process_env("UNRELATED", "value");
    assert_ne!(from_config, from_shell.fingerprint(repo.path()));
    assert_eq!(from_config, same_value.fingerprint(repo.path()));
    assert_eq!(from_config, unrelated.fingerprint(repo.path()));
}

#[test]
fn shell_value_replacing_a_workflow_value_alters_it() {
    let repo = sample_repo();
    let mut step = StepFixture::new("command: cargo build\n");
    step.base_env
        .insert("BUILD_MODE".to_string(), "debug".to_string());
    let from_config = step.fingerprint(repo.path());
    let step = step.with_process_env("BUILD_MODE", "release");
    assert_ne!(from_config, step.fingerprint(repo.path()));
}

#[test]
fn settings_key_variable_alters_it() {
    let repo = sample_repo();
    let fingerprint = |value: &str| {
        StepFixture::new("command: cargo build\n")
            .with_settings("key:\n  env: [RUSTFLAGS]\n")
            .with_process_env("RUSTFLAGS", value)
            .fingerprint(repo.path())
    };
    assert_ne!(fingerprint("-O"), fingerprint("-g"));
}

#[test]
fn env_file_value_change_alters_it() {
    let repo = sample_repo();
    let step = StepFixture::new(
        "command: cargo build\nenv_file: target/build.env\ninput_files: ['src/**']\n",
    );
    let env_file = repo.path().join("target/build.env");
    write_file(env_file.clone(), "BUILD_MODE=debug\n");
    let before = step.fingerprint(repo.path());
    write_file(env_file, "BUILD_MODE=release\n");
    assert_ne!(before, step.fingerprint(repo.path()));

    let from_shell = StepFixture::new(
        "command: cargo build\nenv_file: target/build.env\ninput_files: ['src/**']\n",
    )
    .with_process_env("BUILD_MODE", "debug");
    assert_eq!(before, from_shell.fingerprint(repo.path()));
}

#[test]
fn files_false_ignores_every_file_change() {
    let repo = sample_repo();
    let step = StepFixture::new(
        "command: scripts/review.sh\ninput_files: ['src/**']\nresult_key:\n  env: [REVIEW_LEVEL]\n  files: false\n",
    );
    let (before, file_hashes) = step.known(repo.path());
    assert!(file_hashes.is_empty());
    write_file(repo.path().join("src/lib.rs"), "changed");
    write_file(repo.path().join("untracked.txt"), "one");
    assert_eq!(before, step.fingerprint(repo.path()));

    let other_level = step.with_process_env("REVIEW_LEVEL", "strict");
    assert_ne!(before, other_level.fingerprint(repo.path()));
}

#[test]
fn step_definition_changes_alter_it() {
    let repo = sample_repo();
    let base = StepFixture::new("command: cargo build\n").fingerprint(repo.path());
    for changed in [
        "command: cargo build --release\n",
        "command: cargo build\nrequires_sudo: true\n",
        "command: cargo build\nbefore: ['git status']\n",
        "command: cargo build\nafter: ['git status']\n",
        "command: cargo build\nenv:\n  BUILD_MODE: debug\n",
    ] {
        assert_ne!(
            base,
            StepFixture::new(changed).fingerprint(repo.path()),
            "{changed}"
        );
    }
}

#[test]
fn command_uses_the_value_the_step_receives() {
    let repo = sample_repo();
    let step_yaml = "command: 'cargo build --profile ${BUILD_MODE}'\nenv:\n  BUILD_MODE: debug\n";
    let written_out = "command: 'cargo build --profile debug'\nenv:\n  BUILD_MODE: debug\n";
    assert_eq!(
        StepFixture::new(step_yaml).fingerprint(repo.path()),
        StepFixture::new(written_out).fingerprint(repo.path())
    );
}

#[test]
fn effective_working_directory_and_target_affect_key_when_relevant() {
    let repo = sample_repo();
    for package in ["packages/api", "packages/web"] {
        write_file(repo.path().join(package).join("main.rs"), "same");
    }
    let api = repo.path().join("packages/api");
    let web = repo.path().join("packages/web");
    let step = StepFixture::new("command: cargo build\n");
    let on_linux = step.fingerprint(&api);
    assert_eq!(step.known(&api).1, step.known(&web).1);
    assert_ne!(on_linux, step.fingerprint(&web));
    assert_ne!(
        on_linux,
        step.on_platform("macos-aarch64").fingerprint(&api)
    );

    let step_yaml = "command: cargo build\nenv:\n  CARGO_BUILD_TARGET: x86_64-unknown-linux-gnu\n";
    let other_target = StepFixture::new(step_yaml)
        .with_process_env("CARGO_BUILD_TARGET", "wasm32-unknown-unknown");
    assert_ne!(
        StepFixture::new(step_yaml).fingerprint(&api),
        other_target.fingerprint(&api)
    );
}

#[test]
fn installed_tool_is_known() {
    let repo = sample_repo();
    let step = StepFixture::new("command: npm ci\nrequires: [node]\n")
        .with_tool("node", ToolPresence::Installed);
    assert_eq!(step.fingerprint(repo.path()), step.fingerprint(repo.path()));
}

#[test]
fn missing_tool_is_unknown_even_with_a_key_command() {
    let repo = sample_repo();
    for step_yaml in [
        "command: npm ci\nrequires: [node]\n",
        "command: npm ci\nrequires: [node]\nresult_key:\n  commands: ['git --version']\n",
    ] {
        let step = StepFixture::new(step_yaml).with_tool("node", ToolPresence::Missing);
        assert_eq!(
            step.unknown_reason(repo.path()),
            "this step requires 'node', which is not installed, so earlier results can't be compared"
        );
    }
}

#[test]
fn required_tool_without_an_entry_is_unknown() {
    let repo = sample_repo();
    let step = StepFixture::new("command: npm ci\nrequires: [git, node]\n")
        .with_tool("git", ToolPresence::Installed);
    assert_eq!(
        step.unknown_reason(repo.path()),
        "this step requires 'node', but bivvy did not look for it, so earlier results can't be compared"
    );
}

#[cfg(unix)]
#[test]
fn effective_tool_version_changes_fingerprint() {
    use std::os::unix::fs::PermissionsExt;

    let repo = sample_repo();
    let tools = TempDir::new().unwrap();
    let tool = tools.path().join("fake-tool");
    let install_version = |version: &str| {
        write_file(tool.clone(), &format!("#!/bin/sh\nprintf '{version}'\n"));
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    };
    let path = format!("{}:/usr/bin:/bin", tools.path().display());
    let step = |step_yaml: &str| {
        StepFixture::new(&format!(
            "command: fake-tool build\nrequires: [fake-tool]\n{step_yaml}"
        ))
        .with_tool("fake-tool", ToolPresence::Installed)
        .with_process_env("PATH", &path)
    };
    let changes_with_the_version = |step: &StepFixture| {
        install_version("1.0.0");
        let before = step.fingerprint(repo.path());
        assert_eq!(before, step.fingerprint(repo.path()));
        install_version("2.0.0");
        before != step.fingerprint(repo.path())
    };

    let on_step = step("result_key:\n  commands: ['fake-tool --version']\n");
    let in_settings = step("").with_settings("key:\n  commands: ['fake-tool --version']\n");
    assert!(changes_with_the_version(&on_step));
    assert!(changes_with_the_version(&in_settings));
    assert!(!changes_with_the_version(&step("")));
}

#[test]
fn unresolved_declared_tool_or_context_is_unknown() {
    let repo = sample_repo();
    let unresolved_tool = StepFixture::new("command: npm ci\nrequires: [node]\n");
    assert!(unresolved_tool
        .unknown_reason(repo.path())
        .contains("'node'"));

    let unresolved_variable = StepFixture::new("command: 'cargo build ${missing_flag}'\n");
    assert_eq!(
        unresolved_variable.unknown_reason(repo.path()),
        "the step's command or hooks use '${missing_flag}', which has no value"
    );

    let missing_env_file = StepFixture::new("command: cargo build\nenv_file: missing.env\n");
    assert_eq!(
        missing_env_file.unknown_reason(repo.path()),
        "could not load the step's env_file 'missing.env'"
    );
}

#[test]
fn unknown_reason_leaves_out_env_file_contents() {
    let repo = sample_repo();
    write_file(repo.path().join("broken.env"), "fake-secret-value\n");
    let step = StepFixture::new("command: cargo build\nenv_file: broken.env\n");
    assert_eq!(
        step.unknown_reason(repo.path()),
        "could not load the step's env_file 'broken.env'"
    );
}

#[test]
fn turned_off_settings_keys_are_left_out() {
    let repo = sample_repo();
    let build = StepFixture::new("command: cargo build\n")
        .with_settings("key:\n  platform: false\n  settings: false\n");
    let release = StepFixture::new("command: cargo build --release\n")
        .with_settings("key:\n  platform: false\n  settings: false\n")
        .on_platform("macos-aarch64");
    assert_eq!(
        build.fingerprint(repo.path()),
        release.fingerprint(repo.path())
    );
}

#[test]
fn variable_order_does_not_matter() {
    let repo = sample_repo();
    let fixture = |indexes: Vec<usize>| {
        let mut step = StepFixture::new("command: cargo build\n");
        for index in indexes {
            step.base_env
                .insert(format!("BASE_{index}"), index.to_string());
            step.step
                .env_vars
                .env
                .insert(format!("STEP_{index}"), index.to_string());
        }
        step.fingerprint(repo.path())
    };
    assert_eq!(fixture((0..10).collect()), fixture((0..10).rev().collect()));
}

#[test]
fn after_hook_using_the_step_outcome_is_known() {
    let repo = sample_repo();
    let fingerprint = |hook: &str| {
        StepFixture::new(&format!("command: cargo build\nafter: ['{hook}']\n"))
            .fingerprint(repo.path())
    };
    let outcome = fingerprint("git log ${BIVVY_STEP_OUTCOME}");
    assert_ne!(outcome, fingerprint("git log ${BIVVY_STEP_NAME}"));
    assert_ne!(outcome, fingerprint("git log ${BIVVY_STEP_EXIT_CODE}"));
}

#[test]
fn command_using_the_step_outcome_is_unknown() {
    let repo = sample_repo();
    let step = StepFixture::new("command: 'git log ${BIVVY_STEP_OUTCOME}'\n");
    assert_eq!(
        step.unknown_reason(repo.path()),
        "the step's command or hooks use '${BIVVY_STEP_OUTCOME}', which has no value"
    );
}

#[test]
fn missing_optional_env_file_is_known_and_its_creation_alters_it() {
    let repo = sample_repo();
    let step = StepFixture::new(
        "command: cargo build\nenv_file: target/build.env\nenv_file_optional: true\ninput_files: ['src/**']\n",
    );
    let before = step.fingerprint(repo.path());
    write_file(repo.path().join("target/build.env"), "BUILD_MODE=release\n");
    assert_ne!(before, step.fingerprint(repo.path()));
}

#[test]
fn failing_key_command_reason_leaves_out_variable_values() {
    let repo = sample_repo();
    let expected =
        "key command 'git rev-parse ${API_TOKEN}' failed; fix the command so earlier results can be compared";
    let on_step = StepFixture::new(
        "command: cargo build\nresult_key:\n  commands: ['git rev-parse ${API_TOKEN}']\n",
    );
    let in_settings = StepFixture::new("command: cargo build\n")
        .with_settings("key:\n  commands: ['git rev-parse ${API_TOKEN}']\n");
    for step in [on_step, in_settings] {
        let step = step.with_process_env("API_TOKEN", "fake-token-value");
        assert_eq!(step.unknown_reason(repo.path()), expected);
    }
}

#[test]
fn environment_and_workflow_count_only_when_turned_on() {
    let repo = sample_repo();
    for (setting, counts) in [
        ("key: {environment: true}", [true, false]),
        ("key: {workflow: true}", [false, true]),
        ("key: {}", [false, false]),
    ] {
        let fixture = || StepFixture::new("command: cargo build\n").with_settings(setting);
        let base = fixture().fingerprint(repo.path());
        let mut other_environment = fixture();
        other_environment.environment = "ci";
        let mut other_workflow = fixture();
        other_workflow.workflow = "release";
        assert_eq!(
            [
                base != other_environment.fingerprint(repo.path()),
                base != other_workflow.fingerprint(repo.path())
            ],
            counts,
            "{setting}"
        );
    }
}

#[test]
fn known_fingerprint_names_the_selected_files() {
    let repo = sample_repo();
    let step = StepFixture::new("command: cargo build\ninput_files: ['src/**']\n");
    let (_, file_hashes) = step.known(repo.path());
    assert_eq!(file_hashes.keys().collect::<Vec<_>>(), ["src/lib.rs"]);
}
