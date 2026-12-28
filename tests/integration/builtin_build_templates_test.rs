//! Tests that run bivvy's own build templates, which are skipped only while their output is
//! there and nothing they build from changed.

use crate::reuse_project::{
    assert_ran, assert_ran_because, assert_satisfied, Case, ReuseProject, ALL_CASES, INPUTS_CHANGED,
};
use crate::template_project::{Reply, TemplateProject, BOTH_MODES, STEP};

struct Build {
    template: &'static str,
    fields: &'static str,
    tools: &'static [(&'static str, &'static [Reply<'static>])],
    output: &'static str,
    extra_output: &'static str,
}

macro_rules! build_command {
    ($write_output:literal) => {
        concat!(
            "printf 'run\\n' >> '{outside}step.count'; ",
            "if [ -f '{outside}wait' ]; then touch '{outside}started'; i=0; ",
            "while [ -f '{outside}wait' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done; fi; ",
            "test ! -f '{outside}fail' && ",
            $write_output
        )
    };
}

const BUILDS: [Build; 8] = [
    Build {
        template: "cargo-build",
        fields: "",
        tools: &[
            ("rustc", &[]),
            (
                "cargo",
                &[(
                    "build",
                    build_command!("mkdir -p target/debug && cat src/lib.rs lib/util.js > target/debug/demo"),
                )],
            ),
        ],
        output: "target/debug",
        extra_output: "target/debug/extra",
    },
    Build {
        template: "vite-build",
        fields: "",
        tools: &[
            ("node", &[]),
            (
                "npx",
                &[(
                    "vite build",
                    build_command!("mkdir -p dist && cat src/lib.rs lib/util.js > dist/index.html"),
                )],
            ),
        ],
        output: "dist",
        extra_output: "dist/extra.js",
    },
    Build {
        template: "nextjs-build",
        fields: "",
        tools: &[
            ("node", &[]),
            (
                "npx",
                &[(
                    "next build",
                    build_command!("mkdir -p .next && wc -l < '{outside}step.count' > next-env.d.ts && cat src/lib.rs lib/util.js > .next/BUILD_ID"),
                )],
            ),
        ],
        output: ".next/BUILD_ID",
        extra_output: ".next/trace",
    },
    Build {
        template: "remix-build",
        fields: "",
        tools: &[
            ("node", &[]),
            (
                "npx",
                &[(
                    "remix build",
                    build_command!("mkdir -p build public/build && cat src/lib.rs lib/util.js > public/build/entry.js && cat src/lib.rs lib/util.js > build/index.js"),
                )],
            ),
        ],
        output: "build/index.js",
        extra_output: "public/build/extra.js",
    },
    Build {
        template: "cdk-synth",
        fields: "",
        tools: &[(
            "cdk",
            &[(
                "synth",
                build_command!("mkdir -p cdk.out && cat src/lib.rs lib/util.js > cdk.out/manifest.json"),
            )],
        )],
        output: "cdk.out/manifest.json",
        extra_output: "cdk.out/extra.json",
    },
    Build {
        template: "spring-boot-build",
        fields: "",
        tools: &[
            ("java", &[]),
            (
                "./gradlew",
                &[(
                    "build -x test",
                    build_command!("mkdir -p build/libs .gradle && date > .gradle/state && cat src/lib.rs lib/util.js > build/libs/demo.jar"),
                )],
            ),
        ],
        output: "build/libs",
        extra_output: "build/reports/extra.txt",
    },
    Build {
        template: "turbo-build",
        fields: "inputs: {output: apps/web/dist}",
        tools: &[
            ("node", &[]),
            (
                "npx",
                &[(
                    "turbo build",
                    build_command!("mkdir -p apps/web/dist .turbo apps/web/.turbo && date > .turbo/state && date > apps/web/.turbo/turbo-build.log && cat src/lib.rs lib/util.js > apps/web/dist/index.html"),
                )],
            ),
        ],
        output: "apps/web/dist",
        extra_output: "apps/web/dist/extra.js",
    },
    Build {
        template: "nx-build",
        fields: "inputs: {output: dist/apps/web/index.html}",
        tools: &[
            ("node", &[]),
            (
                "npx",
                &[
                    ("nx reset", "rm -rf .nx"),
                    (
                        "nx run-many --target=build --all --skip-nx-cache",
                        build_command!("mkdir -p dist/apps/web .nx && date > .nx/state && cat src/lib.rs lib/util.js > dist/apps/web/index.html"),
                    ),
                ],
            ),
        ],
        output: "dist/apps/web/index.html",
        extra_output: ".nx/extra",
    },
];

