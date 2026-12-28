//! Tests for what a block says and the command it suggests.

use std::fs;

use crate::reuse_project::{
    assert_ran, ReuseProject, ALL_CASES, CHANGED_SINCE, FOLDER_CASES, NO_RESULT,
};

use super::{
    assert_blocked, blocked_in_the_run, follow, follow_in, no_valid_pass,
    project_with_a_step_between, BOTH, COUNTED_LINT, FORCE_LINT, STEP_LINT, TEST_NEEDS_LINT,
};

#[test]
fn text_output_says_how_to_run_the_required_step() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", TEST_NEEDS_LINT);

        let (exit_code, output) =
            project.bivvy(&["run", "--non-interactive", "--workflow", "release"]);

        assert_eq!(exit_code, Some(6), "{case:?}");
        let reason = no_valid_pass("lint", NO_RESULT, STEP_LINT);
        assert!(output.contains(&reason), "{case:?}: {output}");
    }
}

const LINT_WITH_PROMPT_POLICY: &str = r#"
steps:
  lint:
    command: "{count:lint}"
    input_files: ["src/**"]
    prompt_on_rerun: true
  test:
    command: "{count:test}"
    requires_passed: [lint]
workflows:
  default:
    steps: [lint, test]
"#;

const POLICY_SKIPPED: &str = "Blocked (required step 'lint' was not run because prompt_on_rerun is set and nobody can be asked; run them together with: bivvy run --only lint,test --force lint)";

#[test]
fn policy_skip_cannot_count_as_a_pass() {
    for case in FOLDER_CASES {
        let project = ReuseProject::new(case, "", LINT_WITH_PROMPT_POLICY);
        assert_ran(&project.run(&[]), "test", case);
        project.edit("src/lib.rs", "pub fn second() {}\n");

        let skipped = project.run(&[]);
        assert_eq!(skipped.step("lint")["skip_reason"], "prompt_policy");
        assert_blocked(&skipped, "test", POLICY_SKIPPED, case);

        let forced = follow(&project, &skipped, "test");
        assert_ran(&forced, "lint", case);
        assert_ran(&forced, "test", case);
        assert_eq!(project.count("lint"), 2, "{case:?}");
        assert_eq!(project.count("test"), 2, "{case:?}");
    }
}

#[test]
fn policy_skip_with_stale_fingerprint_never_satisfies_requirement() {
    for case in FOLDER_CASES {
        let project = ReuseProject::new(case, "", LINT_WITH_PROMPT_POLICY);
        assert_ran(&project.run(&[]), "test", case);
        project.edit("src/lib.rs", "pub fn second() {}\n");
        for _ in 0..2 {
            assert_blocked(
                &project.run(&["--force-all", "--only", "test"]),
                "test",
                &no_valid_pass("lint", CHANGED_SINCE, FORCE_LINT),
                case,
            );
            assert_blocked(&project.run(&[]), "test", POLICY_SKIPPED, case);
        }
        assert_eq!(project.count("test"), 1, "{case:?}");

        project.edit("src/lib.rs", "pub fn first() {}\n");
        assert_ran(
            &project.run(&["--only", "test", "--force", "test"]),
            "test",
            case,
        );
        assert_eq!(project.count("lint"), 1, "{case:?}");

        project.edit("src/lib.rs", "pub fn second() {}\n");
        let blocked = project.run(&["--only", "test"]);
        assert_ran(&follow(&project, &blocked, "test"), "lint", case);
        assert_ran(&project.run(&["--only", "test"]), "test", case);
    }
}

#[test]
fn several_required_steps_are_each_explained() {
    for case in ALL_CASES {
        let project = ReuseProject::new(
            case,
            "",
            &TEST_NEEDS_LINT.replace(
                "  test:\n",
                "  audit:\n    command: \"git status\"\n    input_files: [\"src/**\"]\n  test:\n",
            )
            .replace("requires_passed: [lint]", "requires_passed: [lint, audit]"),
        );
        assert_ran(&project.run(&["--step", "lint"]), "lint", case);
        let audit = no_valid_pass("audit", NO_RESULT, "bivvy run --step audit");
        assert_blocked(&project.run(&["--only", "test"]), "test", &audit, case);

        project.edit("src/lib.rs", "pub fn second() {}\n");
        let blocked = project.run(&["--only", "test"]);
        assert_blocked(
            &blocked,
            "test",
            "Blocked (required step 'lint' has no valid pass: inputs changed since the last run in this folder. Required step 'audit' has no valid pass: no recorded result for the current inputs; run them with: bivvy run --step lint,audit)",
            case,
        );
        follow(&project, &blocked, "test");
        assert_ran(&project.run(&["--only", "test"]), "test", case);
    }
}

