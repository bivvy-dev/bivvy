//! Tests for how the baselines of change checks are saved, set aside and replaced.

use std::fs;

#[cfg(unix)]
use crate::reuse_project::ForcedRun;
use crate::reuse_project::{
    assert_ran, assert_ran_because, assert_satisfied, install_watching, one_step, ReuseProject,
    ALL_CASES, LOCK, LOCK_CHANGED,
};

const INSTALL: &str = r#"
command: "{count:install}; if [ -f '{outside}wait' ]; then touch '{outside}started'; i=0; while [ -f '{outside}wait' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done; fi; test ! -f '{outside}fail' && mkdir -p node_modules && cp package-lock.json node_modules/installed"
input_files: ["package-lock.json"]
run_lock: false
"#;

fn install_checking(target: &str) -> String {
    let checks = format!(
        "checks:\n  - {{type: presence, target: node_modules/installed, kind: file}}\n  - {{type: change, target: {target}}}"
    );
    one_step("install", &format!("{INSTALL}{checks}"))
}

fn install_then(second_step: &str) -> String {
    format!(
        r#"
steps:
  install:
    command: "{{count:install}}"
    input_files: ["src/**"]
    check: {{type: change, target: package-lock.json}}
  deploy:
    depends_on: [install]
{second_step}
workflows:
  default:
    steps: [install, deploy]
"#
    )
}

#[cfg(unix)]
#[test]
fn interrupted_forced_install_invalidates_prior_local_output_evidence() {
    for case in ALL_CASES {
        for target in [LOCK, "."] {
            let project = ReuseProject::new(case, "", &install_checking(target));
            project.edit(LOCK, "{}");
            assert_ran(&project.run(&[]), "install", case);
            assert_satisfied(&project.run(&[]), "install", case);

            ForcedRun::start(&project, "install").kill();

            let reason = "the last run in this folder was interrupted";
            assert_ran_because(&project.run(&[]), "install", reason, case);
            assert_satisfied(&project.run(&[]), "install", case);
            assert_eq!(project.count("install"), 3, "{case:?} {target}");
        }
    }
}

#[test]
fn failed_forced_install_invalidates_prior_local_output_evidence() {
    for case in ALL_CASES {
        for target in [LOCK, "."] {
            let project = ReuseProject::new(case, "", &install_checking(target));
            project.edit(LOCK, "{}");
            assert_ran(&project.run(&[]), "install", case);

            project.set_flag("fail");
            let failed = project.run(&["--force", "install"]);
            assert_eq!(failed.exit_code, Some(1), "{case:?}");
            project.clear_flag("fail");

            let reason = "failed seconds ago with the same inputs";
            assert_ran_because(&project.run(&[]), "install", reason, case);
            assert_satisfied(&project.run(&[]), "install", case);
        }
    }
}

#[cfg(unix)]
#[test]
fn killed_later_step_leaves_the_baseline_of_an_earlier_one() {
    for case in ALL_CASES {
        let config = install_then(
            r#"    command: "touch '{outside}started'; i=0; while [ -f '{outside}wait' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done"
    run_lock: false"#,
        );
        let project = ReuseProject::new(case, "", &config);
        project.edit(LOCK, "{}");

        ForcedRun::start(&project, "deploy").kill();
        assert_eq!(project.count("install"), 1, "{case:?}");
        assert_satisfied(&project.run(&["--only", "install"]), "install", case);
        project.edit(LOCK, "{\"name\": \"demo\"}");

        let report = project.run(&["--only", "install"]);
        assert_ran_because(&report, "install", LOCK_CHANGED, case);
    }
}

