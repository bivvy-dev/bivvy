use std::collections::HashMap;
use std::fs;
use std::path::Path;

use tempfile::TempDir;

use crate::config::interpolation::InterpolationContext;
use crate::config::{build_yaml_env_stack, BivvyConfig};
use crate::logging::EventBus;
use crate::runner::display::MockWorkflowDisplay;
use crate::runner::{
    RunChannels, RunContext, RunInputs, RunOptions, WorkflowResult, WorkflowRunner,
};
use crate::state::SatisfactionCache;
use crate::steps::ResolvedStep;
use crate::ui::MockUI;

#[derive(Clone, Copy, Debug)]
struct RunnerKind {
    with_ui: bool,
    parallel: bool,
}

const fn runner(with_ui: bool, parallel: bool) -> RunnerKind {
    RunnerKind { with_ui, parallel }
}

const UI_RUNNERS: [RunnerKind; 2] = [runner(true, false), runner(true, true)];
const ALL_RUNNERS: [RunnerKind; 4] = [
    runner(false, false),
    runner(false, true),
    UI_RUNNERS[0],
    UI_RUNNERS[1],
];

/// A run of the workflow `outer` in a new folder.
///
/// `{show}` in the YAML becomes a command that prints GLOBAL, SHARED, INNER and OUTER,
/// and `{out}` the folder that `Finished::output` reads from.
struct OuterRun<'a> {
    yaml: &'a str,
    files: &'a [(&'a str, &'a str)],
    shell: &'a [(&'a str, &'a str)],
    answers: &'a [(&'a str, &'a str)],
    asks_nobody: bool,
}

struct Finished {
    folder: TempDir,
    result: WorkflowResult,
    asked: Vec<String>,
}

impl Finished {
    fn output(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.folder.path().join(name)).ok()
    }

    fn ran(&self, step: &str) -> bool {
        let result = self.result.steps.iter().find(|result| result.name == step);
        result
            .unwrap_or_else(|| panic!("no result for '{step}'"))
            .actually_executed()
    }
}

impl<'a> OuterRun<'a> {
    fn of(yaml: &'a str) -> Self {
        Self {
            yaml,
            files: &[],
            shell: &[],
            answers: &[],
            asks_nobody: false,
        }
    }

    fn with_files(mut self, files: &'a [(&'a str, &'a str)]) -> Self {
        self.files = files;
        self
    }

    fn with_shell(mut self, shell: &'a [(&'a str, &'a str)]) -> Self {
        self.shell = shell;
        self
    }

    fn with_answers(mut self, answers: &'a [(&'a str, &'a str)]) -> Self {
        self.answers = answers;
        self
    }

    fn asking_nobody(mut self) -> Self {
        self.asks_nobody = true;
        self
    }

    fn config(&self, folder: &TempDir, kind: RunnerKind) -> BivvyConfig {
        let yaml = fill_in(self.yaml, folder.path());
        let mut config: BivvyConfig = serde_yaml::from_str(&yaml).unwrap();
        config.settings.execution.parallel = kind.parallel;
        config
    }

    fn run(&self, kind: RunnerKind) -> Finished {
        let folder = TempDir::new().unwrap();
        for (path, content) in self.files {
            fs::write(folder.path().join(path), content).unwrap();
        }
        let config = self.config(&folder, kind);
        let steps = resolved_steps(&config);
        let options = RunOptions {
            workflow: Some("outer".to_string()),
            ..Default::default()
        };
        let base_env = build_yaml_env_stack(&config, "outer", folder.path())
            .unwrap()
            .resolve();
        let process_env = self
            .shell
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let context = RunContext {
            options: &options,
            interpolation: &InterpolationContext::new(),
            project_root: folder.path(),
            base_env: &base_env,
            process_env: &process_env,
        };

        let mut runner = WorkflowRunner::new(&config, steps);
        let (result, asked) = if kind.with_ui {
            self.run_with_ui(&mut runner, &context)
        } else {
            (runner.run(&context).unwrap(), Vec::new())
        };
        Finished {
            folder,
            result,
            asked,
        }
    }

