//! Tests that hold for the conditions written in every built-in template.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use bivvy::checks::{ChangeKind, Check, PresenceKind, SatisfactionCondition};
use bivvy::config::interpolation::{parse_interpolation, InterpolationContext, Segment};
use bivvy::config::{StateSettings, StepConfig};
use bivvy::registry::template::Template;
use bivvy::state::{FingerprintOutcome, FingerprintRequest, KeyComputeInputs, ProjectScans};
use bivvy::steps::ResolvedStep;
use serde_yaml::Value;
use tempfile::TempDir;

use crate::builtin_installs_test::INSTALLS;
use crate::builtin_template_fields_test::deciding_fields;

const BUILDS: [&str; 8] = [
    "cargo-build",
    "vite-build",
    "nextjs-build",
    "remix-build",
    "cdk-synth",
    "spring-boot-build",
    "turbo-build",
    "nx-build",
];

struct Builtin {
    label: String,
    written: Value,
    template: Template,
}

impl Builtin {
    fn step(&self) -> ResolvedStep {
        let config = StepConfig::default();
        ResolvedStep::from_template("step", &self.template, &config, &HashMap::new(), None)
    }

    fn step_config(&self) -> StepConfig {
        serde_yaml::from_value(self.written["step"].clone()).unwrap()
    }

    fn conditions(&self) -> Vec<Check> {
        let step = self.step_config();
        let mut checks: Vec<Check> = serde_yaml::from_value::<Vec<Check>>(
            self.written["step"]
                .get("checks")
                .cloned()
                .unwrap_or_else(|| Value::Sequence(Vec::new())),
        )
        .unwrap();
        checks.extend(step.execution.check);
        let satisfied_when: Vec<SatisfactionCondition> = self.written["step"]
            .get("satisfied_when")
            .cloned()
            .map(|written| serde_yaml::from_value(written).unwrap())
            .unwrap_or_default();
        checks.extend(
            satisfied_when
                .into_iter()
                .filter_map(|condition| match condition {
                    SatisfactionCondition::Check(check) => Some(check),
                    SatisfactionCondition::Ref { .. } => None,
                }),
        );
        checks.iter().flat_map(leaves).collect()
    }

    fn all_checks(&self) -> Vec<Check> {
        let precondition = self.step_config().execution.precondition;
        let mut checks = self.conditions();
        checks.extend(precondition.iter().flat_map(leaves));
        checks
    }
}

fn leaves(check: &Check) -> Vec<Check> {
    match check {
        Check::All { checks, .. } | Check::Any { checks, .. } => {
            checks.iter().flat_map(leaves).collect()
        }
        _ => vec![check.clone()],
    }
}

fn template_files(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            template_files(&path, found);
        } else {
            found.push(path);
        }
    }
}

fn builtins() -> Vec<Builtin> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates/steps");
    let mut files = Vec::new();
    template_files(&folder, &mut files);
    files.sort();
    assert!(files.len() > 90, "{} templates", files.len());
    files
        .iter()
        .map(|file| {
            let content = fs::read_to_string(file).unwrap();
            let label = file.strip_prefix(&folder).unwrap().with_extension("");
            Builtin {
                label: label.display().to_string(),
                written: serde_yaml::from_str(&content).unwrap(),
                template: serde_yaml::from_str(&content).unwrap(),
            }
        })
        .collect()
}

fn builtin(name: &str) -> Builtin {
    builtins()
        .into_iter()
        .find(|builtin| builtin.template.name == name)
        .unwrap_or_else(|| panic!("no template called {name}"))
}

fn keys(value: &Value) -> Vec<&str> {
    let mapping = value.as_mapping().unwrap();
    mapping.keys().map(|key| key.as_str().unwrap()).collect()
}