#[test]
fn run_that_ends_with_an_error_leaves_the_baseline_of_an_earlier_step() {
    for case in ALL_CASES {
        let config = install_then(
            r#"    command: "git --version"
    prompts:
      - {key: target, question: "Where?", type: input}"#,
        );
        let project = ReuseProject::new(case, "", &config);
        project.edit(LOCK, "{}");

        let (exit_code, printed) = project.bivvy(&["run", "--non-interactive"]);
        assert_eq!(exit_code, Some(1), "{case:?}: {printed}");
        assert_eq!(project.count("install"), 1, "{case:?}");
        assert_satisfied(&project.run(&["--only", "install"]), "install", case);
        project.edit(LOCK, "{\"name\": \"demo\"}");

        let report = project.run(&["--only", "install"]);
        assert_ran_because(&report, "install", LOCK_CHANGED, case);
    }
}

#[test]
fn step_whose_start_cannot_be_saved_keeps_its_baseline() {
    for case in ALL_CASES {
        let config = install_watching("target: package-lock.json");
        let project = ReuseProject::new(case, "", &config);
        project.edit(LOCK, "{}");
        assert_ran(&project.run(&[]), "install", case);
        let results = project.state_file("step-results.json");
        let saved = fs::read(&results).unwrap();
        fs::remove_file(&results).unwrap();
        fs::create_dir(&results).unwrap();

        let refused = project.run(&["--force", "install"]);
        assert_eq!(refused.exit_code, Some(1), "{case:?}");
        assert_eq!(project.count("install"), 1, "{case:?}");

        fs::remove_dir(&results).unwrap();
        fs::write(&results, saved).unwrap();
        project.edit(LOCK, "{\"name\": \"demo\"}");
        assert_ran_because(&project.run(&[]), "install", LOCK_CHANGED, case);
    }
}

#[test]
fn step_blocked_by_its_precondition_keeps_its_baseline() {
    for case in ALL_CASES {
        let config = install_watching("target: package-lock.json").replace(
            "    check:",
            "    precondition: {type: presence, target: '{outside}ready', kind: file}\n    check:",
        );
        let project = ReuseProject::new(case, "", &config);
        project.edit(LOCK, "{}");
        project.set_flag("ready");
        assert_ran(&project.run(&[]), "install", case);

        project.clear_flag("ready");
        let blocked = project.run(&["--force", "install"]);
        assert_eq!(blocked.exit_code, Some(6), "{case:?}");

        project.set_flag("ready");
        project.edit(LOCK, "{\"name\": \"demo\"}");
        assert_ran_because(&project.run(&[]), "install", LOCK_CHANGED, case);
        assert_eq!(project.count("install"), 2, "{case:?}");
    }
}

#[test]
fn steps_that_run_at_the_same_time_keep_their_own_baselines() {
    for case in ALL_CASES.into_iter().filter(|case| case.parallel) {
        let step = |name: &str, own: &str, other: &str| {
            format!(
                r#"
  {name}:
    command: "{{count:{name}}}; touch '{{outside}}{own}'; i=0; while [ ! -f '{{outside}}{other}' ]; do sleep 0.05; i=$((i+1)); [ $i -lt 200 ] || exit 3; done; test ! -f '{{outside}}{name}-fail'"
    input_files: ["src/**"]
    check: {{type: change, target: {own}.lock}}"#
            )
        };
        let steps = step("first", "a", "b") + &step("second", "b", "a");
        let config = format!("steps:{steps}\nworkflows:\n  default:\n    steps: [first, second]\n");
        let project = ReuseProject::new(case, "", &config);
        project.edit("a.lock", "one");
        project.edit("b.lock", "one");
        assert_eq!(project.run(&[]).exit_code, Some(0), "{case:?}");
        let unchanged = project.run(&[]);
        assert_satisfied(&unchanged, "first", case);
        assert_satisfied(&unchanged, "second", case);

        project.clear_flag("a");
        project.clear_flag("b");
        project.set_flag("second-fail");
        assert_eq!(project.run(&["--force-all"]).exit_code, Some(1), "{case:?}");
        project.clear_flag("second-fail");

        let report = project.run(&[]);
        assert_satisfied(&report, "first", case);
        let reason = "failed seconds ago with the same inputs";
        assert_ran_because(&report, "second", reason, case);
        project.edit("a.lock", "two");
        assert_ran(&project.run(&[]), "first", case);
        assert_eq!(project.count("first"), 3, "{case:?}");
        assert_eq!(project.count("second"), 3, "{case:?}");
    }
}

