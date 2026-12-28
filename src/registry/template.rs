//! Template schema definitions.
//!
//! Templates are reusable step definitions that can be referenced
//! from configuration files.

use crate::checks::{ChangeKind, Check, SatisfactionCondition};
use crate::config::StepResultKeyConfig;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// A reusable step template.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Template {
    /// Template name (must be unique within source)
    pub name: String,

    /// Human-readable description
    pub description: String,

    /// Category for organization (e.g., "ruby", "node", "common")
    pub category: String,

    /// Semantic version
    #[serde(default = "default_version")]
    pub version: String,

    /// Minimum Bivvy version required
    pub min_bivvy_version: Option<String>,

    /// Platforms this template supports
    #[serde(default = "default_platforms")]
    pub platforms: Vec<Platform>,

    /// Detection rules to suggest this template
    #[serde(default)]
    pub detects: Vec<Detection>,

    /// Detector references for this template (additive alongside `detects`).
    ///
    /// Each entry is a dot-notation reference to a detector facet defined in
    /// `templates/detectors.yml` (e.g., `"rails.files.application_file"`).
    #[serde(default)]
    pub detectors: Vec<String>,

    /// Input contracts for this template
    #[serde(default)]
    pub inputs: HashMap<String, TemplateInput>,

    /// The step configuration this template provides
    pub step: TemplateStep,

    /// Environment impact after this step runs
    pub environment_impact: Option<EnvironmentImpact>,
}

fn default_version() -> String {
    "1.0.0".to_string()
}

fn default_platforms() -> Vec<Platform> {
    vec![Platform::MacOS, Platform::Linux, Platform::Windows]
}

/// Supported platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    MacOS,
    Linux,
    Windows,
}

impl Platform {
    /// Check if current platform matches.
    pub fn is_current(&self) -> bool {
        match self {
            Platform::MacOS => cfg!(target_os = "macos"),
            Platform::Linux => cfg!(target_os = "linux"),
            Platform::Windows => cfg!(target_os = "windows"),
        }
    }
}

/// Detection rule for auto-suggesting templates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Detection {
    /// File that indicates this template applies
    pub file: Option<String>,

    /// Command that must succeed (exit 0)
    pub command: Option<String>,
}

/// Template input contract for parameterized templates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateInput {
    /// Human-readable description
    pub description: String,

    /// Input type
    #[serde(rename = "type")]
    pub input_type: InputType,

    /// Whether this input is required
    #[serde(default)]
    pub required: bool,

    /// Default value if not provided
    pub default: Option<serde_yaml::Value>,

    /// Valid values for enum type
    #[serde(default)]
    pub values: Vec<String>,

    /// A value to show users who have to set this input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub example: Option<String>,

    /// Interactive prompt definition for this input.
    /// When present, the template automatically prompts for this input
    /// if it wasn't provided statically via `inputs:` in the config.
    #[serde(default)]
    pub prompt: Option<TemplateInputPrompt>,
}

/// Prompt definition embedded in a template input.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateInputPrompt {
    /// Question to display
    pub question: String,

    /// Prompt type: select, input, confirm, multiselect
    #[serde(rename = "type")]
    pub prompt_type: crate::config::schema::PromptType,

    /// Options for select/multiselect
    #[serde(default)]
    pub options: Vec<crate::config::schema::PromptOption>,
}

impl Template {
    /// Return the value of every input that `provided` or the input's default gives.
    pub fn input_values(
        &self,
        provided: &HashMap<String, serde_yaml::Value>,
    ) -> HashMap<String, String> {
        self.inputs
            .iter()
            .filter_map(|(name, input)| {
                let value = input.effective_value(provided.get(name))?;
                let value = yaml_value_to_string(value);
                let value = match input.input_type {
                    InputType::Path => normalize_path(&value),
                    _ => value,
                };
                Some((name.clone(), value))
            })
            .collect()
    }

    /// Return the comments that `bivvy init` and `bivvy add` write under a step with
    /// this template: the first line of its command and the inputs the step still has to
    /// set.
    pub fn config_comments(&self) -> String {
        let command = self
            .step
            .command
            .iter()
            .map(|command| format!("command: {}", first_line_and_count(command)));
        command
            .chain(self.input_hints())
            .map(|comment| format!("    # {comment}\n"))
            .collect()
    }