const IGNORED_OUTPUT: &str = "target/\ndist/\n.next/\nbuild/\ncdk.out/\n.gradle/\n";
const NOTHING_IGNORED: &str = "node_modules/\n";

fn built(build: &Build, case: Case, ignored: &str) -> TemplateProject {
    let project = TemplateProject::new(
        case,
        build.template,
        build.fields,
        &[(".gitignore", ignored), ("lib/util.js", "first\n")],
        build.tools,
    );
    let reason = output_missing(build);
    assert_ran_because(&project.run(), STEP, &reason, case);
    assert!(project.project.root.join(build.output).exists());
    project
}

fn output_missing(build: &Build) -> String {
    format!("check failed: \u{2717} {} not found", build.output)
}

fn for_each_build(test: impl Fn(&Build, Case)) {
    for build in &BUILDS {
        for case in BOTH_MODES {
            println!("{} {case:?}", build.template);
            test(build, case);
        }
    }
}

#[test]
fn build_is_skipped_when_inputs_and_output_are_unchanged() {
    for_each_build(|build, case| {
        let project = built(build, case, IGNORED_OUTPUT);

        assert_satisfied(&project.run(), STEP, case);
        project
            .project
            .git(&["commit", "--allow-empty", "-m", "Change no file"]);
        assert_satisfied(&project.run(), STEP, case);

        assert_eq!(project.runs(), 1);
    });
}

#[test]
fn build_templates_run_after_a_source_edit() {
    for_each_build(|build, case| {
        let project = built(build, case, IGNORED_OUTPUT);

        project.edit("lib/util.js", "second\n");
        assert_ran_because(&project.run(), STEP, INPUTS_CHANGED, case);
        assert_satisfied(&project.run(), STEP, case);

        project.edit("assets/new.txt", "added");
        assert_ran_because(&project.run(), STEP, INPUTS_CHANGED, case);
        assert_satisfied(&project.run(), STEP, case);

        assert_eq!(project.runs(), 3);
    });
}

#[test]
fn build_runs_when_its_output_is_missing() {
    for_each_build(|build, case| {
        let project = built(build, case, IGNORED_OUTPUT);

        project.remove(build.output);

        assert_ran_because(&project.run(), STEP, &output_missing(build), case);
        assert!(project.project.root.join(build.output).exists());
        assert_satisfied(&project.run(), STEP, case);
    });
}

#[test]
fn build_runs_in_a_new_worktree_without_output_despite_a_shared_pass() {
    for_each_build(|build, case| {
        let project = built(build, case, IGNORED_OUTPUT);

        let worktree = project.project.add_worktree("feature");
        assert!(!worktree.join(build.output).exists());

        let report = project.run_in(&worktree);
        assert_ran_because(&report, STEP, &output_missing(build), case);
        assert!(worktree.join(build.output).exists());
        assert_satisfied(&project.run_in(&worktree), STEP, case);
        assert_eq!(project.runs(), 2);
    });
}

#[test]
fn build_runs_again_after_a_failed_or_interrupted_build() {
    for_each_build(|build, case| {
        let project = built(build, case, IGNORED_OUTPUT);
        project.edit("lib/util.js", "second\n");
        project.project.set_flag("fail");
        assert_eq!(project.run().exit_code, Some(1));
        project.project.clear_flag("fail");

        let failed = "failed seconds ago with the same inputs";
        assert_ran_because(&project.run(), STEP, failed, case);
        assert_satisfied(&project.run(), STEP, case);

        project.kill_forced_run();

        let interrupted = "the last run in this folder was interrupted";
        assert_ran_because(&project.run(), STEP, interrupted, case);
        assert_satisfied(&project.run(), STEP, case);
    });
}

#[test]
fn build_runs_after_a_failed_edit_is_reverted() {
    for_each_build(|build, case| {
        let project = built(build, case, IGNORED_OUTPUT);
        project.edit("lib/util.js", "broken\n");
        project.project.set_flag("fail");
        assert_eq!(project.run().exit_code, Some(1));
        project.project.clear_flag("fail");

        project.edit("lib/util.js", "first\n");

        let reason = "the last run in this folder failed";
        assert_ran_because(&project.run(), STEP, reason, case);
        assert_satisfied(&project.run(), STEP, case);
    });
}

#[test]
fn editing_only_the_output_folder_does_not_count_as_an_input_change() {
    for_each_build(|build, case| {
        let project = built(build, case, NOTHING_IGNORED);
        assert_satisfied(&project.run(), STEP, case);

        project.edit(build.extra_output, "not an input");

        assert_satisfied(&project.run(), STEP, case);
        assert_eq!(project.runs(), 1);
    });
}