#[test]
fn retried_step_puts_back_the_baseline_of_another_workflow() {
    for case in ALL_CASES {
        let config = one_step(
            "install",
            r#"
command: "{count:install}; if [ -f '{outside}once' ]; then rm '{outside}once'; exit 1; fi"
input_files: ["src/**"]
retry: 1
check: {type: change, target: package-lock.json, scope: workflow}
"#,
        ) + "  other:\n    steps: [install]\n";
        let project = ReuseProject::new(case, "", &config);
        project.edit(LOCK, "{}");
        let other = ["--workflow", "other"];
        assert_ran(&project.run(&[]), "install", case);
        let forced = ["--workflow", "other", "--force", "install"];
        assert_ran(&project.run(&forced), "install", case);

        project.set_flag("once");
        assert_ran(&project.run(&["--force", "install"]), "install", case);
        assert_eq!(project.count("install"), 4, "{case:?}");

        assert_satisfied(&project.run(&other), "install", case);
        assert_satisfied(&project.run(&[]), "install", case);
    }
}

#[test]
fn step_does_not_run_when_its_old_baselines_cannot_be_removed() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &install_checking(LOCK));
        project.edit(LOCK, "{}");
        assert_ran(&project.run(&[]), "install", case);
        let lock = project.state_file("snapshots").join(".lock");
        fs::remove_file(&lock).unwrap();
        fs::create_dir(&lock).unwrap();

        let report = project.run(&["--force", "install"]);

        assert_eq!(report.exit_code, Some(1), "{case:?}");
        assert_eq!(report.step("install")["decision"], "failed", "{case:?}");
        let reason = report.reason("install");
        assert!(
            reason.starts_with("Could not remove what the last run of step 'install' watched: "),
            "{case:?}: {reason}"
        );
        assert_eq!(project.count("install"), 1, "{case:?}");
    }
}

#[test]
fn baselines_that_do_not_describe_the_last_run_survive_a_failed_one() {
    for case in ALL_CASES {
        for baseline in ["baseline: first_run", "baseline_snapshot: before"] {
            let config = install_watching(&format!("target: package-lock.json, {baseline}"));
            let project = ReuseProject::new(case, "", &config);
            project.edit(LOCK, "{}");
            let (exit_code, printed) = project.bivvy(&["snapshot", "before"]);
            assert_eq!(exit_code, Some(0), "{printed}");
            assert_eq!(project.run(&[]).exit_code, Some(0), "{case:?}");
            assert_satisfied(&project.run(&[]), "install", case);

            project.set_flag("fail");
            let failed = project.run(&["--force", "install"]);
            assert_eq!(failed.exit_code, Some(1), "{case:?} {baseline}");

            assert_satisfied(&project.run(&[]), "install", case);
        }
    }
}

#[test]
fn run_in_one_workflow_removes_the_baseline_of_another_only_until_it_passes() {
    for case in ALL_CASES {
        let config = install_watching("target: package-lock.json, scope: workflow")
            + "  other:\n    steps: [install]\n";
        let project = ReuseProject::new(case, "", &config);
        project.edit(LOCK, "{}");
        let other = ["--workflow", "other"];
        assert_ran(&project.run(&[]), "install", case);
        assert_ran(
            &project.run(&["--workflow", "other", "--force", "install"]),
            "install",
            case,
        );
        assert_satisfied(&project.run(&[]), "install", case);
        assert_satisfied(&project.run(&other), "install", case);

        project.set_flag("fail");
        let failed = project.run(&["--force", "install"]);
        assert_eq!(failed.exit_code, Some(1), "{case:?}");
        project.clear_flag("fail");

        let reason = "failed seconds ago with the same inputs";
        assert_ran_because(&project.run(&other), "install", reason, case);
    }
}

