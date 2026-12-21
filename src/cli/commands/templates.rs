//! Templates command implementation.
//!
//! The `bivvy templates` command lists all available templates from
//! all sources (built-in, local, remote), organized by category.

use std::path::{Path, PathBuf};

use crate::cli::args::TemplatesArgs;
use crate::config::RemoteTrust;
use crate::error::{BivvyError, Result};
use crate::registry::resolver::Registry;
use crate::ui::theme::BivvyTheme;
use crate::ui::UserInterface;

use super::dispatcher::{Command, CommandResult};
use super::remote_config::load_merged_config_trusted;

/// The templates command implementation.
pub struct TemplatesCommand {
    project_root: PathBuf,
    args: TemplatesArgs,
    remote_trust: RemoteTrust,
}

impl TemplatesCommand {
    /// Create a new templates command.
    pub fn new(project_root: &Path, args: TemplatesArgs) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            args,
            remote_trust: RemoteTrust::default(),
        }
    }

    /// Set how remote URLs that are not yet trusted are handled.
    pub fn with_remote_trust(mut self, remote_trust: RemoteTrust) -> Self {
        self.remote_trust = remote_trust;
        self
    }

    fn load_registry(&self, ui: &mut dyn UserInterface) -> Result<Registry> {
        let trust = self.remote_trust.without_prompt_when(!ui.is_interactive());
        match load_merged_config_trusted(&self.project_root, &trust, ui, true) {
            Ok(config) => {
                Registry::for_config(&self.project_root, &config.template_sources, &trust, ui)
            }
            Err(BivvyError::ConfigNotFound { .. }) => Registry::new(Some(&self.project_root)),
            Err(e) => Err(e),
        }
    }

    /// Get the project root path.
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// Get the command arguments.
    pub fn args(&self) -> &TemplatesArgs {
        &self.args
    }
}

impl Command for TemplatesCommand {
    fn execute(&self, ui: &mut dyn UserInterface) -> Result<CommandResult> {
        let registry = self.load_registry(ui)?;
        for warning in registry.warnings() {
            ui.warning(warning);
        }
        let manifest = registry.builtin().manifest();
        let theme = BivvyTheme::new();

        ui.show_header("Available Templates");
        ui.message("");

        let mut shown_count = 0;

        for category in &manifest.categories {
            if let Some(ref filter) = self.args.category {
                if category.name != *filter {
                    continue;
                }
            }

            let mut category_templates: Vec<_> = category
                .templates
                .iter()
                .filter_map(|name| registry.get(name).map(|t| (name.as_str(), t)))
                .collect();

            if category_templates.is_empty() {
                continue;
            }

            category_templates.retain(|(_, t)| t.platforms.iter().any(|p| p.is_current()));

            if category_templates.is_empty() {
                continue;
            }

            ui.message(&format!(
                "  {} {}",
                theme.key.apply_to(&category.name),
                theme.dim.apply_to(format!("— {}", category.description)),
            ));

            for (name, template) in &category_templates {
                ui.message(&format!(
                    "    {}  {}",
                    theme.highlight.apply_to(name),
                    theme.dim.apply_to(&template.description),
                ));
                shown_count += 1;
            }

            ui.message("");
        }

        let all_names = registry.all_template_names();
        let manifest_names: Vec<&str> = manifest.all_template_names().into_iter().collect();
        let extra: Vec<_> = all_names
            .iter()
            .filter(|n| {
                let unqualified = n.rsplit_once('/').map_or(n.as_str(), |(_, name)| name);
                !manifest_names.contains(&unqualified)
            })
            .collect();

        if !extra.is_empty() && self.args.category.is_none() {
            ui.message(&format!(
                "  {} {}",
                theme.key.apply_to("custom"),
                theme.dim.apply_to("— Project and user templates"),
            ));
            for name in &extra {
                if let Some(template) = registry.get(name) {
                    ui.message(&format!(
                        "    {}  {}",
                        theme.highlight.apply_to(name.as_str()),
                        theme.dim.apply_to(&template.description),
                    ));
                    shown_count += 1;
                }
            }
            ui.message("");
        }

        ui.message(&format!(
            "  {} templates available. Use `bivvy add <template>` to add one.",
            shown_count
        ));

        Ok(CommandResult::success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::MockUI;
    use tempfile::TempDir;

    #[test]
    fn templates_command_creation() {
        let temp = TempDir::new().unwrap();
        let args = TemplatesArgs::default();
        let cmd = TemplatesCommand::new(temp.path(), args);

        assert_eq!(cmd.project_root(), temp.path());
    }

    #[test]
    fn templates_lists_all_categories() {
        let temp = TempDir::new().unwrap();
        let args = TemplatesArgs::default();
        let cmd = TemplatesCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
        assert!(ui.messages().iter().any(|m| m.contains("ruby")));
        assert!(ui.messages().iter().any(|m| m.contains("node")));
        assert!(ui.messages().iter().any(|m| m.contains("rust")));
    }

    #[test]
    fn templates_shows_template_names_and_descriptions() {
        let temp = TempDir::new().unwrap();
        let args = TemplatesArgs::default();
        let cmd = TemplatesCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui.messages().iter().any(|m| m.contains("bundle-install")));
        assert!(ui.messages().iter().any(|m| m.contains("yarn-install")));
        assert!(ui.messages().iter().any(|m| m.contains("cargo-build")));
    }

    #[test]
    fn templates_filter_by_category() {
        let temp = TempDir::new().unwrap();
        let args = TemplatesArgs {
            category: Some("ruby".to_string()),
        };
        let cmd = TemplatesCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
        assert!(ui.messages().iter().any(|m| m.contains("bundle-install")));
        assert!(!ui.messages().iter().any(|m| m.contains("yarn-install")));
        assert!(!ui.messages().iter().any(|m| m.contains("cargo-build")));
    }

    #[test]
    fn templates_shows_count() {
        let temp = TempDir::new().unwrap();
        let args = TemplatesArgs::default();
        let cmd = TemplatesCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui
            .messages()
            .iter()
            .any(|m| m.contains("templates available")));
    }