    fn run_with_ui(
        &self,
        runner: &mut WorkflowRunner<'_>,
        context: &RunContext<'_>,
    ) -> (WorkflowResult, Vec<String>) {
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.set_default_prompt_response("yes");
        for (question, answer) in self.answers {
            ui.set_prompt_response(question, &fill_in(answer, context.project_root));
        }
        let cache = context.project_root.join("satisfaction.json");
        let result = runner
            .run_with_ui(
                context,
                RunInputs {
                    gap_checker: None,
                    state: None,
                    satisfaction_cache: &mut SatisfactionCache::empty(cache),
                },
                RunChannels {
                    ui: &mut ui,
                    workflow_display: &mut MockWorkflowDisplay::new(),
                    event_bus: &mut EventBus::new(),
                },
                self.asks_nobody,
                &HashMap::new(),
            )
            .unwrap();
        (result, ui.prompts_shown().to_vec())
    }
}

fn fill_in(text: &str, folder: &Path) -> String {
    text.replace(
        "{show}",
        r#"printf '%s|%s|%s|%s' "$GLOBAL" "$SHARED" "$INNER" "$OUTER""#,
    )
    .replace("{out}", folder.to_str().unwrap())
}

fn resolved_steps(config: &BivvyConfig) -> HashMap<String, ResolvedStep> {
    config
        .steps
        .iter()
        .map(|(name, step)| (name.clone(), ResolvedStep::from_config(name, step, None)))
        .collect()
}

fn assert_environments(run: &OuterRun<'_>, included: &str, own: &str) {
    for kind in ALL_RUNNERS {
        let finished = run.run(kind);
        assert!(finished.result.success, "{kind:?}");
        assert_eq!(
            finished.output("included").as_deref(),
            Some(included),
            "{kind:?}"
        );
        assert_eq!(finished.output("own").as_deref(), Some(own), "{kind:?}");
    }
}

fn assert_asked(run: &OuterRun<'_>, expected: &[&str]) {
    for kind in UI_RUNNERS {
        let finished = run.run(kind);
        assert!(finished.result.success, "{kind:?}");
        assert!(finished.ran("included") && finished.ran("own"), "{kind:?}");
        assert_eq!(finished.asked, expected, "{kind:?}");
    }
}

const PRINTING_STEPS: &str = "
steps:
  included:
    command: {show} > '{out}/included'
  own:
    command: {show} > '{out}/own'
";

#[test]
fn env_applies_only_to_the_steps_a_workflow_writes() {
    let yaml = format!(
        "{PRINTING_STEPS}
settings:
  env: {{GLOBAL: defaults, SHARED: defaults}}
workflows:
  inner:
    steps: [included]
    env: {{SHARED: inner, INNER: inner}}
  outer:
    steps: [workflow: inner, own]
    env: {{SHARED: outer, OUTER: outer}}
"
    );

    let run = OuterRun::of(&yaml);
    assert_environments(&run, "defaults|inner|inner|", "defaults|outer||outer");

    let run = run.with_shell(&[("SHARED", "shell")]);
    assert_environments(&run, "defaults|shell|inner|", "defaults|shell||outer");
}

#[test]
fn included_workflow_without_env_uses_the_project_defaults() {
    for (defaults, included, own) in [
        ("", "|||", "|outer||"),
        (
            "settings: {env: {GLOBAL: defaults, SHARED: defaults}}",
            "defaults|defaults||",
            "defaults|outer||",
        ),
    ] {
        let yaml = format!(
            "{PRINTING_STEPS}
{defaults}
workflows:
  inner:
    steps: [included]
  outer:
    steps: [workflow: inner, own]
    env: {{SHARED: outer}}
"
        );
        assert_environments(&OuterRun::of(&yaml), included, own);
    }
}