fn report(problems: Vec<String>) {
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn every_field_in_a_builtin_template_is_used() {
    let mut problems = Vec::new();
    for builtin in builtins() {
        let label = &builtin.label;
        let understood = serde_yaml::to_value(&builtin.template).unwrap();
        for field in keys(&builtin.written) {
            if understood.get(field).is_none() {
                problems.push(format!("{label}: {field} is ignored"));
            }
        }
        for field in keys(&builtin.written["step"]) {
            if field != "requires" && understood["step"].get(field).is_none() {
                problems.push(format!("{label}: step.{field} is ignored"));
            }
        }
        let direct = builtin.step_config();
        for field in direct.unknown_field_keys() {
            problems.push(format!("{label}: step.{field} is not a step field"));
        }
        let direct = deciding_fields(&ResolvedStep::from_config("step", &direct, None));
        let resolved = deciding_fields(&builtin.step());
        for (field, expected) in &direct {
            if resolved[field] != *expected {
                problems.push(format!("{label}: {field} has no effect"));
            }
        }
    }
    report(problems);
}

fn shell_problem(command: &str) -> Option<String> {
    let checked = Command::new("sh")
        .args(["-n", "-c", command])
        .output()
        .unwrap();
    (!checked.status.success()).then(|| String::from_utf8_lossy(&checked.stderr).into_owned())
}

#[test]
fn template_check_commands_are_valid_shell() {
    let mut problems = Vec::new();
    for builtin in builtins() {
        for check in builtin.all_checks() {
            let command = match &check {
                Check::Execution { command, .. } => Some(command),
                Check::Presence { command, .. } => command.as_ref(),
                _ => None,
            };
            if let Some(problem) = command.and_then(|command| shell_problem(command)) {
                problems.push(format!("{}: {command:?}: {problem}", builtin.label));
            }
        }
    }
    report(problems);
}

fn step_precondition_targets(builtin: &Builtin) -> Vec<String> {
    let precondition = builtin.step_config().execution.precondition;
    let checks = precondition.iter().flat_map(leaves);
    checks
        .filter_map(|check| match check {
            Check::Presence { target, .. } => target,
            _ => None,
        })
        .collect()
}

#[test]
fn template_folder_targets_set_kind_file() {
    let mut problems = Vec::new();
    for builtin in builtins() {
        for check in builtin.all_checks() {
            if let Check::Presence {
                target: Some(target),
                kind,
                ..
            } = check
            {
                let is_precondition = step_precondition_targets(&builtin).contains(&target);
                let states_its_kind = is_precondition && kind.is_some();
                if kind != Some(PresenceKind::File) && !states_its_kind {
                    problems.push(format!("{}: {target} has kind {kind:?}", builtin.label));
                }
            }
        }
    }
    report(problems);
}

fn change_targets(builtin: &Builtin) -> Vec<(String, ChangeKind)> {
    let checks = builtin.all_checks().into_iter();
    checks
        .filter_map(|check| match check {
            Check::Change { target, kind, .. } => Some((target, kind)),
            _ => None,
        })
        .collect()
}

#[test]
fn wildcard_change_targets_set_kind_glob() {
    let mut problems = Vec::new();
    for builtin in builtins() {
        for (target, kind) in change_targets(&builtin) {
            if target.contains('*') && kind != ChangeKind::Glob {
                problems.push(format!("{}: {target}", builtin.label));
            }
        }
    }
    report(problems);
}

#[test]
fn change_checks_never_point_at_a_folder() {
    const FILES_WITHOUT_EXTENSION: [&str; 3] = ["Gemfile", "Brewfile", "Dockerfile"];
    let mut problems = Vec::new();
    for builtin in builtins() {
        for (target, kind) in change_targets(&builtin) {
            let name = target.rsplit('/').next().unwrap();
            let names_a_file = name.contains('.') || FILES_WITHOUT_EXTENSION.contains(&name);
            if kind == ChangeKind::File && !names_a_file {
                problems.push(format!("{}: {target}", builtin.label));
            }
        }
    }
    report(problems);
}

#[test]
fn no_build_template_uses_force() {
    for name in BUILDS {
        let builtin = builtin(name);
        assert!(!builtin.step().behavior.force, "{name}");
        assert!(builtin.written["step"].get("force").is_none(), "{name}");
    }
}

#[test]
fn build_templates_check_their_output_and_their_own_inputs() {
    let mut problems = Vec::new();
    for name in BUILDS {
        let builtin = builtin(name);
        let is_expected = matches!(
            builtin.conditions().as_slice(),
            [
                Check::Presence { .. },
                Check::Change { target, kind: ChangeKind::File, .. }
            ] if target == "."
        );
        if !is_expected {
            problems.push(format!("{name}: {:?}", builtin.conditions()));
        }
        let inputs = builtin.step().execution.input_files;
        if inputs.is_empty() || !inputs.iter().all(|pattern| pattern.starts_with('!')) {
            problems.push(format!("{name}: input_files {inputs:?}"));
        }
    }
    report(problems);
}

const INSTALLED_FILES: [&str; 14] = [
    "node_modules/x/package.json",
    "node_modules/x/.npmrc",
    "packages/a/node_modules/x/package.json",
    "deps/x/mix.exs",
    "deps/x/mix.lock",
    ".terraform/modules/x/main.tf",
    ".terraform/modules/x/extra.tf.json",
    ".venv/lib/x/pyproject.toml",
    "vendor/x/go.mod",
    "target/classes/META-INF/maven/x/pom.xml",
    "build/tmp/x/build.gradle",
    ".dart_tool/x/pubspec.yaml",
    "app/obj/x.csproj.nuget.g.props",
    "app/bin/x/packages.lock.json",
];

fn selected_files(project_root: &Path, input_files: &[String]) -> Vec<String> {
    let step = ResolvedStep::from_config("inputs", &StepConfig::default(), None);
    let outcome = ProjectScans::new(project_root).fingerprint(&FingerprintRequest {
        key: KeyComputeInputs {
            step: &step,
            input_files,
            declared_inputs: None,
            state_settings: &StateSettings::default(),
            project_root,
            interpolation: &InterpolationContext::new(),
            step_base_env: &HashMap::new(),
            process_env: &HashMap::new(),
            workflow_name: None,
            active_environment: None,
            platform_override: None,
        },
        tools: &BTreeMap::new(),
    });
    match outcome {
        FingerprintOutcome::Known { file_hashes, .. } => file_hashes.into_keys().collect(),
        FingerprintOutcome::Unknown { reason } => panic!("the inputs are unknown: {reason}"),
    }
}

#[test]
fn install_templates_declare_their_inputs() {
    let mut problems = Vec::new();
    for install in &INSTALLS {
        let builtin = builtin(install.template);
        let inputs = builtin.step().execution.input_files;
        let project = TempDir::new().unwrap();
        for path in install
            .relevant
            .iter()
            .chain(&["README.md", "src/app.txt"])
            .chain(&INSTALLED_FILES)
        {
            let file = project.path().join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "content").unwrap();
        }

        let selected = selected_files(project.path(), &inputs);

        let mut expected: Vec<&str> = install.relevant.to_vec();
        expected.sort_unstable();
        if selected != expected {
            problems.push(format!(
                "{}: {selected:?}, not {expected:?}",
                install.template
            ));
        }
        for (target, _) in change_targets(&builtin) {
            if expected.contains(&target.as_str()) {
                problems.push(format!("{}: {target} is listed twice", install.template));
            }
        }
    }
    report(problems);
}