fn lint_that_asks(default: &str) -> String {
    TEST_NEEDS_LINT.replacen(
        "command: \"{count:lint}\"",
        &format!(
            "command: \"{{count:lint}}; git status --short -- '${{folder}}'\"\n    prompts:\n      - {{key: folder, question: \"Which folder\", type: input{default}}}"
        ),
        1,
    )
}

#[test]
fn required_step_that_asks_a_question_counts_with_its_default_answer() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &lint_that_asks(", default: src"));
        assert_ran(&project.run(&["--only", "lint"]), "lint", case);

        assert_ran(&project.run(&["--only", "test"]), "test", case);
        assert_eq!(project.count("lint"), 1, "{case:?}");
    }
}

#[test]
fn required_step_that_asks_without_a_default_has_to_be_in_the_run() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &lint_that_asks(""));

        for (args, command) in [
            (["--only", "test"], "bivvy run --only lint,test"),
            (["--workflow", "release"], "bivvy run --step lint,test"),
        ] {
            assert_blocked(
                &project.run(&args),
                "test",
                &format!("Blocked (required step 'lint' asks for 'folder', which has no default answer; run them together and answer with: {command})"),
                case,
            );
        }
    }
}

#[test]
fn suggested_command_repeats_the_workflow_and_the_environment() {
    let config = TEST_NEEDS_LINT
        .replacen(
            "input_files:",
            "environments: {ci: {command: \"{count:lint}; git --version\"}}\n    input_files:",
            1,
        )
        .replace(
            "  release:\n",
            "  checks:\n    steps: [test, lint]\n    env: {PROFILE: strict}\n  release:\n",
        );
    let runs: [(&[&str], &str); 3] = [
        (
            &["--workflow", "checks", "--only", "test"],
            "bivvy run --workflow checks --only lint",
        ),
        (
            &["--env", "ci", "--only", "test"],
            "bivvy run --env ci --only lint",
        ),
        (
            &["--workflow", "checks", "--env", "ci", "--only", "test"],
            "bivvy run --workflow checks --env ci --only lint",
        ),
    ];
    for case in ALL_CASES {
        for (args, command) in runs {
            let project = ReuseProject::new(case, "", &config);
            assert_ran(&project.run(&["--only", "lint"]), "lint", case);

            let blocked = project.run(args);
            assert_blocked(
                &blocked,
                "test",
                &no_valid_pass("lint", CHANGED_SINCE, command),
                case,
            );
            assert_ran(&follow(&project, &blocked, "test"), "lint", case);
            assert_ran(&project.run(args), "test", case);
        }
    }
}

#[test]
fn both_steps_are_suggested_when_the_workflow_changes_what_a_pass_belongs_to() {
    let with_workflow_env =
        TEST_NEEDS_LINT.replace("  release:\n", "  release:\n    env: {PROFILE: strict}\n");
    let workflow_in_key = "  state:\n    mode: {mode}\n    key: {workflow: true}";
    for case in ALL_CASES {
        for (settings, config) in [
            ("", with_workflow_env.as_str()),
            (workflow_in_key, TEST_NEEDS_LINT),
        ] {
            let project = ReuseProject::new(case, settings, config);

            let blocked = project.run(&["--workflow", "release"]);

            assert_blocked(
                &blocked,
                "test",
                &format!("Blocked (required step 'lint' has no valid pass: {NO_RESULT}; run them together with: bivvy run --step lint,test)"),
                case,
            );
            assert_ran(&follow(&project, &blocked, "test"), "test", case);
        }
    }
}

