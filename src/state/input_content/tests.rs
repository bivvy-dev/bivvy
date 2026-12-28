use super::project_files::GitAccess;
use super::*;
use crate::state::git_tree::test_support::{init_git_dir, init_sample_repo, run_git};
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

struct Workspace {
    _temp: TempDir,
    project: PathBuf,
    home: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("project");
        let home = temp.path().join("home");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join(".gitconfig"), "").unwrap();
        Self {
            _temp: temp,
            project,
            home,
        }
    }

    fn with_repo() -> Self {
        let workspace = Self::new();
        init_sample_repo(&workspace.project);
        workspace
    }

    fn write(&self, path: &str, content: &str) {
        write_file(&self.project.join(path), content);
    }

    fn remove(&self, path: &str) {
        fs::remove_file(self.project.join(path)).unwrap();
    }

    fn scan(&self) -> ScanEnvironment {
        ScanEnvironment::isolated(&self.home)
    }

    fn read(&self, patterns: &[&str]) -> Result<InputContent, String> {
        read_inputs(&self.project, &spec(patterns), &self.scan())
    }

    fn digest(&self, patterns: &[&str]) -> String {
        self.read(patterns).unwrap().digest
    }

    fn paths(&self, patterns: &[&str]) -> Vec<String> {
        paths_of(&self.read(patterns).unwrap())
    }
}