    #[test]
    fn templates_shows_add_hint() {
        let temp = TempDir::new().unwrap();
        let args = TemplatesArgs::default();
        let cmd = TemplatesCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        cmd.execute(&mut ui).unwrap();

        assert!(ui.messages().iter().any(|m| m.contains("bivvy add")));
    }

    #[test]
    fn templates_shows_custom_local_templates() {
        let temp = TempDir::new().unwrap();
        let templates_dir = temp.path().join(".bivvy").join("templates").join("steps");
        std::fs::create_dir_all(&templates_dir).unwrap();

        let custom = r#"
name: my-custom
description: "My custom setup step"
category: custom
step:
  command: "echo custom"
"#;
        std::fs::write(templates_dir.join("my-custom.yml"), custom).unwrap();

        let args = TemplatesArgs::default();
        let cmd = TemplatesCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
        assert!(ui.messages().iter().any(|m| m.contains("my-custom")));
        assert!(ui
            .messages()
            .iter()
            .any(|m| m.contains("My custom setup step")));
    }

    #[test]
    fn templates_filter_nonexistent_category_shows_nothing() {
        let temp = TempDir::new().unwrap();
        let args = TemplatesArgs {
            category: Some("nonexistent".to_string()),
        };
        let cmd = TemplatesCommand::new(temp.path(), args);
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
        assert!(ui
            .messages()
            .iter()
            .any(|m| m.contains("0 templates available")));
    }

    /// Lists templates from a remote source declared in `template_sources`.
    ///
    /// Verifies that `bivvy templates` builds a registry with remote
    /// sources from the project config, so remote-only templates appear in
    /// the listing alongside the built-ins.
    #[test]
    fn templates_lists_templates_from_remote_http_source() {
        use httpmock::prelude::*;

        let server = MockServer::start();

        let template_yaml = r#"
name: super-unique-remote-tool
description: "Surfaced from a remote registry"
category: tools
step:
  command: super-unique-remote-tool run
"#;
        server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200).body(template_yaml);
        });

        let temp = TempDir::new().unwrap();
        let bivvy_dir = temp.path().join(".bivvy");
        std::fs::create_dir_all(&bivvy_dir).unwrap();
        let config = format!(
            r#"app_name: Test

template_sources:
  - url: "{}"

steps:
  hello:
    command: echo hello
"#,
            server.url("/templates.yml")
        );
        std::fs::write(bivvy_dir.join("config.yml"), config).unwrap();

        let trust_dir = TempDir::new().unwrap();
        let trust_path = trust_dir.path().join("trusted_urls.yml");
        let cmd = TemplatesCommand::new(temp.path(), TemplatesArgs::default()).with_remote_trust(
            crate::config::RemoteTrust::new(
                crate::config::TrustPolicy::TrustAll,
                trust_path.clone(),
            ),
        );
        let mut ui = MockUI::new();

        let result = cmd.execute(&mut ui).unwrap();

        assert!(result.success);
        assert!(crate::config::TrustStore::load(&trust_path)
            .unwrap()
            .is_trusted(&server.url("/templates.yml")));
        assert!(
            ui.messages()
                .iter()
                .any(|m| m.contains("super-unique-remote-tool")),
            "remote template should appear in the listing; messages: {:?}",
            ui.messages()
        );
    }

    #[test]
    fn templates_refuses_untrusted_remote_source_without_fetching() {
        use httpmock::prelude::*;

        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/templates.yml");
            then.status(200).body("name: never-fetched\n");
        });
        let temp = TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join(".bivvy")).unwrap();
        let url = server.url("/templates.yml");
        std::fs::write(
            temp.path().join(".bivvy/config.yml"),
            format!("app_name: Test\ntemplate_sources:\n  - url: \"{url}\"\n"),
        )
        .unwrap();
        let trust_dir = TempDir::new().unwrap();
        let cmd = TemplatesCommand::new(temp.path(), TemplatesArgs::default()).with_remote_trust(
            crate::config::RemoteTrust::new(
                crate::config::TrustPolicy::Reject,
                trust_dir.path().join("trusted_urls.yml"),
            ),
        );
        let mut ui = MockUI::new();

        let err = cmd.execute(&mut ui).unwrap_err();

        assert_eq!(
            err.to_string(),
            format!("Untrusted remote template source URL: {url}. Use --trust to auto-approve or run interactively to confirm.")
        );
        mock.assert_calls(0);
    }
}
