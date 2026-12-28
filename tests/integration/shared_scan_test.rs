//! Tests for how often a run reads the project's files, and for what makes it read them again.

#[cfg(unix)]
use std::fs;

use crate::reuse_project::{
    edit_in, Case, Report, ReuseProject, ALL_CASES, CHANGED_SINCE, FOLDER_CASES, NO_RESULT,
};

fn assert_reused(report: &Report, step: &str, context: &str) {
    assert_eq!(report.exit_code, Some(0), "{context}: {}", report.stderr);
    assert_eq!(
        report.step(step)["decision"],
        "reused_recorded_result",
        "{context}: {step}"
    );
}

fn assert_ran_because(report: &Report, step: &str, reason: &str, context: &str) {
    assert_eq!(report.exit_code, Some(0), "{context}: {}", report.stderr);
    assert_eq!(report.step(step)["decision"], "passed", "{context}: {step}");
    assert_eq!(report.reason(step), reason, "{context}: {step}");
}

#[cfg(unix)]
const FOUR_STEPS: &str = r#"
steps:
  first: {command: "{count:first}"}
  second: {command: "{count:second}"}
  third: {command: "{count:third}"}
  fourth: {command: "{count:fourth}"}
workflows:
  default:
    steps: [first, second, third, fourth]
"#;

/// Puts a git in front of the real one that notes every command it is given.
#[cfg(unix)]
struct GitLog<'p> {
    project: &'p ReuseProject,
    path: String,
}

#[cfg(unix)]
impl<'p> GitLog<'p> {
    fn new(project: &'p ReuseProject) -> Self {
        use std::os::unix::fs::PermissionsExt;

        let path = std::env::var_os("PATH").unwrap();
        let git = std::env::split_paths(&path)
            .map(|folder| folder.join("git"))
            .find(|git| git.is_file())
            .expect("git is installed");
        let folder = project.outside("bin");
        fs::create_dir(&folder).unwrap();
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            project.outside("git.log").display(),
            git.display()
        );
        fs::write(folder.join("git"), script).unwrap();
        fs::set_permissions(folder.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
        let path =
            std::env::join_paths(std::iter::once(folder).chain(std::env::split_paths(&path)))
                .unwrap();
        Self {
            project,
            path: path.into_string().unwrap(),
        }
    }

    fn run(&self) -> (Report, Vec<String>) {
        self.run_with(&[])
    }

    fn run_with(&self, args: &[&str]) -> (Report, Vec<String>) {
        let log = self.project.outside("git.log");
        fs::write(&log, "").unwrap();
        let report = self.project.run_with_env(args, &[("PATH", &self.path)]);
        let commands = fs::read_to_string(log).unwrap();
        (report, commands.lines().map(str::to_string).collect())
    }
}

#[cfg(unix)]
fn scans(git_commands: &[String]) -> usize {
    let lists_files = |command: &&String| command.contains("ls-files -z --others");
    git_commands.iter().filter(lists_files).count()
}

#[cfg(unix)]
fn git_lookups(git_commands: &[String]) -> usize {
    git_commands
        .iter()
        .filter(|command| *command == "--version")
        .count()
}

#[cfg(unix)]
#[test]
fn fully_reused_run_reads_the_project_once() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", FOUR_STEPS);
        let git = GitLog::new(&project);
        assert_eq!(git.run().0.exit_code, Some(0), "{case:?}");

        let (report, commands) = git.run();

        for step in ["first", "second", "third", "fourth"] {
            assert_reused(&report, step, &format!("{case:?}"));
        }
        assert_eq!(scans(&commands), 1, "{case:?}: {commands:#?}");
        assert_eq!(git_lookups(&commands), 1, "{case:?}: {commands:#?}");
    }
}

#[cfg(unix)]
#[test]
fn sequential_run_reads_the_project_once_and_again_after_each_step() {
    for case in ALL_CASES.into_iter().filter(|case| !case.parallel) {
        let project = ReuseProject::new(case, "", FOUR_STEPS);
        let git = GitLog::new(&project);

        let (report, commands) = git.run();

        for step in ["first", "second", "third", "fourth"] {
            assert_ran_because(&report, step, NO_RESULT, &format!("{case:?}"));
        }
        assert_eq!(scans(&commands), 5, "{case:?}: {commands:#?}");
        assert_eq!(git_lookups(&commands), 1, "{case:?}: {commands:#?}");
    }
}

#[cfg(unix)]
#[test]
fn forced_sequential_run_reads_the_project_once_and_again_after_each_step() {
    for case in ALL_CASES.into_iter().filter(|case| !case.parallel) {
        let project = ReuseProject::new(case, "", FOUR_STEPS);
        let git = GitLog::new(&project);

        let (report, commands) = git.run_with(&["--force-all"]);

        assert_eq!(report.exit_code, Some(0), "{case:?}: {}", report.stderr);
        for step in ["first", "second", "third", "fourth"] {
            assert_eq!(report.step(step)["decision"], "passed", "{case:?}: {step}");
        }
        assert_eq!(scans(&commands), 5, "{case:?}: {commands:#?}");
    }
}

