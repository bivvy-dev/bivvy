//! Config command implementation.
//!
//! The `bivvy config` command shows resolved configuration.

use std::path::{Path, PathBuf};

use crate::cli::args::ConfigArgs;
use crate::config::{load_config_file, ConfigPaths, RemoteTrust};
use crate::error::{BivvyError, Result};
use crate::ui::{OutputMode, UserInterface};

use super::dispatcher::{Command, CommandResult};
use super::remote_config::load_merged_config_trusted;

/// The config command implementation.
pub struct ConfigCommand {
    project_root: PathBuf,
    args: ConfigArgs,
    config_override: Option<PathBuf>,
    remote_trust: RemoteTrust,
}

impl ConfigCommand {
    /// Create a new config command.
    pub fn new(project_root: &Path, args: ConfigArgs) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            args,
            config_override: None,
            remote_trust: RemoteTrust::default(),
        }
    }

    /// Set an override config path.
    pub fn with_config_override(mut self, config_override: Option<PathBuf>) -> Self {
        self.config_override = config_override;
        self
    }

    /// Set how remote `extends:` URLs that are not yet trusted are handled.
    pub fn with_remote_trust(mut self, remote_trust: RemoteTrust) -> Self {
        self.remote_trust = remote_trust;
        self
    }

    fn load_merged(&self, ui: &mut dyn UserInterface) -> Result<crate::config::BivvyConfig> {
        let trust = self
            .remote_trust
            .without_prompt_when(self.args.json || !ui.is_interactive());
        load_merged_config_trusted(&self.project_root, &trust, ui, !self.args.json)
    }

    /// Get the project root path.
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// Get the command arguments.
    pub fn args(&self) -> &ConfigArgs {
        &self.args
    }
}

impl Command for ConfigCommand {
    fn execute(&self, ui: &mut dyn UserInterface) -> Result<CommandResult> {
        let paths = ConfigPaths::discover(&self.project_root);

        let config = if let Some(ref override_path) = self.config_override {
            load_config_file(override_path)?
        } else if self.args.merged {
            match self.load_merged(ui) {
                Ok(c) => c,
                Err(BivvyError::ConfigNotFound { .. }) => {
                    ui.error("No configuration found. Run 'bivvy init' first.");
                    return Ok(CommandResult::failure(2));
                }
                Err(e) => return Err(e),
            }
        } else {
            match &paths.project {
                Some(project_path) => load_config_file(project_path)?,
                None => {
                    ui.error("No configuration found. Run 'bivvy init' first.");
                    return Ok(CommandResult::failure(2));
                }
            }
        };

        if ui.output_mode() == OutputMode::Normal {
            ui.set_output_mode(config.settings.defaults.output.into());
        }

        if self.args.merged {
            let existing: Vec<_> = paths.all_existing();
            if !existing.is_empty() {
                for path in &existing {
                    ui.message(&format!("# {}", path.display()));
                }
                ui.message("");
            }
        } else if let Some(project_path) = &paths.project {
            ui.message(&format!("# {}", project_path.display()));
            ui.message("");
        }

        if self.args.json {
            let json =
                serde_json::to_string_pretty(&config).map_err(|e| BivvyError::Other(e.into()))?;
            ui.message(&json);
        } else {
            let mut value =
                serde_yaml::to_value(&config).map_err(|e| BivvyError::Other(e.into()))?;
            sort_yaml_mappings(&mut value);
            let yaml = serde_yaml::to_string(&value).map_err(|e| BivvyError::Other(e.into()))?;
            ui.message(&yaml);
        }

        Ok(CommandResult::success())
    }
}

fn yaml_key_sort_key(value: &serde_yaml::Value) -> (u8, String) {
    match value {
        serde_yaml::Value::String(s) => (0, s.clone()),
        serde_yaml::Value::Number(n) => (1, n.to_string()),
        serde_yaml::Value::Bool(b) => (2, b.to_string()),
        serde_yaml::Value::Null => (3, String::new()),
        other => (4, serde_yaml::to_string(other).unwrap_or_default()),
    }
}