    fn is_unusable_path(&self, name: &str, value: &serde_yaml::Value) -> bool {
        self.inputs.get(name).is_some_and(|input| {
            input.input_type == InputType::Path && input.validate(name, Some(value)).is_err()
        })
    }

    /// Return a line for each input that a step has to set before it can run.
    pub fn input_hints(&self) -> Vec<String> {
        let inputs: BTreeMap<_, _> = self.inputs.iter().collect();
        inputs
            .into_iter()
            .filter(|(_, input)| input.must_be_set())
            .filter_map(|(name, input)| {
                let line = input.how_to_set(name)?;
                Some(format!("Needed, with your own value: {line}"))
            })
            .collect()
    }

    /// Return the template's step with input values filled in where no command runs:
    /// in the targets of its checks and in `input_files`. A path that can't be used is
    /// left out.
    pub fn step_with_inputs(&self, provided: &HashMap<String, serde_yaml::Value>) -> TemplateStep {
        let mut usable = provided.clone();
        usable.retain(|name, value| !self.is_unusable_path(name, value));
        let values = self.input_values(&usable);
        let mut step = self.step.clone();
        let conditions = step.satisfied_when.iter_mut().flatten();
        let in_conditions = conditions.filter_map(|condition| match condition {
            SatisfactionCondition::Check(check) => Some(check),
            SatisfactionCondition::Ref { .. } => None,
        });
        in_conditions
            .chain(&mut step.check)
            .chain(step.checks.iter_mut().flatten())
            .chain(&mut step.precondition)
            .for_each(|check| fill_targets(check, &values));
        for pattern in step.input_files.iter_mut().flatten() {
            *pattern = fill_inputs(pattern, &values);
        }
        step
    }
}

fn first_line_and_count(command: &str) -> String {
    let mut lines = command.trim().lines();
    let first = lines.next().unwrap_or_default().trim_end();
    match lines.count() {
        0 => first.to_string(),
        1 => format!("{first} (and 1 more line)"),
        more => format!("{first} (and {more} more lines)"),
    }
}

fn fill_targets(check: &mut Check, values: &HashMap<String, String>) {
    match check {
        Check::Presence {
            target: Some(target),
            ..
        } => *target = fill_inputs(target, values),
        Check::Change { target, kind, .. } if *kind != ChangeKind::Command => {
            *target = fill_inputs(target, values);
        }
        Check::All { checks, .. } | Check::Any { checks, .. } => {
            for check in checks {
                fill_targets(check, values);
            }
        }
        Check::Presence { .. } | Check::Change { .. } | Check::Execution { .. } => {}
    }
}

fn fill_inputs(text: &str, values: &HashMap<String, String>) -> String {
    values
        .iter()
        .fold(text.to_string(), |filled, (name, value)| {
            filled.replace(&format!("${{{name}}}"), value)
        })
}

fn yaml_value_to_string(value: &serde_yaml::Value) -> String {
    match value {
        serde_yaml::Value::String(s) => s.clone(),
        serde_yaml::Value::Bool(b) => b.to_string(),
        serde_yaml::Value::Number(n) => n.to_string(),
        other => format!("{:?}", other),
    }
}

fn normalize_path(path: &str) -> String {
    let path = path.trim().replace('\\', "/");
    let names: Vec<&str> = path
        .split('/')
        .filter(|name| !name.is_empty() && *name != ".")
        .collect();
    names.join("/")
}

fn is_path_inside_project(path: &str) -> bool {
    let normalized = path.trim().replace('\\', "/");
    let path = normalize_path(path);
    let names: Vec<&str> = path.split('/').collect();
    !path.is_empty()
        && !normalized.starts_with(['/', '~', '!'])
        && !names.contains(&"..")
        && !normalized.contains(['*', '?', '[', ']', '{', '}', ':'])
}

impl TemplateInput {
    /// Return whether a step has to set this input itself: it is required, has no
    /// default, and nobody is asked for it.
    pub fn must_be_set(&self) -> bool {
        self.required && self.default.is_none() && self.prompt.is_none()
    }