const CHANGE_SOURCE: &str = "if [ -f '{outside}change' ]; then cp '{outside}change' src/lib.rs; fi";

/// Steps that change a source file without running, or by running, before build is decided.
const CHANGING_STEPS: [(&str, &str, bool); 9] = [
    (
        "a check command",
        r#"check: {type: execution, command: "CHANGE"}"#,
        false,
    ),
    (
        "a satisfied_when command",
        r#"satisfied_when: [{type: execution, command: "CHANGE"}]"#,
        false,
    ),
    (
        "a custom presence command",
        r#"check: {type: presence, kind: custom, command: "CHANGE"}"#,
        false,
    ),
    (
        "a command whose output is watched",
        r#"check: {type: change, kind: command, target: "CHANGE; printf same"}"#,
        false,
    ),
    (
        "a command in a group",
        r#"check: {type: any, checks: [{type: all, checks: [{type: execution, command: "CHANGE"}]}]}"#,
        false,
    ),
    (
        "a precondition",
        r#"precondition: {type: execution, command: "CHANGE"}
    check: {type: presence, kind: file, target: Cargo.toml}"#,
        false,
    ),
    (
        "a key command",
        r#"result_key: {commands: ["CHANGE"], files: false}"#,
        false,
    ),
    (
        "a requirement's check",
        r#"requires: [helper]
    input_files: [Cargo.toml]"#,
        false,
    ),
    ("another step", "force: true", true),
];

fn project_with_changing_step(case: Case, fields: &str) -> ReuseProject {
    let config = r#"
requirements:
  helper:
    check: {type: command_succeeds, command: "CHANGE"}
steps:
  lint:
    command: "{count:lint}"
    input_files: ["src/**"]
  between:
    command: "CHANGE"
    depends_on: [lint]
    FIELDS
  build:
    command: "{count:build}"
    input_files: ["src/**"]
    depends_on: [between]
workflows:
  default:
    steps: [lint, between, build]
"#
    .replace("FIELDS", fields)
    .replace("CHANGE", CHANGE_SOURCE);
    ReuseProject::new(case, "", &config)
}

#[test]
fn file_changed_between_two_decisions_is_noticed() {
    for (source, fields, runs) in CHANGING_STEPS {
        for case in FOLDER_CASES {
            let context = format!("{source}, {case:?}");
            let project = project_with_changing_step(case, fields);
            assert_eq!(project.run(&[]).exit_code, Some(0), "{context}");
            let unchanged = project.run(&[]);
            assert_reused(&unchanged, "lint", &context);
            assert_reused(&unchanged, "build", &context);

            edit_in(&project.outside(""), "change", "pub fn changed() {}\n");
            let report = project.run(&[]);

            assert_eq!(project.read("src/lib.rs"), "pub fn changed() {}\n");
            assert_reused(&report, "lint", &context);
            assert_eq!(report.step("between")["ran"], runs, "{context}");
            assert_ran_because(&report, "build", CHANGED_SINCE, &context);
            assert_eq!(project.count("build"), 2, "{context}");
        }
    }
}

#[test]
fn file_changed_by_a_step_still_running_is_noticed() {
    for case in ALL_CASES.into_iter().filter(|case| case.parallel) {
        let project = ReuseProject::new(
            case,
            "",
            r#"
steps:
  lint:
    command: "{count:lint}"
    input_files: ["src/**"]
  slow:
    command: "i=0; while [ ! -f '{outside}quick' ]; do sleep 0.05; i=$((i+1)); [ $i -lt 200 ] || exit 3; done; sleep 0.3; if [ -f '{outside}change' ]; then cp '{outside}change' src/lib.rs; fi"
    force: true
    depends_on: [lint]
  quick:
    command: "touch '{outside}quick'"
    force: true
    depends_on: [lint]
  build:
    command: "{count:build}"
    input_files: ["src/**"]
    depends_on: [slow, quick]
workflows:
  default:
    steps: [lint, slow, quick, build]
"#,
        );
        assert_eq!(project.run(&[]).exit_code, Some(0), "{case:?}");
        project.clear_flag("quick");
        edit_in(&project.outside(""), "change", "pub fn changed() {}\n");

        let report = project.run(&[]);

        assert_reused(&report, "lint", &format!("{case:?}"));
        assert_ran_because(&report, "build", CHANGED_SINCE, &format!("{case:?}"));
        assert_eq!(project.count("build"), 2, "{case:?}");
    }
}

#[test]
fn run_lock_of_a_project_without_git_is_not_an_input() {
    for case in ALL_CASES {
        let project = ReuseProject::without_git(
            case,
            "",
            r#"
steps:
  first: {command: "{count:first}", run_lock: true}
  second: {command: "{count:second}", depends_on: [first]}
workflows:
  default:
    steps: [first, second]
"#,
        );
        assert_eq!(project.run(&[]).exit_code, Some(0), "{case:?}");

        let report = project.run(&[]);

        assert_reused(&report, "first", &format!("{case:?}"));
        assert_reused(&report, "second", &format!("{case:?}"));
    }
}
