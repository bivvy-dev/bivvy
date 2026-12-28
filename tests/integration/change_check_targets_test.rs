//! Tests for the targets of change checks: what counts as a change.

use std::fs;

use crate::reuse_project::{
    assert_ran, assert_ran_because, assert_reused, assert_satisfied, install_watching, one_step,
    Case, ReuseProject, ALL_CASES, LOCK, LOCK_CHANGED, NO_RESULT,
};

#[test]
fn deleting_a_watched_file_reruns() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &install_watching("target: package-lock.json"));
        project.edit(LOCK, "{}");
        assert_ran(&project.run(&[]), "install", case);
        assert_satisfied(&project.run(&[]), "install", case);

        fs::remove_file(project.root.join(LOCK)).unwrap();

        assert_ran_because(&project.run(&[]), "install", LOCK_CHANGED, case);
        assert_satisfied(&project.run(&[]), "install", case);
        assert_eq!(project.count("install"), 2, "{case:?}");
    }
}

#[test]
fn watched_file_that_never_existed_leaves_history_usable() {
    for case in ALL_CASES {
        for target in [LOCK, "\"*.lock\""] {
            let config = install_watching(&format!("target: {target}"));
            let project = ReuseProject::new(case, "", &config);

            assert_ran_because(&project.run(&[]), "install", NO_RESULT, case);
            assert_reused(&project.run(&[]), "install", case);
            assert_eq!(project.count("install"), 1, "{case:?} {target}");
        }
    }
}

#[test]
fn watched_folder_has_no_verdict_and_leaves_history_usable() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &install_watching("target: docs"));
        assert_ran(&project.run(&[]), "install", case);

        project.edit("docs/guide.md", "# Second\n");

        assert_reused(&project.run(&[]), "install", case);
    }
}

#[test]
fn wildcard_file_target_detects_a_change() {
    for case in ALL_CASES {
        for target in ["docs/*.md", "docs/guid?.md", "docs/**"] {
            let config = install_watching(&format!("target: \"{target}\""));
            let project = ReuseProject::new(case, "", &config);
            assert_ran(&project.run(&[]), "install", case);
            assert_satisfied(&project.run(&[]), "install", case);

            project.edit("docs/guide.md", "# Second\n");

            let reason = format!("check failed: \u{25B3} {target} changed - step will run");
            assert_ran_because(&project.run(&[]), "install", &reason, case);
            assert_satisfied(&project.run(&[]), "install", case);
            assert_eq!(project.count("install"), 2, "{case:?} {target}");
        }
    }
}

#[test]
fn wildcard_file_target_works_with_snapshots_and_baseline_git() {
    for case in ALL_CASES {
        for baseline in ["baseline_snapshot: before", "baseline_git: HEAD"] {
            let config = install_watching(&format!("target: \"docs/*.md\", {baseline}"));
            let project = ReuseProject::new(case, "", &config);
            let (exit_code, printed) = project.bivvy(&["snapshot", "before"]);
            assert_eq!(exit_code, Some(0), "{printed}");

            assert_satisfied(&project.run(&[]), "install", case);
            assert_eq!(project.count("install"), 0, "{case:?} {baseline}");

            project.edit("docs/guide.md", "# Second\n");
            let reason = "check failed: \u{25B3} docs/*.md changed - step will run";
            assert_ran_because(&project.run(&[]), "install", reason, case);

            fs::remove_file(project.root.join("docs/guide.md")).unwrap();
            assert_ran_because(&project.run(&[]), "install", reason, case);
        }
    }
}

#[cfg(unix)]
#[test]
fn file_with_a_wildcard_in_its_name_is_watched_alone() {
    for case in ALL_CASES {
        let config = install_watching("target: \"docs/a*.md\"");
        let project = ReuseProject::new(case, "", &config);
        project.edit("docs/a*.md", "one");
        project.edit("docs/ab.md", "one");
        assert_ran(&project.run(&[]), "install", case);

        project.edit("docs/ab.md", "two");
        assert_satisfied(&project.run(&[]), "install", case);

        project.edit("docs/a*.md", "two");
        assert_ran(&project.run(&[]), "install", case);
    }
}