#[test]
fn switching_branches_and_back_reinstalls() {
    for case in ALL_CASES {
        for target in [LOCK, "."] {
            let project = ReuseProject::new(case, "", &install_checking(target));
            project.edit(LOCK, "main");
            project.git(&["add", LOCK]);
            project.git(&["commit", "-m", "Add lock file"]);
            assert_ran(&project.run(&[]), "install", case);

            project.git(&["checkout", "-b", "upgrade"]);
            project.edit(LOCK, "upgrade");
            project.git(&["commit", "-am", "Upgrade"]);
            assert_ran(&project.run(&[]), "install", case);

            project.git(&["checkout", "main"]);
            assert_ran(&project.run(&[]), "install", case);
            assert_eq!(project.read("node_modules/installed"), "main", "{case:?}");
            assert_satisfied(&project.run(&[]), "install", case);
            assert_eq!(project.count("install"), 3, "{case:?} {target}");
        }
    }
}

#[test]
fn workflow_runs_again_after_another_one_installed_something_else() {
    for case in ALL_CASES {
        let config = install_watching("target: package-lock.json, scope: workflow")
            + "  other:\n    steps: [install]\n";
        let project = ReuseProject::new(case, "", &config);
        project.edit(LOCK, "one");
        assert_ran(&project.run(&[]), "install", case);

        project.edit(LOCK, "two");
        let forced = ["--workflow", "other", "--force", "install"];
        assert_ran(&project.run(&forced), "install", case);

        project.edit(LOCK, "one");
        assert_ran_because(&project.run(&[]), "install", LOCK_CHANGED, case);
        assert_satisfied(&project.run(&[]), "install", case);
    }
}

#[test]
fn change_after_a_failed_run_is_noticed_although_older_results_match() {
    for case in ALL_CASES {
        let config = install_watching("target: package-lock.json");
        let project = ReuseProject::new(case, "", &config);
        let source = project.read("src/lib.rs");
        project.edit(LOCK, "one");
        assert_ran(&project.run(&[]), "install", case);

        project.edit("src/lib.rs", "broken");
        project.set_flag("fail");
        assert_eq!(project.run(&["--force", "install"]).exit_code, Some(1));
        project.clear_flag("fail");
        project.edit("src/lib.rs", &source);
        project.edit(LOCK, "two");

        assert_ran_because(&project.run(&[]), "install", LOCK_CHANGED, case);
        assert_satisfied(&project.run(&[]), "install", case);
    }
}

#[cfg(unix)]
#[test]
fn unreadable_baseline_of_another_step_does_not_stop_this_one() {
    use std::os::unix::fs::PermissionsExt;

    for case in ALL_CASES {
        let config = install_watching("target: package-lock.json");
        let project = ReuseProject::new(case, "", &config);
        project.edit(LOCK, "{}");
        assert_ran(&project.run(&[]), "install", case);
        let snapshots = project.state_file("snapshots");
        for name in ["other_0a1b2c3d.yml", "install_tools_0a1b2c3d.yml"] {
            let file = snapshots.join(name);
            fs::write(&file, "step: other").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        }

        assert_ran(&project.run(&["--force", "install"]), "install", case);
        assert_satisfied(&project.run(&[]), "install", case);
    }
}

fn logged_events(project: &ReuseProject) -> String {
    fs::read_dir(project.home.join(".bivvy/logs"))
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect()
}

#[test]
fn first_run_baseline_that_stays_is_not_reported_as_updated() {
    for case in ALL_CASES {
        for (baseline, is_updated) in [("first_run", false), ("each_run", true)] {
            let config = install_then("    command: \"git --version\"\n    force: true").replace(
                "target: package-lock.json",
                &format!("target: package-lock.json, baseline: {baseline}"),
            );
            let project = ReuseProject::new(case, "", &config);
            project.edit(LOCK, "one");
            assert_ran(&project.run(&[]), "install", case);
            project.edit(LOCK, "two");
            assert_ran_because(&project.run(&[]), "install", LOCK_CHANGED, case);

            let events = logged_events(&project);
            assert!(events.contains("\"baseline_established\""), "{events}");
            assert_eq!(
                events.contains("\"baseline_updated\""),
                is_updated,
                "{case:?} {baseline}: {events}"
            );
        }
    }
}