#[test]
fn build_output_that_is_not_ignored_still_records_a_pass() {
    for_each_build(|build, case| {
        let project = built(build, case, NOTHING_IGNORED);

        let last_run = &project.project.saved_results().to_string();
        assert!(last_run.contains("pass"), "{last_run}");
        assert!(!last_run.contains("unverified"), "{last_run}");

        assert_satisfied(&project.run(), STEP, case);
        project.edit("lib/util.js", "second\n");
        assert_ran(&project.run(), STEP, case);
        assert_satisfied(&project.run(), STEP, case);
    });
}

const HOW_TO_SET: &str =
    "Add this line to the step, with your own value: inputs: { output: apps/web/dist }";

#[test]
fn monorepo_builds_need_the_path_of_their_output() {
    let unusable = ["\"\"", ".", "../dist", "/tmp/dist", "\"dist/*\"", "7"];
    for build in &BUILDS[6..] {
        let missing = format!(
            "Step 'step' is missing required input 'output' for template '{}'. {HOW_TO_SET}",
            build.template
        );
        let wrong = format!("Step 'step': Input 'output' must be the path of a file or folder inside the project. {HOW_TO_SET}");
        let cases = std::iter::once((String::new(), missing)).chain(
            unusable
                .iter()
                .map(|path| (format!("inputs: {{output: {path}}}"), wrong.clone())),
        );
        for (fields, message) in cases {
            println!("{} {fields}", build.template);
            let project =
                TemplateProject::new(BOTH_MODES[0], build.template, &fields, &[], build.tools);

            let (exit_code, printed) = project.run_as_text("/bin/bash");
            let printed = printed.split_whitespace().collect::<Vec<_>>().join(" ");
            assert_eq!(exit_code, Some(2), "{printed}");
            assert!(printed.contains(&message), "{printed}");
            assert!(!printed.contains("input_files"), "{printed}");
            assert_eq!(project.runs(), 0);

            let (exit_code, printed) = project.project.bivvy(&["lint"]);
            let printed = printed.split_whitespace().collect::<Vec<_>>().join(" ");
            assert_eq!(exit_code, Some(1), "{printed}");
            assert!(printed.contains("'output'"), "{printed}");
            assert!(!printed.contains("input_files"), "{printed}");
        }
    }
}

#[test]
fn monorepo_build_accepts_other_spellings_of_its_output() {
    for path in [
        "./apps/web/dist",
        "apps/web/dist/",
        "\" apps/web/dist \"",
        "apps//web/dist//",
        "apps/web/./dist/./",
    ] {
        println!("{path:?}");
        let build = &BUILDS[6];
        let fields = format!("inputs: {{output: {path}}}");
        let files = [(".gitignore", NOTHING_IGNORED), ("lib/util.js", "first\n")];
        for case in BOTH_MODES {
            let project = TemplateProject::new(case, build.template, &fields, &files, build.tools);
            assert_ran(&project.run(), STEP, case);
            assert_satisfied(&project.run(), STEP, case);
            project.edit("lib/util.js", "second\n");
            assert_ran(&project.run(), STEP, case);
        }
    }
}

#[test]
fn prompt_does_not_provide_the_output_of_a_monorepo_build() {
    let build = &BUILDS[6];
    let prompt = "prompts: [{key: output, question: Where, type: input, default: apps/web/dist}]";
    let project = TemplateProject::new(BOTH_MODES[0], build.template, prompt, &[], build.tools);
    let message = format!("Step 'step' is missing required input 'output' for template 'turbo-build', and a prompt can't set it. {HOW_TO_SET}");

    let (exit_code, printed) = project.run_as_text("/bin/bash");
    let printed = printed.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(exit_code, Some(2), "{printed}");
    assert!(printed.contains(&message), "{printed}");
    assert_eq!(project.runs(), 0);

    let (_, printed) = project.project.bivvy(&["lint"]);
    let printed = printed.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(printed.contains(&message), "{printed}");
}

fn project_with_config(case: Case, build: &Build, config: &str) -> TemplateProject {
    let fields = "inputs: {output: dist}";
    let project = TemplateProject::new(case, build.template, fields, &[], build.tools);
    project
        .project
        .configure("", &config.replace("{template}", build.template));
    project
}

const BUILD_OF_ANOTHER_WORKFLOW: &str = r#"
steps:
  web: {template: "{template}"}
  hello:
    command: "{count:hello}"
  deploy:
    command: "{count:deploy}"
    requires_passed: [hello]
  release:
    command: "{count:release}"
    requires_passed: [deploy]
  only_in_ci: {template: "{template}", only_environments: [ci]}
workflows:
  default:
    steps: [hello, only_in_ci]
  build:
    steps: [web]
  release:
    steps: [hello, deploy, release]
"#;