#[cfg(unix)]
#[test]
fn unreadable_watched_file_runs() {
    use std::os::unix::fs::PermissionsExt;

    for case in ALL_CASES {
        for target in [LOCK, "\"package-*.json\""] {
            let config = install_watching(&format!("target: {target}"));
            let project = ReuseProject::new(case, "", &config);
            let lock = project.root.join(LOCK);
            project.edit(LOCK, "{}");
            assert_ran(&project.run(&[]), "install", case);
            assert_satisfied(&project.run(&[]), "install", case);

            fs::set_permissions(&lock, fs::Permissions::from_mode(0o000)).unwrap();

            let reason = format!("{} could not be read", target.trim_matches('"'));
            for expected_runs in [2, 3] {
                assert_ran_because(&project.run(&[]), "install", &reason, case);
                assert_eq!(project.count("install"), expected_runs, "{case:?}");
            }

            fs::set_permissions(&lock, fs::Permissions::from_mode(0o644)).unwrap();
            assert_ran(&project.run(&[]), "install", case);
            assert_satisfied(&project.run(&[]), "install", case);
        }
    }
}

#[test]
fn watched_file_over_its_size_limit_runs() {
    for case in ALL_CASES {
        let config = install_watching("target: package-lock.json, size_limit: 5");
        let project = ReuseProject::new(case, "", &config);
        project.edit(LOCK, "{}");
        assert_ran(&project.run(&[]), "install", case);
        assert_satisfied(&project.run(&[]), "install", case);

        project.edit(LOCK, "{\"name\": \"demo\"}");

        for expected_runs in [2, 3] {
            let report = project.run(&[]);
            assert_ran(&report, "install", case);
            assert!(
                report
                    .reason("install")
                    .starts_with("Change target 'package-lock.json' exceeds size limit"),
                "{case:?}: {}",
                report.reason("install")
            );
            assert_eq!(project.count("install"), expected_runs, "{case:?}");
        }
    }
}

#[test]
fn watched_command_that_fails_runs() {
    for case in ALL_CASES {
        let config = install_watching("target: \"cat '{outside}version'\", kind: command");
        let project = ReuseProject::new(case, "", &config);
        fs::write(project.outside("version"), "1.0").unwrap();
        assert_ran(&project.run(&[]), "install", case);
        assert_satisfied(&project.run(&[]), "install", case);

        project.clear_flag("version");

        for expected_runs in [2, 3] {
            let report = project.run(&[]);
            assert_ran(&report, "install", case);
            let reason = report.reason("install");
            assert!(
                reason.starts_with("Error hashing cat '"),
                "{case:?}: {reason}"
            );
            assert_eq!(project.count("install"), expected_runs, "{case:?}");
        }
    }
}

fn assert_reruns_when_it_returns(
    case: Case,
    check: &str,
    lose: impl Fn(&ReuseProject),
    restore: impl Fn(&ReuseProject, &str),
    is_missing: bool,
) {
    for content in ["{}", "[]"] {
        let context = format!("{check} {content}");
        let project = ReuseProject::new(case, "", &install_watching(check));
        restore(&project, "{}");
        assert_ran(&project.run(&[]), "install", case);
        assert_satisfied(&project.run(&[]), "install", case);

        lose(&project);
        assert_ran(&project.run(&[]), "install", case);
        if is_missing {
            assert_satisfied(&project.run(&[]), "install", case);
        } else {
            assert_ran(&project.run(&[]), "install", case);
        }

        let runs = project.count("install");
        restore(&project, content);
        let returned = project.run(&[]);
        assert_ran(&returned, "install", case);
        let reason = returned.reason("install");
        assert!(
            reason.contains(" changed - step will run"),
            "{context}: {reason}"
        );
        assert_satisfied(&project.run(&[]), "install", case);
        assert_eq!(project.count("install"), runs + 1, "{context}");
    }
}