#[test]
fn required_step_of_another_environment_blocks_and_names_where_it_runs() {
    let config = TEST_NEEDS_LINT.replacen(
        "input_files:",
        "only_environments: [dev, staging]\n    input_files:",
        1,
    );
    let runs: [(&[&str], &str); 2] = [
        (&["--env", "ci"], "bivvy run --env dev --only lint"),
        (
            &["--env", "ci", "--workflow", "release"],
            "bivvy run --env dev --step lint",
        ),
    ];
    for case in ALL_CASES {
        for (args, command) in runs {
            let project = ReuseProject::new(case, "", &config);

            let blocked = project.run(args);
            assert_blocked(
                &blocked,
                "test",
                &format!("Blocked (required step 'lint' only runs in the environments dev, staging and has no valid pass: {NO_RESULT}; run it with: {command})"),
                case,
            );

            assert_ran(&follow(&project, &blocked, "test"), "lint", case);
            assert_ran(&project.run(args), "test", case);
            assert_eq!(project.count("lint"), 1, "{case:?}");
        }
    }
}

#[test]
fn block_message_names_the_files_that_changed() {
    let changes = [
        (
            "printf 'a' > src/added.rs; rm src/lib.rs; printf 'd' > docs/guide.md",
            "src/added.rs, src/lib.rs",
        ),
        (
            "for n in 1 2 3 4 5 6 7; do touch src/f$n.rs; done",
            "src/f1.rs, src/f2.rs, src/f3.rs, src/f4.rs, src/f5.rs and 2 more",
        ),
    ];
    for case in ALL_CASES {
        for (between, files) in changes {
            let project = project_with_a_step_between(case, COUNTED_LINT, between);

            assert_blocked(
                &project.run(&[]),
                "test",
                &blocked_in_the_run(
                    &format!("passed in this run, but its input files changed afterwards: {files}"),
                    BOTH,
                ),
                case,
            );
        }
    }
}

#[test]
fn block_message_says_plainly_when_no_file_changed() {
    for case in ALL_CASES {
        let project = project_with_a_step_between(
            case,
            r#"
command: "{count:lint}"
input_files: ["src/**"]
env_file: "{outside}lint.env"
result_key: {env: [API_TOKEN]}
"#,
            "printf 'API_TOKEN=fake-token-two' > '{outside}lint.env'",
        );
        fs::write(project.outside("lint.env"), "API_TOKEN=fake-token-one").unwrap();

        let report = project.run(&[]);

        assert_blocked(
            &report,
            "test",
            &blocked_in_the_run(
                "passed in this run, but something other than its input files changed afterwards, such as an environment variable or the output of a result_key command",
                BOTH,
            ),
            case,
        );
        assert!(!report.stderr.contains("fake-token"), "{case:?}");
        assert_eq!(project.count("lint"), 1, "{case:?}");

        assert_ran(&follow(&project, &report, "test"), "test", case);
    }
}

#[test]
fn suggested_command_works_from_another_folder() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", TEST_NEEDS_LINT);
        let elsewhere = project.outside("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let folder = project.root.to_str().unwrap();
        let args = ["--project", folder, "--only", "test"];

        let blocked = project.run_in(&elsewhere, &args, &[]);

        let command = format!("bivvy run --project {folder} --only lint");
        let reason = no_valid_pass("lint", NO_RESULT, &command);
        assert_blocked(&blocked, "test", &reason, case);
        let followed = follow_in(&project, &elsewhere, &blocked, "test");
        assert_ran(&followed, "lint", case);
        assert_ran(&project.run_in(&elsewhere, &args, &[]), "test", case);
    }
}

#[test]
fn bivvy_without_a_command_suggests_one_that_works_from_another_folder() {
    let config = TEST_NEEDS_LINT.replace("steps: [test, lint]", "steps: [test]");
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &config);
        let elsewhere = project.outside("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let folder = project.root.to_str().unwrap();
        let bare = ["--project", folder];

        let (exit_code, output) = project.bivvy_in(&elsewhere, &bare);

        assert_eq!(exit_code, Some(6), "{case:?}: {output}");
        let command = format!("bivvy run --project {folder} --step lint");
        let reason = no_valid_pass("lint", NO_RESULT, &command);
        assert!(output.contains(&reason), "{case:?}: {output}");

        let suggested: Vec<&str> = command.split(' ').skip(2).collect();
        let followed = project.run_in(&elsewhere, &suggested, &[]);
        assert_ran(&followed, "lint", case);
        let (exit_code, output) = project.bivvy_in(&elsewhere, &bare);
        assert_eq!(exit_code, Some(0), "{case:?}: {output}");
        assert_eq!(project.count("test"), 1, "{case:?}");
    }
}