    /// Return how to set this input called `name`, when it has an example.
    pub fn how_to_set(&self, name: &str) -> Option<String> {
        let example = self.example.as_ref()?;
        Some(format!("inputs: {{ {name}: {example} }}"))
    }

    /// Validate a provided value against this input contract.
    pub fn validate(&self, name: &str, value: Option<&serde_yaml::Value>) -> Result<(), String> {
        match value {
            None => {
                if self.required && self.default.is_none() {
                    Err(format!("Required input '{}' is missing", name))
                } else {
                    Ok(())
                }
            }
            Some(v) => self.validate_type(name, v),
        }
    }

    fn validate_type(&self, name: &str, value: &serde_yaml::Value) -> Result<(), String> {
        match self.input_type {
            InputType::String => {
                if !value.is_string() {
                    return Err(format!("Input '{}' must be a string", name));
                }
            }
            InputType::Number => {
                if !value.is_number() {
                    return Err(format!("Input '{}' must be a number", name));
                }
            }
            InputType::Path => {
                if !value.as_str().is_some_and(is_path_inside_project) {
                    return Err(format!(
                        "Input '{}' must be the path of a file or folder inside the project",
                        name
                    ));
                }
            }
            InputType::Boolean => {
                if !value.is_bool() {
                    return Err(format!("Input '{}' must be a boolean", name));
                }
            }
            InputType::Enum => {
                let s = value
                    .as_str()
                    .ok_or_else(|| format!("Input '{}' must be a string (enum)", name))?;
                if !self.values.contains(&s.to_string()) {
                    return Err(format!(
                        "Input '{}' must be one of: {}",
                        name,
                        self.values.join(", ")
                    ));
                }
            }
        }
        Ok(())
    }

    /// Get effective value (provided or default).
    pub fn effective_value<'a>(
        &'a self,
        provided: Option<&'a serde_yaml::Value>,
    ) -> Option<&'a serde_yaml::Value> {
        provided.or(self.default.as_ref())
    }
}

/// Types of template inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputType {
    String,
    Number,
    Boolean,
    Enum,
    /// The path of a file or folder inside the project, relative to it.
    Path,
}

/// Step configuration provided by a template.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TemplateStep {
    /// Step title (supports interpolation)
    pub title: Option<String>,

    /// Step description
    pub description: Option<String>,

    /// Command to execute
    pub command: Option<String>,

    /// Environment variables
    #[serde(default)]
    pub env: HashMap<String, String>,

    /// System-level prerequisites this template's step requires.
    #[serde(default)]
    pub requires: Vec<String>,

    /// Single check for work that is already done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<Check>,

    /// Several checks that all have to pass.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<Check>>,

    /// Conditions under which the step's purpose is already fulfilled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub satisfied_when: Option<Vec<SatisfactionCondition>>,

    /// Check that must pass before the step may run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precondition: Option<Check>,

    /// Patterns for the files the step depends on.
    #[serde(skip_serializing_if = "Option::is_none", alias = "input_globs")]
    pub input_files: Option<Vec<String>>,

    /// Environment variables and commands that identify the step's result.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_key: Option<StepResultKeyConfig>,

    /// Steps that must have passed before the step may run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_passed: Option<Vec<String>>,

    /// Whether the step always runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,

    /// How long a recorded pass can be used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rerun_window: Option<String>,
}

/// Environment impact after a step runs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvironmentImpact {
    /// Whether this step modifies PATH
    #[serde(default)]
    pub modifies_path: bool,

    /// Shell config files that may be modified
    #[serde(default)]
    pub shell_files: Vec<String>,

    /// Paths that will be added to PATH
    #[serde(default)]
    pub path_additions: Vec<String>,

    /// Note to display to user
    pub note: Option<String>,
}