#[test]
fn output_dependent_templates_declare_satisfaction() {
    let mut problems = Vec::new();
    for builtin in builtins() {
        let step = builtin.step();
        let verifies_state = builtin
            .conditions()
            .iter()
            .any(|check| matches!(check, Check::Presence { .. } | Check::Execution { .. }));
        let follows_the_package_list = step
            .execution
            .result_key
            .as_ref()
            .is_some_and(|key| !key.files && !key.commands.is_empty());
        if !step.behavior.force && !verifies_state && !follows_the_package_list {
            problems.push(format!(
                "{} neither verifies its work nor always runs",
                builtin.label
            ));
        }
        if step.behavior.force && !builtin.conditions().is_empty() {
            problems.push(format!(
                "{} always runs, so its checks have no use",
                builtin.label
            ));
        }
    }
    report(problems);
}

#[test]
fn system_package_templates_never_force_sudo() {
    for name in [
        "apt-install",
        "yum-install",
        "pacman-install",
        "choco-install",
        "scoop-install",
    ] {
        let step = builtin(name).step();
        assert!(!step.behavior.force, "{name}");
        let key = step
            .execution
            .result_key
            .unwrap_or_else(|| panic!("{name} has no result_key"));
        assert!(!key.files, "{name}");
        assert_eq!(key.commands.len(), 1, "{name}");
    }
}