#[test]
fn missing_output_stops_only_runs_that_need_it() {
    for build in &BUILDS[6..] {
        for case in ALL_CASES {
            println!("{} {case:?}", build.template);
            let project = project_with_config(case, build, BUILD_OF_ANOTHER_WORKFLOW);
            let missing = |step: &str| {
                format!(
                    "Step '{step}' is missing required input 'output' for template '{}'",
                    build.template
                )
            };
            for args in [
                &["run", "--non-interactive"][..],
                &["run", "--non-interactive", "--step", "hello"],
                &["run", "--non-interactive", "--workflow", "release"],
                &[
                    "run",
                    "--non-interactive",
                    "--workflow",
                    "build",
                    "--skip",
                    "web",
                ],
            ] {
                let (exit_code, printed) = project.project.bivvy(args);
                assert_eq!(exit_code, Some(0), "{args:?}: {printed}");
            }
            for (args, step) in [
                (&["--workflow", "build"][..], "web"),
                (&["--step", "web"], "web"),
                (&["--env", "ci"], "only_in_ci"),
            ] {
                let args = [&["run", "--non-interactive"], args].concat();
                let (exit_code, printed) = project.project.bivvy(&args);
                assert_eq!(exit_code, Some(2), "{args:?}: {printed}");
                assert!(printed.contains(&missing(step)), "{args:?}: {printed}");
            }

            let config = BUILD_OF_ANOTHER_WORKFLOW
                .replace("requires_passed: [hello]", "requires_passed: [web]");
            project
                .project
                .configure("", &config.replace("{template}", build.template));
            let release = ["run", "--non-interactive", "--step", "release"];
            let (exit_code, printed) = project.project.bivvy(&release);
            assert_eq!(exit_code, Some(2), "{printed}");
            assert!(printed.contains(&missing("web")), "{printed}");

            let (exit_code, printed) = project.project.bivvy(&["lint"]);
            let printed = printed.split_whitespace().collect::<Vec<_>>().join(" ");
            assert_eq!(exit_code, Some(1), "{printed}");
            for step in ["web", "only_in_ci"] {
                assert!(printed.contains(&missing(step)), "{printed}");
            }
        }
    }
}

#[test]
fn output_is_not_needed_when_the_step_replaces_what_uses_it() {
    let own_fields =
        "\n    command: \"{count:web}; mkdir -p dist\"\n    input_files: [\"src/**\"]\n";
    for build in &BUILDS[6..] {
        for case in BOTH_MODES {
            println!("{} {case:?}", build.template);
            let step = |fields: &str| {
                format!(
                    "steps:\n  web:\n    template: {}{fields}workflows:\n  default:\n    steps: [web]\n",
                    build.template
                )
            };
            let own_check = "    check: {type: presence, target: dist, kind: file}\n";
            let project =
                project_with_config(case, build, &step(&format!("{own_fields}{own_check}")));
            assert_ran(&project.run(), "web", case);
            assert_satisfied(&project.run(), "web", case);

            project.project.configure("", &step(own_fields));
            let (exit_code, printed) = project.run_as_text("/bin/bash");
            assert_eq!(exit_code, Some(2), "{printed}");
        }
    }
}

#[test]
fn required_input_of_any_template_is_needed_only_where_a_check_uses_it() {
    let template = |check: &str| {
        format!(
            r#"
name: demo
description: Demo
category: project
inputs:
  marker: {{description: Marker, type: string, required: true, example: ready.txt}}
step:
  command: "git --version"
  check: {{type: execution, command: "{check}"}}
"#
        )
    };
    let config = "steps:\n  demo: {template: demo}\nworkflows:\n  default:\n    steps: [demo]\n";
    let missing = "Step 'demo' is missing required input 'marker' for template 'demo'. Add this line to the step, with your own value: inputs: { marker: ready.txt }";
    for case in BOTH_MODES {
        let project = ReuseProject::new(case, "", config);
        let file = ".bivvy/templates/steps/demo.yml";
        project.edit(file, &template("test -f ${marker}"));
        let (exit_code, printed) = project.bivvy(&["run", "--non-interactive"]);
        assert_eq!(exit_code, Some(2), "{printed}");
        assert!(printed.contains(missing), "{printed}");

        project.configure("", &format!("vars: {{marker: ready.txt}}\n{config}"));
        assert_ran(&project.run(&[]), "demo", case);

        project.configure("", config);
        project.edit(file, &template("test -f other.txt"));
        assert_ran(&project.run(&[]), "demo", case);
        let (exit_code, printed) = project.bivvy(&["lint"]);
        assert_eq!(exit_code, Some(1), "{printed}");
        assert!(printed.contains("'marker'"), "{printed}");
    }
}