/// Source of a template (for priority ordering).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TemplateSource {
    /// Project-local templates (.bivvy/templates/)
    Project,
    /// User-local templates (~/.bivvy/templates/)
    User,
    /// Remote templates (URL-based)
    Remote {
        /// Priority for remote sources (lower is higher priority)
        priority: u32,
    },
    /// Built-in templates (embedded in binary)
    Builtin,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template_with_command(command: &str) -> Template {
        let yaml = "name: test\ndescription: Test\ncategory: common\nstep: {}\n";
        let mut template: Template = serde_yaml::from_str(yaml).unwrap();
        template.step.command = Some(command.to_string());
        template
    }

    #[test]
    fn config_comments_show_only_the_first_line_of_a_command() {
        for (command, comment) in [
            ("make", "    # command: make\n"),
            ("make\n", "    # command: make\n"),
            (
                "make\nmake install",
                "    # command: make (and 1 more line)\n",
            ),
            (
                "\nset -e\n\nmake\nmake install\n",
                "    # command: set -e (and 3 more lines)\n",
            ),
        ] {
            let template = template_with_command(command);
            assert_eq!(template.config_comments(), comment, "{command:?}");
        }
    }

    #[test]
    fn parse_minimal_template() {
        let yaml = r#"
name: test
description: "A test template"
category: common
step:
  command: "echo test"
"#;
        let template: Template = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(template.name, "test");
        assert_eq!(template.version, "1.0.0");
        assert_eq!(template.platforms.len(), 3);
    }

    #[test]
    fn parse_full_template() {
        let yaml = r#"
name: yarn
description: "Install Node.js dependencies using Yarn"
category: node
version: "2.0.0"
platforms: [macos, linux]
detectors: [yarn-lockfile.file]
step:
  title: "Install Node dependencies"
  command: "yarn install"
  env:
    NODE_ENV: development
environment_impact:
  path_additions:
    - "./node_modules/.bin"
  note: "Node binaries are available in node_modules/.bin"
"#;
        let template: Template = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(template.name, "yarn");
        assert_eq!(template.version, "2.0.0");
        assert_eq!(template.platforms.len(), 2);
        assert_eq!(template.detectors.len(), 1);
        assert!(template
            .detectors
            .contains(&"yarn-lockfile.file".to_string()));
        assert!(template.step.command.is_some());
    }

    #[test]
    fn platform_is_current_matches() {
        let platforms = [Platform::MacOS, Platform::Linux, Platform::Windows];
        assert!(platforms.iter().any(|p| p.is_current()));
    }

    #[test]
    fn template_source_ordering() {
        assert!(TemplateSource::Project < TemplateSource::User);
        assert!(TemplateSource::User < TemplateSource::Remote { priority: 10 });
        assert!(TemplateSource::Remote { priority: 10 } < TemplateSource::Builtin);
    }

    #[test]
    fn parse_template_with_inputs() {
        let yaml = r#"
name: database-setup
description: "Setup database"
category: common
inputs:
  database_name:
    description: "Name of the database"
    type: string
    required: true
  environment:
    description: "Target environment"
    type: enum
    values: [development, test, staging]
    default: development
step:
  command: "rails db:setup"
"#;
        let template: Template = serde_yaml::from_str(yaml).unwrap();
        assert!(template.inputs.contains_key("database_name"));
        assert!(template.inputs["database_name"].required);
        assert_eq!(template.inputs["environment"].values.len(), 3);
    }

    #[test]
    fn validate_required_input_missing() {
        let input = TemplateInput {
            description: "test".to_string(),
            input_type: InputType::String,
            required: true,
            default: None,
            values: vec![],
            prompt: None,
            example: None,
        };
        assert!(input.validate("test", None).is_err());
    }

    #[test]
    fn validate_required_input_with_default() {
        let input = TemplateInput {
            description: "test".to_string(),
            input_type: InputType::String,
            required: true,
            default: Some(serde_yaml::Value::String("default".to_string())),
            values: vec![],
            prompt: None,
            example: None,
        };
        assert!(input.validate("test", None).is_ok());
    }

    #[test]
    fn validate_string_type() {
        let input = TemplateInput {
            description: "test".to_string(),
            input_type: InputType::String,
            required: false,
            default: None,
            values: vec![],
            prompt: None,
            example: None,
        };

        let valid = serde_yaml::Value::String("hello".to_string());
        let invalid = serde_yaml::Value::Number(42.into());

        assert!(input.validate("test", Some(&valid)).is_ok());
        assert!(input.validate("test", Some(&invalid)).is_err());
    }

    #[test]
    fn validate_boolean_type() {
        let input = TemplateInput {
            description: "test".to_string(),
            input_type: InputType::Boolean,
            required: false,
            default: None,
            values: vec![],
            prompt: None,
            example: None,
        };

        let valid = serde_yaml::Value::Bool(true);
        let invalid = serde_yaml::Value::String("true".to_string());

        assert!(input.validate("test", Some(&valid)).is_ok());
        assert!(input.validate("test", Some(&invalid)).is_err());
    }

    #[test]
    fn validate_enum_type() {
        let input = TemplateInput {
            description: "test".to_string(),
            input_type: InputType::Enum,
            required: false,
            default: None,
            values: vec!["a".to_string(), "b".to_string()],
            prompt: None,
            example: None,
        };

        let valid = serde_yaml::Value::String("a".to_string());
        let invalid = serde_yaml::Value::String("c".to_string());

        assert!(input.validate("test", Some(&valid)).is_ok());
        assert!(input.validate("test", Some(&invalid)).is_err());
    }

    #[test]
    fn effective_value_prefers_provided() {
        let input = TemplateInput {
            description: "test".to_string(),
            input_type: InputType::String,
            required: false,
            default: Some(serde_yaml::Value::String("default".to_string())),
            values: vec![],
            prompt: None,
            example: None,
        };

        let provided = serde_yaml::Value::String("provided".to_string());
        assert_eq!(
            input.effective_value(Some(&provided)).unwrap().as_str(),
            Some("provided")
        );
        assert_eq!(
            input.effective_value(None).unwrap().as_str(),
            Some("default")
        );
    }

    #[test]
    fn template_step_requires_parses() {
        let yaml = r#"
name: bundler
description: "Install Ruby dependencies"
category: ruby
step:
  command: "bundle install"
  requires:
    - ruby
"#;
        let template: Template = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(template.step.requires, vec!["ruby"]);
    }

    #[test]
    fn template_step_requires_defaults_empty() {
        let yaml = r#"
name: test
description: "A test template"
category: common
step:
  command: "echo test"
"#;
        let template: Template = serde_yaml::from_str(yaml).unwrap();
        assert!(template.step.requires.is_empty());
    }

    #[test]
    fn path_input_has_to_be_inside_the_project() {
        let input: TemplateInput =
            serde_yaml::from_str("{description: Output, type: path, required: true}").unwrap();
        let check = |path: &str| input.validate("output", Some(&serde_yaml::Value::from(path)));

        for path in [
            "dist",
            "apps/web/dist",
            "./dist/",
            "dist/index.html",
            ".next",
        ] {
            assert!(check(path).is_ok(), "{path}");
        }
        for path in [
            "",
            " ",
            ".",
            "./",
            "/dist",
            "~/dist",
            "../dist",
            "a/../../b",
            "dist/*",
            "C:\\dist",
            "!dist",
        ] {
            assert_eq!(
                check(path),
                Err(
                    "Input 'output' must be the path of a file or folder inside the project"
                        .to_string()
                ),
                "{path}"
            );
        }
        assert!(input.must_be_set());
    }

    #[test]
    fn inputs_are_filled_in_where_no_command_runs() {
        let template: Template = serde_yaml::from_str(
            r#"
name: demo
description: Demo
category: common
inputs:
  output: {description: Output, type: path, required: true}
step:
  command: "make ${output}"
  input_files: ["!${output}/**", "${other}"]
  precondition: {type: change, target: "${output}"}
  satisfied_when: [{ref: done}, {type: presence, target: "${output}"}]
  checks:
    - {type: any, checks: [{type: presence, target: "${output}/a"}]}
    - {type: execution, command: "test -d ${output}"}
"#,
        )
        .unwrap();
        let provided = HashMap::from([("output".to_string(), "dist".into())]);

        let step = serde_yaml::to_value(template.step_with_inputs(&provided)).unwrap();

        assert_eq!(step["command"], "make ${output}");
        assert_eq!(step["input_files"][0], "!dist/**");
        assert_eq!(step["input_files"][1], "${other}");
        assert_eq!(step["precondition"]["target"], "dist");
        assert_eq!(step["satisfied_when"][1]["target"], "dist");
        assert_eq!(step["checks"][0]["checks"][0]["target"], "dist/a");
        assert_eq!(step["checks"][1]["command"], "test -d ${output}");
    }
}
