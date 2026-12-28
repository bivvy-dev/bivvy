//! System tests for steps whose tools or services are missing.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tempfile::TempDir;

use super::helpers::*;

fn project(parallel: bool, tool: &str, fields: &str) -> TempDir {
    setup_project_with_git(&format!(
        r#"
app_name: "Prerequisites"
settings:
  parallel: {parallel}
requirements:
  demo:
    check: {{type: file_exists, path: tools/demo}}
    install_hint: Get demo
  daemon:
    check: {{type: service_reachable, command: "git cat-file -e HEAD:daemon"}}
    install_hint: Start the daemon
steps:
  history:
    title: "Write history"
    command: "git log --oneline --output=history.txt"
    requires: [{tool}]
{fields}
  tag:
    title: "Tag history"
    command: "git tag from-history"
    depends_on: [history]
  version:
    title: "Write version"
    command: "git log --oneline --output=version.txt"
workflows:
  default:
    steps: [history, tag, version]
"#
    ))
}

#[test]
fn missing_prerequisite_blocks_its_dependents_and_exits_6() {
    for parallel in [false, true] {
        for (tool, reason) in [
            (
                "demo",
                "Blocked (demo is missing: bivvy can't install it). Next: Get demo, then run bivvy again",
            ),
            (
                "daemon",
                "Blocked (daemon is not running). Next: Start the daemon, then run bivvy again",
            ),
        ] {
            let temp = project(parallel, tool, "");

            let mut s = spawn_bivvy(&["run"], temp.path());
            let output = read_to_eof(&mut s);

            assert!(output.contains(reason), "{output}");
            assert!(
                output.contains("Blocked (dependency 'history' not satisfied)"),
                "{output}"
            );
            assert!(!output.contains("requirement not met"), "{output}");
            assert_exit_code(&s, 6);
            assert!(!temp.path().join("history.txt").exists());
            assert!(temp.path().join("version.txt").exists());
        }
    }
}

#[test]
fn declining_a_step_does_not_look_for_its_tool() {
    for parallel in [false, true] {
        let temp = project(parallel, "demo", "    confirm: true");

        let mut s = spawn_bivvy(&["run"], temp.path());
        wait_and_answer(&s, "Write history?", KEY_N, "Decline the step");
        let output = read_to_eof(&mut s);

        assert!(output.contains("Skipped"), "{output}");
        assert!(!output.contains("demo is missing"), "{output}");
        assert_exit_code(&s, 0);
        assert!(!temp.path().join("history.txt").exists());
        assert!(temp.path().join("version.txt").exists());
    }
}

#[test]
fn environment_variable_answers_a_yes_no_question() {
    for parallel in [false, true] {
        for (answer, expected_exit, runs) in [
            ("true", 0, true),
            ("y", 0, true),
            ("0", 0, false),
            ("N", 0, false),
            ("s3cret", 2, false),
        ] {
            let temp = project(parallel, "demo", "    confirm: true");
            fs::create_dir(temp.path().join("tools")).unwrap();
            fs::write(temp.path().join("tools/demo"), "").unwrap();

            let mut s = spawn_bivvy_with_env(&["run"], temp.path(), &[("CONFIRM_HISTORY", answer)]);
            let output = read_to_eof(&mut s);

            assert_eq!(temp.path().join("history.txt").exists(), runs, "{output}");
            if expected_exit == 2 {
                assert!(output.contains("CONFIRM_HISTORY"), "{output}");
                assert!(!output.contains("s3cret"), "{output}");
            }
            assert_exit_code(&s, expected_exit);
        }
    }
}

#[test]
fn text_for_a_project_question_is_passed_through() {
    for parallel in [false, true] {
        for answer in ["yes", "verbose"] {
            let temp = setup_project_with_git(&format!(
                r#"
app_name: "ProjectQuestion"
settings:
  parallel: {parallel}
steps:
  tag:
    title: "Tag"
    command: "git tag ${{debug}}"
    prompts:
      - {{key: debug, question: "Debug?", type: confirm}}
workflows:
  default:
    steps: [tag]
"#
            ));

            let mut s = spawn_bivvy_with_env(&["run"], temp.path(), &[("DEBUG", answer)]);
            let output = read_to_eof(&mut s);

            assert_exit_code(&s, 0);
            let tag = temp.path().join(".git/refs/tags").join(answer);
            assert!(tag.exists(), "{output}");
        }
    }
}

#[test]
fn environment_variable_does_not_confirm_clearing_the_history() {
    let temp = project(
        false,
        "demo",
        "    check: {type: presence, target: Cargo.toml, kind: file}",
    );
    run_bivvy_silently(temp.path(), &["run", "--non-interactive"]);

    let mut s = spawn_bivvy_with_env(
        &["history", "--clear"],
        temp.path(),
        &[("CLEAR_HISTORY", "yes")],
    );
    let output = read_to_eof(&mut s);

    assert!(output.contains("Cancelled"), "{output}");
    assert_exit_code(&s, 0);
    let mut s = spawn_bivvy(&["history"], temp.path());
    let output = read_to_eof(&mut s);
    assert!(output.contains("Run History"), "{output}");
}

fn add_program(path: &Path, script: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn step_that_needs_node_of_an_inactive_manager_runs() {
    for parallel in [false, true] {
        for (node, shell_adds_folder) in [
            ("node", false),
            ("node", true),
            ("\\\"$HOME/.volta/bin/node\\\"", false),
        ] {
            let temp = setup_project_with_git(&format!(
                r#"
app_name: "InactiveNode"
settings:
  parallel: {parallel}
steps:
  report:
    title: "Report"
    command: "{node} --version >> report.txt"
    requires: [node]
    force: true
workflows:
  default:
    steps: [report]
"#
            ));
            let home = project_test_home(temp.path());
            add_program(&home.join(".volta/bin/volta"), "exit 0");
            add_program(&home.join(".volta/bin/node"), "echo v20.0.0");
            let shell = home.join("shell");
            let path = if shell_adds_folder {
                "PATH=\"$HOME/.volta/bin:$PATH\"; export PATH\n"
            } else {
                ""
            };
            add_program(&shell, &format!("{path}exec /bin/sh \"$@\""));
            let env = [
                ("PATH", "/usr/bin:/bin"),
                ("VOLTA_HOME", ""),
                ("SHELL", shell.to_str().unwrap()),
            ];

            for args in [&["run", "--non-interactive"][..], &["run"]] {
                let mut s = spawn_bivvy_with_env(args, temp.path(), &env);
                let output = read_to_eof(&mut s);
                assert_exit_code(&s, 0);
                assert!(output.contains("1 run"), "{output}");
            }
            let report = fs::read_to_string(temp.path().join("report.txt"));
            assert_eq!(report.unwrap(), "v20.0.0\nv20.0.0\n");
        }
    }
}

#[test]
fn satisfied_step_does_not_need_its_tool() {
    for parallel in [false, true] {
        let temp = project(
            parallel,
            "demo",
            "    satisfied_when: [{type: presence, target: Cargo.toml, kind: file}]",
        );

        let mut s = spawn_bivvy(&["run"], temp.path());
        let output = read_to_eof(&mut s);

        assert!(output.contains("1 already satisfied"), "{output}");
        assert!(!output.contains("demo is missing"), "{output}");
        assert_exit_code(&s, 0);
        assert!(temp.path().join("version.txt").exists());
    }
}