#[test]
fn only_laravel_setup_decides_with_satisfied_when() {
    let deciding: Vec<String> = builtins()
        .iter()
        .filter(|builtin| builtin.written["step"].get("satisfied_when").is_some())
        .map(|builtin| builtin.label.clone())
        .collect();
    assert_eq!(deciding, ["php/laravel-setup"]);
}

#[test]
fn installed_tools_are_not_checked_by_any_version() {
    for (name, wrong) in [
        ("mise-tools", "mise current"),
        ("asdf-tools", "asdf current"),
        ("fnm-setup", "fnm current"),
        ("fnm-node", "fnm current"),
        ("volta-node", "node --version"),
        ("nvm-node", "node --version"),
        ("brew-elixir", "elixir --version"),
        ("brew-go", "go version"),
        ("brew-node", "node --version"),
        ("brew-php", "php --version"),
        ("brew-python", "python3 --version"),
        ("brew-ruby", "ruby --version"),
    ] {
        let conditions = format!("{:?}", builtin(name).conditions());
        assert!(!conditions.contains(wrong), "{name}: {conditions}");
    }
}

#[test]
fn lint_reports_a_plain_presence_target_in_a_project_and_in_its_template() {
    use crate::support::{bivvy_cmd, combined_output, write_project};

    let temp = TempDir::new().unwrap();
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    write_project(
        &project,
        "app_name: demo\nsteps:\n  direct: {command: make, check: {type: presence, target: node_modules}}\n  templated: {template: demo}\nworkflows:\n  default:\n    steps: [direct, templated]\n",
    );
    let templates = project.join(".bivvy/templates/steps");
    fs::create_dir_all(&templates).unwrap();
    let demo = BTreeMap::from([
        ("name", "demo"),
        ("description", "Demo"),
        ("category", "project"),
    ]);
    let demo = serde_yaml::to_string(&demo).unwrap()
        + "step: {command: make, check: {type: presence, target: vendor}}\n";
    fs::write(templates.join("demo.yml"), demo).unwrap();

    let output = bivvy_cmd(&project, &home).arg("lint").output().unwrap();

    let printed = combined_output(&output);
    let printed = printed.split_whitespace().collect::<Vec<_>>().join(" ");
    for (step, target) in [("direct", "node_modules"), ("templated", "vendor")] {
        let warning = format!("Step '{step}' check looks for a program called '{target}'. Add kind: file if it is a file or folder, or kind: binary if it is a program");
        assert!(printed.contains(&warning), "{printed}");
    }
    assert_eq!(output.status.code(), Some(0), "{printed}");
}

#[test]
fn template_commands_only_use_variables_the_template_declares() {
    let mut problems = Vec::new();
    for builtin in builtins() {
        let command = builtin.template.step.command.clone().unwrap_or_default();
        for segment in parse_interpolation(&command) {
            if let Segment::Variable(name) = segment {
                if !builtin.template.inputs.contains_key(&name) {
                    problems.push(format!("{}: {name}", builtin.label));
                }
            }
        }
    }
    report(problems);
}
