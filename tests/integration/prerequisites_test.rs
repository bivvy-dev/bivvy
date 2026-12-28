//! Tests for steps whose tools or services are missing.

use crate::reuse_project::{
    assert_ran, assert_reused, assert_satisfied, one_step, Case, Report, ReuseProject, ALL_CASES,
    FOLDER_CASES,
};

const REQUIREMENTS: &str = r#"
requirements:
  demo:
    check: {type: file_exists, path: "{outside}demo"}
    install_hint: Get demo
  installable:
    check: {type: file_exists, path: "{outside}installable"}
    install_command: get installable
    install_hint: Get installable
  daemon:
    check: {type: service_reachable, command: "test -f '{outside}daemon'"}
    install_hint: Start the daemon
"#;

const DEMO_MISSING: &str =
    "Blocked (demo is missing: bivvy can't install it). Next: Get demo, then run bivvy again";
const DAEMON_STOPPED: &str =
    "Blocked (daemon is not running). Next: Start the daemon, then run bivvy again";
const INSTALLABLE_MISSING: &str = "Blocked (installable is missing: nobody can be asked about installing it). Next: run bivvy in a terminal without --non-interactive. Install hint: Get installable";

fn project_needing(case: Case, tool: &str, fields: &str) -> ReuseProject {
    let step = one_step(
        "build",
        &format!(
            "command: \"{{count:build}}\"\ninput_files: [\"src/**\"]\nrequires: [{tool}]\n{fields}"
        ),
    );
    ReuseProject::new(case, "", &format!("{REQUIREMENTS}{step}"))
}

fn assert_requirement_not_met(report: &Report, reason: &str, case: Case) {
    assert_eq!(report.reason("build"), reason, "{case:?}");
    let build = report.step("build");
    assert_eq!(build["decision"], "blocked", "{case:?}");
    assert_eq!(build["block_reason"], "requirement_not_met", "{case:?}");
    assert_eq!(build["ran"], false, "{case:?}");
}

#[test]
fn missing_tool_in_the_fingerprint_does_not_match_an_earlier_pass() {
    for case in ALL_CASES {
        let project = project_needing(case, "demo", "");
        project.set_flag("demo");
        assert_ran(&project.run(&[]), "build", case);
        assert_reused(&project.run(&[]), "build", case);
        project.clear_flag("demo");

        let report = project.run(&[]);

        assert_requirement_not_met(&report, DEMO_MISSING, case);
        assert_eq!(report.exit_code, Some(6), "{case:?}");
        assert_eq!(project.count("build"), 1, "{case:?}");
    }
}

#[test]
fn satisfied_step_is_skipped_without_its_tool() {
    for case in ALL_CASES {
        for field in ["check: ", "satisfied_when: "] {
            let condition = "{type: presence, target: Cargo.toml, kind: file}";
            let condition = match field {
                "check: " => condition.to_string(),
                _ => format!("[{condition}]"),
            };
            for tool in ["demo", "installable", "daemon"] {
                let project = project_needing(case, tool, &format!("{field}{condition}"));

                assert_satisfied(&project.run(&[]), "build", case);
                assert_eq!(project.count("build"), 0, "{case:?}");
            }
        }
    }
}

#[test]
fn stopped_service_blocks_when_non_interactive() {
    for case in ALL_CASES {
        let project = project_needing(case, "daemon", "");

        let report = project.run(&[]);

        assert_requirement_not_met(&report, DAEMON_STOPPED, case);
        assert_eq!(report.exit_code, Some(6), "{case:?}");
        assert_eq!(project.count("build"), 0, "{case:?}");
    }
}

#[test]
fn missing_tool_with_an_installer_blocks_when_non_interactive() {
    for case in ALL_CASES {
        let project = project_needing(case, "installable", "");

        let report = project.run(&[]);

        assert_requirement_not_met(&report, INSTALLABLE_MISSING, case);
        assert_eq!(report.exit_code, Some(6), "{case:?}");
    }
}

#[test]
fn policy_skip_does_not_prompt_for_execution_only_tools() {
    for case in FOLDER_CASES {
        for tool in ["demo", "daemon"] {
            let project = project_needing(case, tool, "prompt_on_rerun: true");
            project.set_flag(tool);
            assert_ran(&project.run(&[]), "build", case);
            project.edit("src/lib.rs", "pub fn second() {}\n");
            project.clear_flag(tool);

            let report = project.run(&[]);

            assert_eq!(report.exit_code, Some(0), "{case:?}: {}", report.stderr);
            assert_eq!(report.step("build")["decision"], "skipped", "{case:?}");
            assert_eq!(
                report.step("build")["skip_reason"],
                "prompt_policy",
                "{case:?}"
            );
            assert_eq!(project.count("build"), 1, "{case:?}");
        }
    }
}

fn build_docs_and_package(docs: &str) -> String {
    format!(
        r#"{REQUIREMENTS}
steps:
  build:
    command: "{{count:build}}"
    requires: [demo]
  package:
    command: "{{count:package}}"
    depends_on: [build]
  docs:
    command: "{docs}"
workflows:
  default:
    steps: [build, package, docs]
"#
    )
}

#[test]
fn unrelated_steps_still_run() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &build_docs_and_package("{count:docs}"));

        let report = project.run(&[]);

        assert_eq!(report.exit_code, Some(6), "{case:?}");
        assert_requirement_not_met(&report, DEMO_MISSING, case);
        assert_eq!(
            report.step("package")["block_reason"],
            "dependency_unsatisfied",
            "{case:?}"
        );
        assert_eq!(report.step("docs")["decision"], "passed", "{case:?}");
        assert_eq!(project.count("docs"), 1, "{case:?}");
        assert_eq!(project.count("package"), 0, "{case:?}");
    }
}

#[test]
fn failed_command_ranks_above_a_missing_tool() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &build_docs_and_package("git no-such-command"));

        let report = project.run(&[]);

        assert_eq!(report.exit_code, Some(1), "{case:?}");
        assert_requirement_not_met(&report, DEMO_MISSING, case);
        assert_eq!(report.step("docs")["decision"], "failed", "{case:?}");
    }
}
