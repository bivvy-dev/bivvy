//! Update command implementation.
//!
//! The `bivvy update` command checks for and installs updates.
//! It also provides flags to enable or disable automatic background updates.

use crate::error::Result;
use crate::ui::{OutputWriter, UserInterface};
use crate::updates::{
    auto_update::is_auto_update_enabled, check_for_updates_fresh, detect_install_method,
    suppress_notification, version::is_update_check_disabled_by_env, InstallMethod, VERSION,
};

use super::dispatcher::{Command, CommandResult};

/// Arguments for the `update` command.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct UpdateArgs {
    /// Check for updates without installing
    #[arg(long)]
    pub check: bool,

    /// Enable automatic background updates
    #[arg(long, conflicts_with = "disable_auto_update")]
    pub enable_auto_update: bool,

    /// Disable automatic background updates
    #[arg(long, conflicts_with = "enable_auto_update")]
    pub disable_auto_update: bool,
}

/// The update command implementation.
pub struct UpdateCommand {
    args: UpdateArgs,
}

impl UpdateCommand {
    /// Create a new update command.
    pub fn new(args: UpdateArgs) -> Self {
        Self { args }
    }
}

fn format_auto_update_status(
    method: &InstallMethod,
    enabled_in_config: bool,
    disabled_by_env: bool,
) -> String {
    match (
        method.supports_auto_update(),
        enabled_in_config,
        disabled_by_env,
    ) {
        (true, _, true) => "Auto-update: disabled (BIVVY_NO_UPDATE_CHECK is set)".to_string(),
        (true, true, false) => "Auto-update: enabled".to_string(),
        (true, false, false) => "Auto-update: disabled".to_string(),
        (false, _, true) => format!(
            "Auto-update: disabled (BIVVY_NO_UPDATE_CHECK is set; not available for {} installs)",
            method.name()
        ),
        (false, true, false) => format!(
            "Auto-update: not available for {} installs (enabled in config)",
            method.name()
        ),
        (false, false, false) => format!(
            "Auto-update: disabled (not available for {} installs)",
            method.name()
        ),
    }
}

impl Command for UpdateCommand {
    fn execute(&self, ui: &mut dyn UserInterface) -> Result<CommandResult> {
        suppress_notification();

        if self.args.enable_auto_update {
            return set_auto_update(ui, true);
        }
        if self.args.disable_auto_update {
            return set_auto_update(ui, false);
        }

        let method = detect_install_method();

        ui.message(&format!("Current version: {}", VERSION));
        ui.message(&format!("Install method: {}", method.name()));
        ui.message(&format_auto_update_status(
            &method,
            is_auto_update_enabled(),
            is_update_check_disabled_by_env(),
        ));
        ui.message("Checking for updates...");

        let info = match check_for_updates_fresh() {
            Ok(info) => info,
            Err(e) => {
                ui.error(&format!("Failed to check for updates: {}", e));
                return Ok(CommandResult::failure(1));
            }
        };

        if !info.update_available {
            ui.message("You're on the latest version.");
            return Ok(CommandResult::success());
        }

        ui.message(&format!(
            "New version available: {} -> {}",
            info.current, info.latest
        ));

        if self.args.check {
            if let Some(url) = &info.release_url {
                ui.message(&format!("Release: {}", url));
            }
            return Ok(CommandResult::success());
        }

        if !method.supports_auto_update() {
            ui.message(&format!(
                "Automatic updates are not supported for {} installs.",
                method.name()
            ));
            ui.message("To update manually, run:");
            ui.message(&format!("  {}", method.manual_update_command()));
            if let Some(url) = &info.release_url {
                ui.message(&format!("Release: {}", url));
            }
            return Ok(CommandResult::success());
        }

        let update_cmd = method
            .update_command_for_version(Some(&info.latest))
            .expect(
                "BUG: supports_auto_update() guarantees update_command_for_version() returns Some",
            );
        ui.message(&format!("Updating via: {}", update_cmd));

        let status = match update_cmd.to_command().status() {
            Ok(status) => status,
            Err(err) => {
                ui.error(&format!(
                    "Failed to run {}: {}. Run manually: {}",
                    update_cmd.program(),
                    err,
                    update_cmd
                ));
                return Ok(CommandResult::failure(1));
            }
        };

        if status.success() {
            ui.message("Update complete!");
            Ok(CommandResult::success())
        } else {
            match status.code() {
                Some(code) => ui.error(&format!("Update failed (exit code {}).", code)),
                None => ui.error("Update failed."),
            }
            Ok(CommandResult::failure(1))
        }
    }
}