fn install_with_a_target_per_environment(scope: &str) -> String {
    let check = |target: &str| format!("{{type: change, target: {target}, scope: {scope}}}");
    let fields = format!(
        "command: \"{{count:install}}\"\ninput_files: [\"src/**\"]\ncheck: {}\nenvironments: {{ci: {{check: {}}}}}",
        check("f.lock"),
        check("g.lock")
    );
    one_step("install", &fields) + "  other:\n    steps: [install]\n"
}

const DEVELOPMENT: [&str; 2] = ["--env", "development"];
const CI_BY_SCOPE: [(&str, &[&str]); 2] = [
    ("project", &["--env", "ci"]),
    ("workflow", &["--env", "ci", "--workflow", "other"]),
];

#[test]
fn environments_that_watch_different_files_settle() {
    for case in ALL_CASES {
        for (scope, ci) in CI_BY_SCOPE {
            let config = install_with_a_target_per_environment(scope);
            let project = ReuseProject::new(case, "", &config);
            project.edit("f.lock", "one");
            project.edit("g.lock", "one");
            assert_ran(&project.run(&DEVELOPMENT), "install", case);
            let forced = [ci, &["--force", "install"]].concat();
            assert_ran(&project.run(&forced), "install", case);

            for args in [&DEVELOPMENT[..], ci, &DEVELOPMENT, ci] {
                let report = project.run(args);
                assert_eq!(report.exit_code, Some(0), "{case:?}: {}", report.stderr);
                assert_eq!(
                    report.step("install")["ran"],
                    false,
                    "{case:?} {scope} {args:?}: {}",
                    report.reason("install")
                );
            }
            assert_eq!(project.count("install"), 2, "{case:?} {scope}");
        }
    }
}

#[test]
fn file_only_one_environment_watches_is_noticed_after_the_other_one_ran() {
    for case in ALL_CASES {
        for (scope, ci) in CI_BY_SCOPE {
            let config = install_with_a_target_per_environment(scope);
            let project = ReuseProject::new(case, "", &config);
            project.edit("f.lock", "one");
            project.edit("g.lock", "one");
            assert_ran(&project.run(&DEVELOPMENT), "install", case);
            let forced = [ci, &["--force", "install"]].concat();
            assert_ran(&project.run(&forced), "install", case);

            project.edit("f.lock", "two");
            assert_ran(&project.run(&DEVELOPMENT), "install", case);
            project.edit("g.lock", "two");
            assert_eq!(project.run(&DEVELOPMENT).step("install")["ran"], false);

            let reason = "check failed: \u{25B3} g.lock changed - step will run";
            assert_ran_because(&project.run(ci), "install", reason, case);
            assert_satisfied(&project.run(ci), "install", case);
        }
    }
}

#[test]
fn first_run_baseline_is_not_stuck_on_a_missing_file() {
    for case in ALL_CASES {
        let config =
            install_watching("target: package-lock.json, baseline: first_run, size_limit: 5");
        let project = ReuseProject::new(case, "", &config);
        project.edit(LOCK, "too large");
        assert_ran(&project.run(&[]), "install", case);
        fs::remove_file(project.root.join(LOCK)).unwrap();
        assert_ran(&project.run(&[]), "install", case);

        project.edit(LOCK, "{}");
        assert_eq!(project.run(&["--force", "install"]).exit_code, Some(0));

        assert_satisfied(&project.run(&[]), "install", case);
        assert_satisfied(&project.run(&[]), "install", case);
    }
}