#[test]
fn env_file_applies_only_to_the_steps_a_workflow_writes() {
    let yaml = format!(
        "{PRINTING_STEPS}
settings:
  env_file: .env.defaults
workflows:
  inner:
    steps: [included]
    env_file: .env.inner
  outer:
    steps: [workflow: inner, own]
    env_file: .env.outer
"
    );
    let run = OuterRun::of(&yaml).with_files(&[
        (".env.defaults", "GLOBAL=defaults\nSHARED=defaults\n"),
        (".env.inner", "SHARED=inner\nINNER=inner\n"),
        (".env.outer", "SHARED=outer\nOUTER=outer\n"),
    ]);

    assert_environments(&run, "defaults|inner|inner|", "defaults|outer||outer");
}

#[test]
fn step_listed_twice_belongs_to_the_workflow_that_lists_it_first() {
    for (steps, included) in [
        ("[workflow: inner, included, own]", "|inner||"),
        ("[included, workflow: inner, own]", "|outer||"),
    ] {
        let yaml = format!(
            "{PRINTING_STEPS}
workflows:
  inner:
    steps: [included]
    env: {{SHARED: inner}}
  outer:
    steps: {steps}
    env: {{SHARED: outer}}
"
        );
        assert_environments(&OuterRun::of(&yaml), included, "|outer||");
    }
}

const ASKING_STEPS: &str = "
steps:
  included: {command: exit 0, confirm: true}
  own: {command: exit 0, confirm: true}
";

#[test]
fn non_interactive_applies_only_to_the_steps_a_workflow_writes() {
    for (inner, outer, asked) in [
        ("{non_interactive: true}", "{}", "confirm_own"),
        (
            "{non_interactive: true}",
            "{non_interactive: false}",
            "confirm_own",
        ),
        ("{}", "{non_interactive: true}", "confirm_included"),
    ] {
        let yaml = format!(
            "{ASKING_STEPS}
workflows:
  inner:
    steps: [included]
    settings: {inner}
  outer:
    steps: [workflow: inner, own]
    settings: {outer}
"
        );
        assert_asked(&OuterRun::of(&yaml), &[asked]);
    }
}

#[test]
fn cli_non_interactive_applies_to_included_steps() {
    let yaml = format!(
        "{ASKING_STEPS}
workflows:
  inner:
    steps: [included]
    settings: {{non_interactive: false}}
  outer:
    steps: [workflow: inner, own]
    overrides:
      included: {{non_interactive: false}}
"
    );

    assert_asked(&OuterRun::of(&yaml), &["confirm_included", "confirm_own"]);
    assert_asked(&OuterRun::of(&yaml).asking_nobody(), &[]);
}

#[test]
fn auto_run_steps_applies_only_to_the_steps_a_workflow_writes() {
    for (inner, outer, asked) in [
        ("auto_run_steps: false", "", "autorun_included"),
        (
            "auto_run_steps: false",
            "auto_run_steps: true",
            "autorun_included",
        ),
        ("", "auto_run_steps: false", "autorun_own"),
    ] {
        let yaml = format!(
            "
steps:
  included: {{command: exit 0}}
  own: {{command: exit 0}}
workflows:
  inner:
    steps: [included]
    {inner}
  outer:
    steps: [workflow: inner, own]
    {outer}
"
        );
        assert_asked(&OuterRun::of(&yaml), &[asked]);
    }
}