fn sort_yaml_mappings(value: &mut serde_yaml::Value) {
    match value {
        serde_yaml::Value::Mapping(map) => {
            let mut entries: Vec<(serde_yaml::Value, serde_yaml::Value)> =
                std::mem::take(map).into_iter().collect();
            for (_, v) in &mut entries {
                sort_yaml_mappings(v);
            }
            entries.sort_by_key(|(a, _)| yaml_key_sort_key(a));
            for (k, v) in entries {
                map.insert(k, v);
            }
        }
        serde_yaml::Value::Sequence(seq) => {
            for item in seq {
                sort_yaml_mappings(item);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{MockUI, UiState};
    use std::fs;
    use tempfile::TempDir;

    fn setup_project(config: &str) -> TempDir {
        let temp = TempDir::new().unwrap();
        let bivvy_dir = temp.path().join(".bivvy");
        fs::create_dir_all(&bivvy_dir).unwrap();
        fs::write(bivvy_dir.join("config.yml"), config).unwrap();
        temp
    }

    #[test]
    fn config_command_creation() {
        let temp = TempDir::new().unwrap();
        let args = ConfigArgs::default();
        let cmd = ConfigCommand::new(temp.path(), args);

        assert_eq!(cmd.project_root(), temp.path());
    }

    #[test]
    fn config_no_config() {
        let temp = TempDir::new().unwrap();
        let args = ConfigArgs::default();
        let cmd = ConfigCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(!result.success);
        assert_eq!(result.exit_code, 2);
    }

    #[test]
    fn config_shows_config_path() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = ConfigArgs::default();
        let cmd = ConfigCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui.messages().iter().any(|m| m.contains("config.yml")));
    }

    #[test]
    fn config_applies_config_default_output() {
        let config = r#"
app_name: Test
settings:
  defaults:
    output: quiet
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = ConfigArgs::default();
        let cmd = ConfigCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert_eq!(ui.output_mode(), crate::ui::OutputMode::Quiet);
    }

    #[test]
    fn config_yaml_output() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = ConfigArgs::default();
        let cmd = ConfigCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
    }

    #[test]
    fn config_json_output() {
        let config = r#"
app_name: Test
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
"#;
        let temp = setup_project(config);
        let args = ConfigArgs {
            json: true,
            ..Default::default()
        };
        let cmd = ConfigCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
    }

    #[test]
    fn config_merged_refuses_untrusted_extends_without_downloading() {
        use httpmock::prelude::*;

        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body("app_name: Base\n");
        });
        let url = server.url("/base.yml");
        let temp = setup_project(&format!(
            "app_name: Test\nextends:\n  - url: {url}\nsteps:\n  hello:\n    command: git status\nworkflows:\n  default:\n    steps: [hello]\n"
        ));
        let trust_dir = TempDir::new().unwrap();
        let trust = crate::config::RemoteTrust::new(
            crate::config::TrustPolicy::Reject,
            trust_dir.path().join("trusted_urls.yml"),
        );
        let cmd = ConfigCommand::new(
            temp.path(),
            ConfigArgs {
                merged: true,
                ..Default::default()
            },
        )
        .with_remote_trust(trust);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui);

        assert!(
            matches!(result, Err(BivvyError::UntrustedUrl { url: ref refused, .. }) if *refused == url),
            "expected UntrustedUrl for {url}"
        );
        mock.assert_calls(0);
    }

    #[test]
    fn sort_yaml_mappings_sorts_nested_mappings_sequences_and_mixed_keys() {
        let mut value: serde_yaml::Value = serde_yaml::from_str(
            "z: 1\n2: num\ntrue: flag\na:\n  - b: 2\n    a: 1\n  - d: 4\n    c: 3\n",
        )
        .unwrap();

        sort_yaml_mappings(&mut value);

        let top_keys: Vec<serde_yaml::Value> =
            value.as_mapping().unwrap().keys().cloned().collect();
        assert_eq!(
            top_keys,
            vec![
                serde_yaml::Value::String("a".to_string()),
                serde_yaml::Value::String("z".to_string()),
                serde_yaml::Value::Number(serde_yaml::Number::from(2)),
                serde_yaml::Value::Bool(true),
            ]
        );
        let seq = value["a"].as_sequence().unwrap();
        let first_keys: Vec<&str> = seq[0]
            .as_mapping()
            .unwrap()
            .keys()
            .map(|k| k.as_str().unwrap())
            .collect();
        let second_keys: Vec<&str> = seq[1]
            .as_mapping()
            .unwrap()
            .keys()
            .map(|k| k.as_str().unwrap())
            .collect();
        assert_eq!(first_keys, vec!["a", "b"]);
        assert_eq!(second_keys, vec!["c", "d"]);
    }

    #[test]
    fn config_yaml_output_sorts_multiple_steps_deterministically() {
        let config = r#"
app_name: SortTest
steps:
  zebra:
    command: git --version
  alpha:
    command: cargo --version
  middle:
    command: rustc --version
workflows:
  default:
    steps: [zebra, alpha, middle]
"#;
        let temp = setup_project(config);
        let cmd = ConfigCommand::new(temp.path(), ConfigArgs::default());
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();
        assert!(result.success);

        let output = ui.messages().join("\n");
        let alpha_pos = output.find("  alpha:").expect("missing alpha");
        let middle_pos = output.find("  middle:").expect("missing middle");
        let zebra_pos = output.find("  zebra:").expect("missing zebra");
        assert!(
            alpha_pos < middle_pos && middle_pos < zebra_pos,
            "got:\n{output}"
        );
    }
}