fn write_file(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn read_inputs(
    project_root: &Path,
    inputs: &InputSpec,
    environment: &ScanEnvironment,
) -> Result<InputContent, String> {
    read_project_inputs(&ProjectScan::open(project_root, environment)?, inputs)
}

fn spec(patterns: &[&str]) -> InputSpec {
    let patterns: Vec<String> = patterns.iter().map(|p| p.to_string()).collect();
    InputSpec::from_patterns(&patterns)
}

fn paths_of(content: &InputContent) -> Vec<String> {
    content.file_hashes.keys().cloned().collect()
}

#[test]
fn listed_ignored_file_change_alters_it() {
    let workspace = Workspace::with_repo();
    workspace.write(".gitignore", ".env\ndist/\n");
    workspace.write(".env", "LEVEL=one\n");
    workspace.write("dist/app.js", "one");

    for pattern in [
        ".env",
        "dist",
        "dist/",
        "dist/**",
        "dist/*.js",
        "dist/**/*.js",
    ] {
        let changed_file = if pattern == ".env" {
            ".env"
        } else {
            "dist/app.js"
        };
        workspace.write(changed_file, "LEVEL=one\n");
        assert_eq!(workspace.paths(&[pattern]), vec![changed_file], "{pattern}");
        let before = workspace.digest(&[pattern]);
        workspace.write(changed_file, "LEVEL=two\n");
        assert_ne!(before, workspace.digest(&[pattern]), "{pattern}");
    }
}

#[test]
fn broad_pattern_leaves_out_ignored_folders() {
    let workspace = Workspace::with_repo();
    workspace.write("target/out.rs", "one");
    workspace.write("src/target/out.rs", "one");

    for patterns in [&["**/*.rs"][..], &["src"], &["src/**"]] {
        assert_eq!(workspace.paths(patterns), vec!["src/lib.rs"]);
        let before = workspace.digest(patterns);
        workspace.write("target/out.rs", "two");
        workspace.write("src/target/out.rs", "two");
        assert_eq!(before, workspace.digest(patterns));
        workspace.write("target/out.rs", "one");
        workspace.write("src/target/out.rs", "one");
    }
}

#[test]
fn named_folder_with_ignored_contents_counts() {
    let keep_one_file = Workspace::with_repo();
    keep_one_file.write(".gitignore", "target/\ndist/*\n!dist/.gitkeep\n");
    keep_one_file.write("dist/.gitkeep", "");

    let force_added = Workspace::with_repo();
    force_added.write(".gitignore", "target/\ndist/\n");
    force_added.write("dist/.gitkeep", "");
    run_git(&force_added.project, &["add", "--force", "dist/.gitkeep"]);

    let own_ignore_file = Workspace::with_repo();
    own_ignore_file.write("dist/.gitignore", "*\n");

    for workspace in [keep_one_file, force_added, own_ignore_file] {
        workspace.write("src/target/out.rs", "one");
        for pattern in ["dist", "dist/**", "dist/*.js"] {
            workspace.write("dist/app.js", "one");
            let paths = workspace.paths(&[pattern]);
            assert!(paths.contains(&"dist/app.js".to_string()), "{pattern}");
            let before = workspace.digest(&[pattern]);
            workspace.write("dist/app.js", "two");
            assert_ne!(before, workspace.digest(&[pattern]), "{pattern}");
        }
        assert_eq!(workspace.paths(&["src/**"]), vec!["src/lib.rs"]);
    }
}

#[test]
fn named_submodule_keeps_its_own_ignore_rules() {
    let workspace = Workspace::with_repo();
    workspace.write(".gitignore", "vendor/\n");
    let nested = workspace.project.join("vendor");
    fs::create_dir_all(&nested).unwrap();
    init_git_dir(&nested);
    workspace.write("vendor/.gitignore", "*.log\n");
    run_git(&nested, &["add", "."]);
    run_git(&nested, &["commit", "-m", "Initial commit"]);
    run_git(&workspace.project, &["add", "--force", "vendor"]);
    workspace.write("vendor/debug.log", "one");

    assert_eq!(workspace.paths(&["vendor"]), vec!["vendor/.gitignore"]);
}

#[test]
fn damaged_repository_is_an_error() {
    let top_level = Workspace::with_repo();
    top_level.remove(".git/HEAD");
    assert!(top_level
        .read(&[])
        .unwrap_err()
        .starts_with("could not list the project's files: fatal: not a git repository"));

    let parent = Workspace::with_repo();
    parent.write("web/app.js", "one");
    parent.remove(".git/HEAD");
    let in_subfolder = read_inputs(
        &parent.project.join("web"),
        &InputSpec::DefaultScope,
        &parent.scan(),
    );
    assert!(in_subfolder
        .unwrap_err()
        .starts_with("could not list the project's files: "));
}

#[test]
fn damaged_repository_inside_another_repository_is_an_error() {
    let workspace = Workspace::with_repo();
    let nested = workspace.project.join("vendor");
    fs::create_dir_all(&nested).unwrap();
    init_sample_repo(&nested);
    run_git(&workspace.project, &["add", "vendor"]);
    workspace.remove("vendor/.git/HEAD");

    let as_project = read_inputs(&nested, &InputSpec::DefaultScope, &workspace.scan());
    for result in [workspace.read(&[]), as_project] {
        let reason = result.unwrap_err();
        assert!(reason.starts_with("could not list the project's files: "));
        assert!(reason.ends_with("holds a .git entry that git can't use"));
    }
}

#[test]
fn inherited_git_variables_do_not_change_the_listing() {
    let other = Workspace::with_repo();
    let ignore_file = other.home.join("ignore");
    write_file(&ignore_file, "notes.txt\n");
    let git_dir = other.project.join(".git");
    let inherited = [
        ("GIT_DIR", git_dir.clone().into_os_string()),
        ("GIT_INDEX_FILE", git_dir.join("index").into_os_string()),
        ("GIT_CONFIG_COUNT", "1".into()),
        ("GIT_CONFIG_KEY_0", "core.excludesFile".into()),
        ("GIT_CONFIG_VALUE_0", ignore_file.into_os_string()),
    ];

    for workspace in [Workspace::with_repo(), Workspace::new()] {
        workspace.write("notes.txt", "one");
        let expected = workspace.read(&[]).unwrap();
        let mut scan = workspace.scan();
        let GitAccess::Available { env } = &mut scan.git else {
            panic!("the test scan uses git");
        };
        env.extend(
            inherited
                .iter()
                .map(|(name, value)| (name.to_string(), value.clone())),
        );
        let actual = read_inputs(&workspace.project, &InputSpec::DefaultScope, &scan).unwrap();
        assert_eq!(expected, actual);
        assert!(paths_of(&actual).contains(&"notes.txt".to_string()));
    }
}

#[test]
fn listed_outside_file_change_alters_it() {
    let workspace = Workspace::with_repo();
    let outside = workspace.project.join("../shared.toml");
    let absolute = workspace.home.join("tool.toml");
    let absolute_pattern = absolute.to_str().unwrap();

    for (file, pattern) in [
        (&outside, "../shared.toml"),
        (&outside, "src/../../shared.toml"),
        (&absolute, absolute_pattern),
    ] {
        let absent = workspace.digest(&[pattern]);
        write_file(file, "one");
        let first = workspace.digest(&[pattern]);
        assert_ne!(absent, first);
        assert_eq!(first, workspace.digest(&[pattern]));
        write_file(file, "two");
        assert_ne!(first, workspace.digest(&[pattern]));
        fs::remove_file(file).unwrap();
        assert_eq!(absent, workspace.digest(&[pattern]));
    }
}

#[test]
fn outside_file_alone_does_not_bring_in_project_files() {
    let workspace = Workspace::with_repo();
    write_file(&workspace.project.join("../shared.toml"), "one");

    assert_eq!(workspace.paths(&["../shared.toml"]), vec!["../shared.toml"]);
    assert_eq!(
        workspace.paths(&["../shared.toml", "!docs/**"]),
        vec!["../shared.toml"]
    );
    assert!(workspace
        .paths(&["../shared.toml", "!../shared.toml"])
        .is_empty());
}

#[test]
fn outside_glob_is_an_error() {
    let workspace = Workspace::with_repo();
    assert_eq!(
        workspace.read(&["../shared/**"]).unwrap_err(),
        "input pattern '../shared/**' uses a wildcard outside the project folder; name each outside file exactly"
    );

    write_file(&workspace.home.join("shared/tool.toml"), "one");
    let absolute_glob = format!("{}/shared/*.toml", workspace.home.display());
    assert_eq!(
        workspace.read(&[&absolute_glob]).unwrap_err(),
        format!("input pattern '{absolute_glob}' uses a wildcard outside the project folder; name each outside file exactly")
    );
}

#[test]
fn outside_folder_is_an_error() {
    let workspace = Workspace::with_repo();
    fs::create_dir_all(workspace.project.join("../shared")).unwrap();
    assert_eq!(
        workspace.read(&["../shared"]).unwrap_err(),
        "input file '../shared' is a folder outside the project; name each outside file exactly"
    );
}

#[test]
fn leading_slash_still_means_the_project_folder() {
    let workspace = Workspace::with_repo();
    assert_eq!(workspace.paths(&["/src/**"]), vec!["src/lib.rs"]);
    assert_eq!(workspace.paths(&["/src/lib.rs"]), vec!["src/lib.rs"]);
}

#[test]
fn listed_files_work_outside_a_git_repo() {
    let workspace = Workspace::new();
    workspace.write("src/main.py", "one");
    workspace.write("notes.txt", "one");

    assert_eq!(workspace.paths(&["src/**"]), vec!["src/main.py"]);
    let before = workspace.digest(&["src/**"]);
    workspace.write("notes.txt", "two");
    assert_eq!(before, workspace.digest(&["src/**"]));
    workspace.write("src/main.py", "two");
    assert_ne!(before, workspace.digest(&["src/**"]));
}

#[test]
fn no_input_files_outside_git_uses_the_project_folder() {
    let workspace = Workspace::new();
    workspace.write("src/main.py", "one");
    assert_eq!(workspace.paths(&[]), vec!["src/main.py"]);

    let before = workspace.digest(&[]);
    workspace.write("notes.txt", "one");
    assert_ne!(before, workspace.digest(&[]));
    workspace.remove("notes.txt");
    assert_eq!(before, workspace.digest(&[]));
    assert!(!workspace.project.join(".git").exists());
}

#[test]
fn project_folder_scope_without_git_includes_every_file() {
    let workspace = Workspace::new();
    workspace.write(".gitignore", "*.log\n");
    workspace.write("debug.log", "one");
    workspace.write(".git/HEAD", "ref: refs/heads/main\n");
    let scan = ScanEnvironment {
        git: GitAccess::Missing,
        ..workspace.scan()
    };

    let content = read_inputs(&workspace.project, &InputSpec::DefaultScope, &scan).unwrap();
    assert_eq!(paths_of(&content), vec![".gitignore", "debug.log"]);
}

#[test]
fn project_folder_scope_leaves_out_version_control_and_bivvy_state() {
    let workspace = Workspace::new();
    workspace.write("app.py", "one");
    workspace.write("web/.bivvy/config.yml", "app_name: demo\n");
    for folder in [".hg", ".svn", ".jj"] {
        workspace.write(&format!("{folder}/state"), "one");
    }
    workspace.write(".bivvy/projects/abc/state.yml", "one");
    let home = Some(workspace.project.clone());

    for git in [workspace.scan().git, GitAccess::Missing] {
        let scan = ScanEnvironment {
            git,
            home: home.clone(),
        };
        let content = read_inputs(&workspace.project, &InputSpec::DefaultScope, &scan).unwrap();
        assert_eq!(paths_of(&content), vec!["app.py", "web/.bivvy/config.yml"]);
    }
}

#[test]
fn project_bivvy_folder_counts() {
    let workspace = Workspace::new();
    workspace.write(".bivvy/config.yml", "app_name: demo\n");
    assert_eq!(workspace.paths(&[]), vec![".bivvy/config.yml"]);
}

#[test]
fn repo_scope_leaves_out_bivvy_state() {
    let workspace = Workspace::with_repo();
    let scan = ScanEnvironment {
        home: Some(workspace.project.clone()),
        ..workspace.scan()
    };
    let read = || read_inputs(&workspace.project, &InputSpec::DefaultScope, &scan).unwrap();
    let before = read();
    workspace.write(".bivvy/projects/abc/state.yml", "one");
    assert_eq!(before, read());
}

#[test]
fn project_folder_scope_applies_gitignore() {
    let workspace = Workspace::new();
    workspace.write(".gitignore", "*.log\nbuild/\n");
    workspace.write("app.py", "one");
    workspace.write("debug.log", "one");
    workspace.write("build/app.pyc", "one");
    workspace.write("web/.gitignore", "cache.txt\n");
    workspace.write("web/cache.txt", "one");

    assert_eq!(
        workspace.paths(&[]),
        vec![".gitignore", "app.py", "web/.gitignore"]
    );
}

#[test]
fn project_folder_scope_includes_nested_git_repos() {
    let workspace = Workspace::new();
    workspace.write("app.py", "one");
    workspace.write("vendor/tool/tracked.txt", "one");
    let nested = workspace.project.join("vendor/tool");
    init_git_dir(&nested);
    workspace.write("vendor/tool/.gitignore", "*.log\n");
    run_git(&nested, &["add", "."]);
    run_git(&nested, &["commit", "-m", "Initial commit"]);
    workspace.write("vendor/tool/untracked.txt", "one");
    workspace.write("vendor/tool/debug.log", "one");

    assert_eq!(
        workspace.paths(&[]),
        vec![
            "app.py",
            "vendor/tool/.gitignore",
            "vendor/tool/tracked.txt",
            "vendor/tool/untracked.txt"
        ]
    );
}

#[test]
fn checked_out_submodule_files_count() {
    let workspace = Workspace::with_repo();
    let nested = workspace.project.join("vendor");
    fs::create_dir_all(&nested).unwrap();
    init_git_dir(&nested);
    workspace.write("vendor/tool.txt", "one");
    run_git(&nested, &["add", "."]);
    run_git(&nested, &["commit", "-m", "Initial commit"]);
    run_git(&workspace.project, &["add", "vendor"]);

    assert_eq!(workspace.paths(&["vendor"]), vec!["vendor/tool.txt"]);
    let before = workspace.digest(&[]);
    workspace.write("vendor/tool.txt", "two");
    assert_ne!(before, workspace.digest(&[]));
}

#[test]
fn uninitialized_submodule_counts_as_its_recorded_commit() {
    let workspace = Workspace::with_repo();
    fs::create_dir_all(workspace.project.join("vendor")).unwrap();
    let record_commit = |commit: &str| {
        let entry = format!("160000,{commit},vendor");
        run_git(
            &workspace.project,
            &["update-index", "--add", "--cacheinfo", &entry],
        );
    };
    record_commit("1111111111111111111111111111111111111111");
    assert_eq!(workspace.paths(&["vendor/**"]), vec!["vendor"]);
    let before = workspace.digest(&[]);
    record_commit("2222222222222222222222222222222222222222");
    assert_ne!(before, workspace.digest(&[]));
}

#[test]
fn failed_listing_is_an_error() {
    let workspace = Workspace::with_repo();
    workspace.write(".git/index", "not an index");
    for patterns in [&[][..], &["src/**"]] {
        assert!(workspace
            .read(patterns)
            .unwrap_err()
            .starts_with("could not list the project's files: "));
    }
}

#[test]
fn renamed_file_alters_it() {
    let workspace = Workspace::with_repo();
    let before = workspace.digest(&["src/**"]);
    fs::rename(
        workspace.project.join("src/lib.rs"),
        workspace.project.join("src/main.rs"),
    )
    .unwrap();
    assert_ne!(before, workspace.digest(&["src/**"]));
}

#[test]
fn ignored_folder_in_a_nested_repo_can_be_named() {
    let workspace = Workspace::with_repo();
    let nested = workspace.project.join("vendor");
    fs::create_dir_all(&nested).unwrap();
    init_git_dir(&nested);
    workspace.write("vendor/.gitignore", "dist/\n");
    workspace.write("vendor/dist/app.js", "one");
    assert_eq!(workspace.paths(&["vendor"]), vec!["vendor/.gitignore"]);
    assert_eq!(
        workspace.paths(&["vendor/dist/*.js"]),
        vec!["vendor/dist/app.js"]
    );
}

#[test]
fn home_path_names_an_outside_file() {
    let workspace = Workspace::with_repo();
    let absent = workspace.digest(&["~/tool.toml"]);
    write_file(&workspace.home.join("tool.toml"), "one");
    assert_eq!(workspace.paths(&["~/tool.toml"]), vec!["~/tool.toml"]);
    assert_ne!(absent, workspace.digest(&["~/tool.toml"]));
    assert_eq!(
        workspace.read(&["~/tools/*.toml"]).unwrap_err(),
        "input pattern '~/tools/*.toml' uses a wildcard outside the project folder; name each outside file exactly"
    );
}

#[test]
fn repo_scope_includes_files_in_nested_git_repos() {
    let workspace = Workspace::with_repo();
    let nested = workspace.project.join("vendor");
    fs::create_dir_all(&nested).unwrap();
    init_git_dir(&nested);
    workspace.write("vendor/tool.txt", "one");

    let before = workspace.digest(&["vendor/**"]);
    assert_eq!(workspace.paths(&["vendor/**"]), vec!["vendor/tool.txt"]);
    workspace.write("vendor/tool.txt", "two");
    assert_ne!(before, workspace.digest(&["vendor/**"]));
}

#[test]
fn global_ignore_settings_do_not_change_the_project_folder_scope() {
    let workspace = Workspace::new();
    workspace.write("app.py", "one");
    workspace.write("notes.txt", "one");
    let before = workspace.digest(&[]);

    write_file(&workspace.home.join(".config/git/ignore"), "notes.txt\n");
    assert_eq!(before, workspace.digest(&[]));

    let ignore_file = workspace.home.join("global-ignore");
    write_file(&ignore_file, "notes.txt\n");
    let ignore_path = ignore_file.display().to_string().replace('\\', "/");
    write_file(
        &workspace.home.join(".gitconfig"),
        &format!("[core]\n\texcludesFile = {ignore_path}\n"),
    );
    assert_eq!(workspace.paths(&[]), vec!["app.py", "notes.txt"]);
    assert_eq!(before, workspace.digest(&[]));
}

#[test]
fn project_in_an_ignored_folder_of_another_repo_uses_the_project_folder() {
    let workspace = Workspace::with_repo();
    workspace.write("target/demo/app.py", "one");
    let content = read_inputs(
        &workspace.project.join("target/demo"),
        &InputSpec::DefaultScope,
        &workspace.scan(),
    )
    .unwrap();
    assert_eq!(paths_of(&content), vec!["app.py"]);
}

#[test]
fn force_added_project_in_an_ignored_folder_keeps_its_tracked_files() {
    let workspace = Workspace::with_repo();
    workspace.write(".gitignore", "vendor/\n");
    workspace.write("vendor/app/.gitignore", "*.lock\n");
    workspace.write("vendor/app/tool.lock", "one");
    run_git(&workspace.project, &["add", "--force", "vendor/app"]);
    let project = workspace.project.join("vendor/app");
    let read = || read_inputs(&project, &InputSpec::DefaultScope, &workspace.scan()).unwrap();

    let before = read();
    assert_eq!(paths_of(&before), vec![".gitignore", "tool.lock"]);
    workspace.write("vendor/app/tool.lock", "two");
    assert_ne!(before.digest, read().digest);
}

#[test]
fn bare_repository_container_says_it_is_not_a_working_folder() {
    let workspace = Workspace::new();
    run_git(&workspace.project, &["init", "--bare", ".bare"]);
    workspace.write(".git", "gitdir: ./.bare\n");
    assert_eq!(
        workspace.read(&[]).unwrap_err(),
        "could not list the project's files: the project folder is not a git working folder"
    );
}

#[test]
fn single_level_pattern_selects_ignored_files() {
    let workspace = Workspace::with_repo();
    workspace.write(
        ".gitignore",
        "target/\ndist/*.js\npackages/*/build/\n*.local\n",
    );
    workspace.write("dist/tracked.js", "one");
    run_git(&workspace.project, &["add", "--force", "dist/tracked.js"]);
    workspace.write("dist/app.js", "one");
    workspace.write("dist/notes.txt", "one");
    workspace.write("dist/deep/inner.js", "one");
    workspace.write("packages/api/build/out.js", "one");
    workspace.write("packages/api/env.local", "one");
    workspace.write("app.local", "one");

    for (patterns, expected) in [
        (&["dist/*.js"][..], &["dist/app.js", "dist/tracked.js"][..]),
        (&["dist/ap?.js"], &["dist/app.js"]),
        (&["dist/*.js", "!dist/app.js"], &["dist/tracked.js"]),
        (&["packages/*/build/*.js"], &["packages/api/build/out.js"]),
        (&["packages/*/env.local"], &["packages/api/env.local"]),
        (&["*.local"], &["app.local"]),
        (
            &["dist/**"],
            &["dist/deep/inner.js", "dist/notes.txt", "dist/tracked.js"],
        ),
        (&["**/*.local"], &[]),
    ] {
        assert_eq!(workspace.paths(patterns), expected, "{patterns:?}");
    }

    let before = workspace.digest(&["dist/*.js"]);
    workspace.write("dist/app.js", "two");
    assert_ne!(before, workspace.digest(&["dist/*.js"]));
}

#[test]
fn single_level_pattern_can_name_a_version_control_folder() {
    let workspace = Workspace::with_repo();
    assert_eq!(workspace.paths(&[".git/HEA?"]), vec![".git/HEAD"]);
}

#[test]
fn single_level_pattern_leaves_out_version_control_and_bivvy_state() {
    let workspace = Workspace::with_repo();
    workspace.write(".bivvy/config", "one");
    workspace.write("web/config", "one");
    let scan = ScanEnvironment {
        home: Some(workspace.project.clone()),
        ..workspace.scan()
    };
    let content = read_inputs(&workspace.project, &spec(&["*/config"]), &scan).unwrap();
    assert_eq!(paths_of(&content), vec!["web/config"]);
}

#[test]
fn explicit_positive_patterns_replace_the_default_scope() {
    let workspace = Workspace::new();
    workspace.write("app.py", "one");
    workspace.write("notes.txt", "one");
    let before = workspace.digest(&["*.py"]);

    workspace.write("notes.txt", "two");
    assert_eq!(workspace.paths(&["*.py"]), vec!["app.py"]);
    assert_eq!(before, workspace.digest(&["*.py"]));
}

#[test]
fn exclusions_alone_keep_the_rest_of_the_default_scope() {
    let workspace = Workspace::with_repo();
    assert_eq!(
        workspace.paths(&["!docs/**"]),
        vec![".gitignore", "src/lib.rs"]
    );
    let before = workspace.digest(&["!docs/**"]);
    workspace.write("docs/readme.md", "changed");
    assert_eq!(before, workspace.digest(&["!docs/**"]));
    workspace.write("extra.txt", "one");
    assert_ne!(before, workspace.digest(&["!docs/**"]));
}

#[test]
fn exclusion_matching_nothing_is_allowed() {
    let workspace = Workspace::with_repo();
    assert_eq!(workspace.digest(&[]), workspace.digest(&["!missing/**"]));
    assert_eq!(
        workspace.paths(&["src/**", "!missing/**"]),
        vec!["src/lib.rs"]
    );
}

#[test]
fn parent_steps_that_stay_in_the_project_are_resolved() {
    let workspace = Workspace::with_repo();
    assert_eq!(
        workspace.paths(&["src/../docs/**", "./docs/../src/lib.rs"]),
        vec!["docs/readme.md", "src/lib.rs"]
    );
}

#[test]
fn later_patterns_override_earlier_ones() {
    let workspace = Workspace::with_repo();
    workspace.write("src/generated/a.rs", "one");
    workspace.write("src/generated/keep.rs", "one");
    assert_eq!(
        workspace.paths(&["src/**", "!src/generated/**", "src/generated/keep.rs"]),
        vec!["src/generated/keep.rs", "src/lib.rs"]
    );
}

#[test]
fn valid_unmatched_pattern_alongside_matching_pattern_is_allowed() {
    let workspace = Workspace::with_repo();
    assert_eq!(
        workspace.paths(&["src/**", "yarn.lock", "lib/**/*.rb"]),
        vec!["src/lib.rs"]
    );
}

#[test]
fn absent_exact_input_is_a_valid_empty_selection() {
    let workspace = Workspace::with_repo();
    assert!(workspace.paths(&["yarn.lock"]).is_empty());
}

#[test]
fn empty_selection_is_repeatable_and_malformed_pattern_is_config_error() {
    let workspace = Workspace::with_repo();
    let empty = workspace.digest(&["lib/**/*.rb"]);
    assert_eq!(empty, workspace.digest(&["lib/**/*.rb"]));
    workspace.write("src/lib.rs", "changed");
    assert_eq!(empty, workspace.digest(&["lib/**/*.rb"]));

    assert_eq!(
        workspace.read(&["src/**", ""]).unwrap_err(),
        "input pattern must not be empty"
    );
    assert_eq!(
        workspace.read(&["!"]).unwrap_err(),
        "negated input pattern '!' must include a path or glob"
    );
}

#[test]
fn deleted_tracked_file_leaves_the_selection() {
    let workspace = Workspace::with_repo();
    workspace.remove("src/lib.rs");
    assert_eq!(workspace.paths(&[]), vec![".gitignore", "docs/readme.md"]);
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn executable_bit_alters_it() {
        let workspace = Workspace::with_repo();
        let before = workspace.digest(&["src/lib.rs"]);
        fs::set_permissions(
            workspace.project.join("src/lib.rs"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        assert_ne!(before, workspace.digest(&["src/lib.rs"]));
    }

    #[test]
    fn unreadable_selected_file_is_an_error() {
        let workspace = Workspace::with_repo();
        let locked = workspace.project.join("src/lib.rs");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let result = workspace.read(&["src/lib.rs"]);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(result
            .unwrap_err()
            .starts_with("could not read input file 'src/lib.rs': "));
    }

    #[test]
    fn unreadable_folder_is_an_error() {
        for workspace in [Workspace::new(), Workspace::with_repo()] {
            workspace.write("private/notes.txt", "one");
            let folder = workspace.project.join("private");
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).unwrap();
            let with_git = workspace.read(&[]);
            let without_git = read_inputs(
                &workspace.project,
                &InputSpec::DefaultScope,
                &ScanEnvironment {
                    git: GitAccess::Missing,
                    ..workspace.scan()
                },
            );
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
            for result in [with_git, without_git] {
                assert!(result
                    .unwrap_err()
                    .starts_with("could not list the project's files: "));
            }
        }
    }

    #[test]
    fn ignored_folder_with_special_characters_can_be_named() {
        let workspace = Workspace::with_repo();
        workspace.write(".gitignore", "*cache*/\n");
        for folder in [":cache", "[cache]", "cache two"] {
            let file = format!("{folder}/data.txt");
            workspace.write(&file, "one");
            assert_eq!(workspace.paths(&[folder]), vec![file]);
        }
    }

    #[test]
    fn single_level_pattern_does_not_open_folders_it_cannot_reach() {
        let workspace = Workspace::with_repo();
        workspace.write(".gitignore", "dist/\n");
        workspace.write("dist/app.js", "one");
        workspace.write("dist/private/inner.js", "one");
        write_file(&workspace.project.join("../outside/lib.js"), "one");
        symlink("../outside", workspace.project.join("linked")).unwrap();
        let folder = workspace.project.join("dist/private");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).unwrap();
        let results = [workspace.read(&["dist/*.js"]), workspace.read(&["*/*.js"])];
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        for result in results {
            assert_eq!(paths_of(&result.unwrap()), vec!["dist/app.js"]);
        }
    }

    #[test]
    fn named_link_to_a_project_folder_includes_its_files() {
        let workspace = Workspace::with_repo();
        workspace.write(".gitignore", "target/\ndist/\n");
        workspace.write("src/target/out.rs", "one");
        workspace.write("dist/app.js", "one");
        symlink("src", workspace.project.join("current")).unwrap();
        symlink("dist", workspace.project.join("built")).unwrap();

        for (link, target_file) in [("current", "src/lib.rs"), ("built", "dist/app.js")] {
            let file_name = target_file.split('/').next_back().unwrap();
            assert_eq!(
                workspace.paths(&[link]),
                vec![link.to_string(), format!("{link}/{file_name}")]
            );
            let before = workspace.digest(&[link]);
            workspace.write(target_file, "changed");
            assert_ne!(before, workspace.digest(&[link]));
        }
        assert_eq!(
            workspace.paths(&["current", "!current/lib.rs"]),
            vec!["current"]
        );
        assert!(workspace.paths(&[]).contains(&"current".to_string()));
    }

    #[test]
    fn named_link_to_an_outside_folder_is_an_error() {
        let workspace = Workspace::with_repo();
        write_file(&workspace.project.join("../outside/data.txt"), "one");
        symlink("../outside", workspace.project.join("link")).unwrap();
        assert_eq!(
            workspace.read(&["link"]).unwrap_err(),
            "input pattern 'link' goes through the symbolic link 'link'; name the real path instead"
        );
    }

    #[test]
    fn links_that_loop_end() {
        let workspace = Workspace::with_repo();
        symlink("..", workspace.project.join("src/parent")).unwrap();
        symlink("src", workspace.project.join("current")).unwrap();
        assert_eq!(
            workspace.paths(&["current"]),
            vec!["current", "current/lib.rs", "current/parent"]
        );
        let through_root = workspace.paths(&["src/parent"]);
        assert!(through_root.contains(&"src/parent/src/lib.rs".to_string()));

        symlink("second", workspace.project.join("first")).unwrap();
        symlink("first", workspace.project.join("second")).unwrap();
        assert!(workspace
            .read(&["first"])
            .unwrap_err()
            .starts_with("could not read input file 'first': "));
    }

    #[test]
    fn unreadable_link_target_is_an_error_and_a_missing_one_is_not() {
        let workspace = Workspace::with_repo();
        let target = workspace.project.join("../locked/data.txt");
        write_file(&target, "one");
        symlink("../locked/data.txt", workspace.project.join("file-link")).unwrap();
        let folder = target.parent().unwrap();
        fs::set_permissions(folder, fs::Permissions::from_mode(0o000)).unwrap();
        let results = [workspace.read(&[]), workspace.read(&["file-link"])];
        fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
        for result in results {
            assert!(result
                .unwrap_err()
                .starts_with("could not read input file 'file-link': "));
        }

        fs::remove_file(&target).unwrap();
        assert_eq!(workspace.paths(&["file-link"]), vec!["file-link"]);
    }

    #[test]
    fn tracked_folder_replaced_by_a_link_is_not_followed() {
        let workspace = Workspace::with_repo();
        write_file(&workspace.project.join("../outside/lib.rs"), "one");
        fs::remove_dir_all(workspace.project.join("src")).unwrap();
        symlink("../outside", workspace.project.join("src")).unwrap();
        assert_eq!(
            workspace.paths(&[]),
            vec![".gitignore", "docs/readme.md", "src"]
        );
    }

    #[test]
    fn symlink_is_not_followed_outside_the_project() {
        for workspace in [Workspace::new(), Workspace::with_repo()] {
            let secret = workspace.project.join("../outside/data.txt");
            write_file(&secret, "one");
            symlink("../outside", workspace.project.join("folder-link")).unwrap();
            symlink("../outside/data.txt", workspace.project.join("file-link")).unwrap();

            let paths = workspace.paths(&[]);
            assert!(paths.contains(&"folder-link".to_string()));
            assert!(paths.contains(&"file-link".to_string()));
            assert!(!paths.contains(&"folder-link/data.txt".to_string()));

            let before = workspace.digest(&[]);
            write_file(&secret, "two");
            assert_eq!(before, workspace.digest(&[]));

            fs::remove_file(workspace.project.join("file-link")).unwrap();
            symlink("../outside/other.txt", workspace.project.join("file-link")).unwrap();
            assert_ne!(before, workspace.digest(&[]));
        }
    }

    #[test]
    fn symlink_to_a_project_file_tracks_that_files_content() {
        let workspace = Workspace::with_repo();
        symlink("src/lib.rs", workspace.project.join("current")).unwrap();
        let before = workspace.digest(&["current"]);
        workspace.write("src/lib.rs", "changed");
        assert_ne!(before, workspace.digest(&["current"]));
    }

    #[test]
    fn pattern_through_a_linked_folder_is_an_error() {
        let workspace = Workspace::with_repo();
        write_file(&workspace.project.join("../outside/data.txt"), "one");
        symlink("../outside", workspace.project.join("link")).unwrap();
        for pattern in ["link/data.txt", "link/**"] {
            assert_eq!(
                workspace.read(&[pattern]).unwrap_err(),
                format!("input pattern '{pattern}' goes through the symbolic link 'link'; name the real path instead")
            );
        }
    }
}

#[test]
fn edit_that_keeps_size_and_modified_time_alters_it() {
    let workspace = Workspace::with_repo();
    let path = workspace.project.join("src/lib.rs");
    fs::write(&path, "one").unwrap();
    run_git(&workspace.project, &["add", "src/lib.rs"]);
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let before = workspace.digest(&[]);

    fs::write(&path, "two").unwrap();
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(modified).unwrap();

    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    assert_ne!(workspace.digest(&[]), before);
}

#[test]
fn run_lock_in_the_project_folder_never_counts() {
    let workspace = Workspace::new();
    workspace.write(".bivvy/config.yml", "app_name: demo\n");
    let before = workspace.digest(&[]);

    workspace.write(".bivvy/run.lock", "{}");

    workspace.write(".bivvy/run.lock.os", "");

    assert_eq!(workspace.paths(&[]), vec![".bivvy/config.yml"]);
    assert_eq!(workspace.digest(&[]), before);
}

#[test]
fn file_named_like_the_run_lock_counts() {
    for workspace in [Workspace::new(), Workspace::with_repo()] {
        let similar = [
            ".bivvy/run.lock.md",
            ".bivvy/run.lock.os.txt",
            ".bivvy/run.locks/notes.txt",
            "app/.bivvy/run.lock",
        ];
        for path in similar {
            workspace.write(path, "one");
        }
        workspace.write(".bivvy/run.lock", "{}");
        workspace.write(".bivvy/run.lock.os", "");

        let paths = workspace.paths(&[]);
        for path in similar {
            assert!(paths.contains(&path.to_string()), "{path}: {paths:?}");
        }
        for path in [".bivvy/run.lock", ".bivvy/run.lock.os"] {
            assert!(!paths.contains(&path.to_string()), "{path}: {paths:?}");
        }
    }
}