fn write_lock(project: &ReuseProject, content: &str) {
    project.edit(LOCK, content);
}

fn delete_lock(project: &ReuseProject) {
    fs::remove_file(project.root.join(LOCK)).unwrap();
}

#[test]
fn deleted_file_that_returns_reruns() {
    for case in ALL_CASES {
        for check in ["target: package-lock.json", "target: \"package-*.json\""] {
            assert_reruns_when_it_returns(case, check, delete_lock, write_lock, true);
        }
    }
}

#[test]
fn file_replaced_by_a_folder_counts_as_changed_and_reruns_when_it_returns() {
    for case in ALL_CASES {
        assert_reruns_when_it_returns(
            case,
            "target: package-lock.json",
            |project| {
                delete_lock(project);
                fs::create_dir(project.root.join(LOCK)).unwrap();
            },
            |project, content| {
                let lock = project.root.join(LOCK);
                if lock.is_dir() {
                    fs::remove_dir(&lock).unwrap();
                }
                write_lock(project, content);
            },
            true,
        );
    }
}

#[test]
fn file_that_returns_below_its_size_limit_reruns() {
    for case in ALL_CASES {
        assert_reruns_when_it_returns(
            case,
            "target: package-lock.json, size_limit: 5",
            |project| write_lock(project, "{\"name\": \"demo\"}"),
            write_lock,
            false,
        );
    }
}

#[cfg(unix)]
#[test]
fn file_that_can_be_read_again_reruns() {
    use std::os::unix::fs::PermissionsExt;

    let set_mode = |project: &ReuseProject, mode: u32| {
        let lock = project.root.join(LOCK);
        fs::set_permissions(lock, fs::Permissions::from_mode(mode)).unwrap();
    };
    for case in ALL_CASES {
        assert_reruns_when_it_returns(
            case,
            "target: package-lock.json",
            |project| set_mode(project, 0o000),
            |project, content| {
                if project.root.join(LOCK).exists() {
                    set_mode(project, 0o644);
                }
                write_lock(project, content);
            },
            false,
        );
    }
}

#[test]
fn command_that_works_again_reruns() {
    for case in ALL_CASES {
        assert_reruns_when_it_returns(
            case,
            "target: \"cat '{outside}version'\", kind: command",
            |project| project.clear_flag("version"),
            |project, content| fs::write(project.outside("version"), content).unwrap(),
            false,
        );
    }
}

#[test]
fn watched_command_with_a_template_input_runs_only_after_a_change() {
    for case in ALL_CASES {
        let config = one_step("install", "template: demo\ninputs: {watched: watched.txt}");
        let project = ReuseProject::new(case, "", &config);
        let command = format!(
            "printf 'run\\n' >> '{}'",
            project.outside("install.count").display()
        );
        project.edit(
            ".bivvy/templates/steps/demo.yml",
            &format!(
                r#"
name: demo
description: Demo
category: project
inputs:
  watched: {{description: Watched file, type: string, required: true}}
step:
  command: "{command}"
  input_files: ["src/**"]
  check: {{type: change, kind: command, target: "cat ${{watched}}"}}
"#
            ),
        );
        project.edit("watched.txt", "one");
        assert_ran(&project.run(&[]), "install", case);
        assert_satisfied(&project.run(&[]), "install", case);

        project.edit("watched.txt", "two");

        let reason = "check failed: \u{25B3} cat ${watched} changed - step will run";
        assert_ran_because(&project.run(&[]), "install", reason, case);
        assert_satisfied(&project.run(&[]), "install", case);
        assert_eq!(project.count("install"), 2, "{case:?}");
    }
}