const FAILING_STEPS: &str = "
steps:
  included:
    command: exit 1
    after: [\"printf done > '{out}/included.after'\"]
  own:
    command: exit 1
    after: [\"printf done > '{out}/own.after'\"]
";

fn assert_after_hooks(yaml: &str, included: bool, own: bool) {
    for kind in ALL_RUNNERS {
        let finished = OuterRun::of(yaml).asking_nobody().run(kind);
        assert!(!finished.result.success, "{kind:?}");
        assert!(finished.ran("included") && finished.ran("own"), "{kind:?}");
        let has_run = |step: &str| finished.output(&format!("{step}.after")).is_some();
        assert_eq!(
            (has_run("included"), has_run("own")),
            (included, own),
            "{kind:?} {yaml}"
        );
    }
}

#[test]
fn after_always_applies_only_to_the_steps_a_workflow_writes() {
    for (defaults, inner, outer, included, own) in [
        (false, "{after_always: true}", "{}", true, false),
        (
            false,
            "{after_always: true}",
            "{after_always: false}",
            true,
            false,
        ),
        (false, "{}", "{after_always: true}", false, true),
        (true, "{}", "{after_always: false}", true, false),
    ] {
        let yaml = format!(
            "{FAILING_STEPS}
settings: {{defaults: {{after_always: {defaults}}}}}
workflows:
  inner:
    steps: [included]
    settings: {inner}
  outer:
    steps: [workflow: inner, own]
    settings: {outer}
"
        );
        assert_after_hooks(&yaml, included, own);
    }
}

fn assert_ran_despite_a_passing_check(workflows: &str, included: bool, own: bool) {
    let yaml = format!(
        "
steps:
  included: {{command: exit 0, check: {{type: presence, target: done, kind: file}}}}
  own: {{command: exit 0, check: {{type: presence, target: done, kind: file}}}}
{workflows}"
    );
    for kind in ALL_RUNNERS {
        let finished = OuterRun::of(&yaml).with_files(&[("done", "")]).run(kind);
        assert!(finished.result.success, "{kind:?}");
        assert_eq!(
            (finished.ran("included"), finished.ran("own")),
            (included, own),
            "{kind:?} {workflows}"
        );
    }
}

#[test]
fn force_all_applies_only_to_the_steps_a_workflow_writes() {
    assert_ran_despite_a_passing_check(
        "
workflows:
  inner: {steps: [included]}
  outer: {steps: [workflow: inner, own], force_all: true}
",
        false,
        true,
    );
    assert_ran_despite_a_passing_check(
        "
workflows:
  inner: {steps: [included], force_all: true}
  outer: {steps: [workflow: inner, own]}
",
        true,
        false,
    );
}

#[test]
fn naming_an_included_step_in_force_runs_it() {
    assert_ran_despite_a_passing_check(
        "
workflows:
  inner: {steps: [included]}
  middle: {steps: [workflow: inner]}
  outer: {steps: [workflow: middle, own], force: [included]}
",
        true,
        false,
    );
}

#[test]
fn env_override_reaches_an_included_step() {
    let yaml = "
steps:
  included:
    command: {show} > '{out}/included'
    env_file: .env.step
    env: {SHARED: step, OUTER: step}
  own:
    command: {show} > '{out}/own'
    env: {SHARED: step, OUTER: step}
workflows:
  inner:
    steps: [included]
    env: {INNER: inner}
  outer:
    steps: [workflow: inner, own]
    env: {GLOBAL: outer}
    overrides:
      included:
        env: {GLOBAL: override, SHARED: override}
      own:
        env: {SHARED: own-override}
";
    let run = OuterRun::of(yaml).with_files(&[(".env.step", "GLOBAL=step-file\n")]);
    assert_environments(
        &run,
        "override|override|inner|step",
        "outer|own-override||step",
    );

    let run = run.with_shell(&[("SHARED", "shell")]);
    assert_environments(&run, "override|shell|inner|step", "outer|shell||step");
}

#[test]
fn hooks_and_fix_commands_get_the_environment_of_the_step() {
    let yaml = "
settings:
  env: {GLOBAL: defaults}
steps:
  included:
    command: test -f '{out}/fix'
    before: [\"{show} > '{out}/before'\"]
    after: [\"{show} > '{out}/after'\"]
    env: {SHARED: step}
workflows:
  inner:
    steps: [included]
    env: {INNER: inner}
  outer:
    steps: [workflow: inner]
    overrides:
      included: {env: {SHARED: override}}
"
    .replace(
        "{show}",
        r#"printf '%s|%s|%s|%s' \"$GLOBAL\" \"$SHARED\" \"$INNER\" \"$OUTER\""#,
    );
    let run = OuterRun::of(&yaml)
        .with_shell(&[("OUTER", "shell")])
        .with_answers(&[
            ("recovery_included", "custom_fix"),
            ("custom_fix_included", "{show} > '{out}/fix'"),
        ]);
    for kind in UI_RUNNERS {
        let finished = run.run(kind);
        assert!(finished.result.success, "{kind:?}");
        for place in ["before", "fix", "after"] {
            assert_eq!(
                finished.output(place).as_deref(),
                Some("defaults|override|inner|shell"),
                "{kind:?} {place}"
            );
        }
    }
}

#[test]
fn fix_command_can_create_the_missing_env_file_of_the_step() {
    let yaml = "
steps:
  included:
    command: {show} > '{out}/included'
    env_file: .env.step
workflows:
  inner: {steps: [included]}
  outer: {steps: [workflow: inner]}
";
    let run = OuterRun::of(yaml).with_answers(&[
        ("recovery_included", "custom_fix"),
        (
            "custom_fix_included",
            "printf 'SHARED=step-file' > '{out}/.env.step'",
        ),
    ]);
    for kind in UI_RUNNERS {
        let finished = run.run(kind);
        assert!(finished.result.success, "{kind:?}");
        assert_eq!(
            finished.output("included").as_deref(),
            Some("|step-file||"),
            "{kind:?}"
        );
    }
}

#[test]
fn step_override_reaches_an_included_step() {
    let asking = format!(
        "{ASKING_STEPS}
workflows:
  inner:
    steps: [included]
  outer:
    steps: [workflow: inner, own]
    overrides:
      included: {{non_interactive: true}}
"
    );
    assert_asked(&OuterRun::of(&asking), &["confirm_own"]);

    let own_not_asking = asking.replace("included: {non_interactive", "own: {non_interactive");
    assert_asked(&OuterRun::of(&own_not_asking), &["confirm_included"]);

    let not_asking = format!(
        "{ASKING_STEPS}
workflows:
  inner:
    steps: [included]
    settings: {{non_interactive: true}}
  outer:
    steps: [workflow: inner, own]
    overrides:
      included: {{non_interactive: false}}
"
    );
    assert_asked(
        &OuterRun::of(&not_asking),
        &["confirm_included", "confirm_own"],
    );

    let failing = format!(
        "{FAILING_STEPS}
workflows:
  inner:
    steps: [included]
    settings: {{after_always: false}}
  outer:
    steps: [workflow: inner, own]
    overrides:
      included: {{after_always: true}}
"
    );
    assert_after_hooks(&failing, true, false);
}

#[test]
fn outermost_override_wins_in_nested_includes() {
    let yaml = format!(
        "{PRINTING_STEPS}
workflows:
  inner:
    steps: [included]
    overrides:
      included: {{env: {{GLOBAL: inner, SHARED: inner, INNER: inner}}}}
  middle:
    steps: [workflow: inner]
    env: {{OUTER: middle}}
    overrides:
      included: {{env: {{GLOBAL: middle, SHARED: middle}}}}
  outer:
    steps: [workflow: middle, own]
    overrides:
      included: {{env: {{SHARED: outer}}}}
"
    );

    assert_environments(&OuterRun::of(&yaml), "middle|outer|inner|", "|||");
}

#[test]
fn overrides_of_one_run_do_not_reach_the_next_run_of_the_same_runner() {
    let folder = TempDir::new().unwrap();
    let yaml = format!(
        "{PRINTING_STEPS}
workflows:
  inner:
    steps: [included]
  outer:
    steps: [workflow: inner]
    overrides:
      included: {{env: {{SHARED: override}}}}
"
    );
    for kind in [ALL_RUNNERS[0], ALL_RUNNERS[1]] {
        let config = OuterRun::of(&yaml).config(&folder, kind);
        let steps = resolved_steps(&config);
        let mut runner = WorkflowRunner::new(&config, steps);
        for (workflow, expected) in [("outer", "|override||"), ("inner", "|||")] {
            let result = runner
                .run(&RunContext {
                    options: &RunOptions {
                        workflow: Some(workflow.to_string()),
                        ..Default::default()
                    },
                    interpolation: &InterpolationContext::new(),
                    project_root: folder.path(),
                    base_env: &HashMap::new(),
                    process_env: &HashMap::new(),
                })
                .unwrap();
            assert!(result.success, "{kind:?}");
            assert_eq!(
                fs::read_to_string(folder.path().join("included")).unwrap(),
                expected,
                "{kind:?} {workflow}"
            );
        }
    }
}