fn set_auto_update(ui: &mut dyn OutputWriter, enabled: bool) -> Result<CommandResult> {
    let home = crate::sys::home_dir().ok_or_else(|| {
        crate::error::BivvyError::Other(anyhow::anyhow!("Could not determine home directory"))
    })?;

    let config_dir = home.join(".bivvy");
    let config_path = config_dir.join("config.yml");

    let mut value: serde_yaml::Value = if config_path.exists() {
        let content = std::fs::read_to_string(&config_path).map_err(|e| {
            crate::error::BivvyError::Other(anyhow::anyhow!(
                "Failed to read {}: {}",
                config_path.display(),
                e
            ))
        })?;
        serde_yaml::from_str(&content)
            .unwrap_or(serde_yaml::Value::Mapping(serde_yaml::Mapping::new()))
    } else {
        serde_yaml::Value::Mapping(serde_yaml::Mapping::new())
    };

    if value.is_null() {
        value = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    }

    let mapping = value.as_mapping_mut().ok_or_else(|| {
        crate::error::BivvyError::Other(anyhow::anyhow!("System config is not a YAML mapping"))
    })?;

    let settings_key = serde_yaml::Value::String("settings".to_string());
    if !mapping.contains_key(&settings_key) {
        mapping.insert(
            settings_key.clone(),
            serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        );
    }

    let settings = mapping
        .get_mut(&settings_key)
        .and_then(|v| v.as_mapping_mut())
        .ok_or_else(|| {
            crate::error::BivvyError::Other(anyhow::anyhow!("settings is not a YAML mapping"))
        })?;

    settings.insert(
        serde_yaml::Value::String("auto_update".to_string()),
        serde_yaml::Value::Bool(enabled),
    );

    std::fs::create_dir_all(&config_dir)?;
    let yaml = serde_yaml::to_string(&value).map_err(|e| {
        crate::error::BivvyError::Other(anyhow::anyhow!("Failed to serialize config: {}", e))
    })?;
    std::fs::write(&config_path, yaml)?;

    if enabled {
        ui.message("Automatic background updates enabled.");
    } else {
        ui.message("Automatic background updates disabled.");
    }
    ui.message(&format!("Saved to {}", config_path.display()));

    Ok(CommandResult::success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn update_command_creation() {
        let cmd = UpdateCommand::new(UpdateArgs::default());
        assert!(!cmd.args.check);
        assert!(!cmd.args.enable_auto_update);
        assert!(!cmd.args.disable_auto_update);
    }

    #[test]
    fn update_command_check_flag() {
        let cmd = UpdateCommand::new(UpdateArgs {
            check: true,
            ..Default::default()
        });
        assert!(cmd.args.check);
    }

    #[test]
    fn update_command_enable_auto_update_flag() {
        let cmd = UpdateCommand::new(UpdateArgs {
            enable_auto_update: true,
            ..Default::default()
        });
        assert!(cmd.args.enable_auto_update);
        assert!(!cmd.args.disable_auto_update);
    }

    #[test]
    fn update_command_disable_auto_update_flag() {
        let cmd = UpdateCommand::new(UpdateArgs {
            disable_auto_update: true,
            ..Default::default()
        });
        assert!(cmd.args.disable_auto_update);
        assert!(!cmd.args.enable_auto_update);
    }

    #[test]
    fn format_auto_update_status_reflects_install_method_capability() {
        let curl = InstallMethod::Curl {
            install_dir: PathBuf::from("/home/dev/.local/bin"),
        };
        assert_eq!(
            format_auto_update_status(&curl, true, false),
            "Auto-update: enabled"
        );
        assert_eq!(
            format_auto_update_status(&curl, false, false),
            "Auto-update: disabled"
        );
        assert_eq!(
            format_auto_update_status(&curl, true, true),
            "Auto-update: disabled (BIVVY_NO_UPDATE_CHECK is set)"
        );

        let manual = InstallMethod::Manual {
            path: PathBuf::from("/tmp/bivvy"),
        };
        assert_eq!(
            format_auto_update_status(&manual, true, false),
            "Auto-update: not available for manual installs (enabled in config)"
        );
        assert_eq!(
            format_auto_update_status(&manual, false, false),
            "Auto-update: disabled (not available for manual installs)"
        );
        assert_eq!(
            format_auto_update_status(&manual, true, true),
            "Auto-update: disabled (BIVVY_NO_UPDATE_CHECK is set; not available for manual installs)"
        );

        assert_eq!(
            format_auto_update_status(&InstallMethod::Unknown, true, false),
            "Auto-update: not available for unknown installs (enabled in config)"
        );
    }
}
