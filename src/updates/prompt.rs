//! Auto-update prompting and execution.

use anyhow::Result;

use super::{check_for_updates, detect_install_method, InstallMethod, UpdateInfo};
use crate::ui::{OutputWriter, Prompt, PromptResult, PromptType, UserInterface};

/// Check for updates and prompt user if update available.
///
/// Returns true if an update was executed.
pub fn check_and_prompt_update(ui: &mut dyn UserInterface) -> Result<bool> {
    if !ui.is_interactive() {
        return Ok(false);
    }

    let info = match check_for_updates() {
        Some(info) => info,
        None => return Ok(false),
    };

    if !info.update_available {
        return Ok(false);
    }

    let method = detect_install_method();

    if prompt_for_update(ui, &info, &method)? {
        execute_update(&method, Some(&info.latest))?;
        return Ok(true);
    }

    Ok(false)
}

fn prompt_for_update(
    ui: &mut dyn UserInterface,
    info: &UpdateInfo,
    method: &InstallMethod,
) -> Result<bool> {
    ui.message(&format!(
        "A new version of bivvy is available: {} -> {}",
        info.current, info.latest
    ));

    if !method.supports_auto_update() {
        ui.message(&format!(
            "To update manually, run: {}",
            method.manual_update_command()
        ));
        if let Some(url) = &info.release_url {
            ui.message(&format!("Release: {}", url));
        }
        return Ok(false);
    }

    let prompt = Prompt {
        key: "update_bivvy".to_string(),
        question: "Would you like to update now?".to_string(),
        prompt_type: PromptType::Confirm,
        default: Some("true".to_string()),
    };

    match ui.prompt(&prompt)? {
        PromptResult::Bool(confirmed) => Ok(confirmed),
        _ => Ok(false),
    }
}

fn execute_update(method: &InstallMethod, version: Option<&str>) -> Result<()> {
    let command = method
        .update_command_for_version(version)
        .ok_or_else(|| anyhow::anyhow!("No update command for install method"))?;

    let status = command.to_command().status()?;

    if !status.success() {
        anyhow::bail!("Update command failed with exit code: {:?}", status.code());
    }

    Ok(())
}

/// Show update notification without prompting.
pub fn show_update_notification(ui: &mut dyn OutputWriter) {
    if let Some(info) = check_for_updates() {
        if info.update_available {
            ui.message(&format!(
                "Update available: {} -> {} (run `bivvy update` to upgrade)",
                info.current, info.latest
            ));
        }
    }
}

static SUPPRESS_UPDATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Suppress update notification for the current session.
pub fn suppress_notification() {
    SUPPRESS_UPDATE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Check if update notification is suppressed.
pub fn is_notification_suppressed() -> bool {
    SUPPRESS_UPDATE.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::MockUI;
    use chrono::Utc;
    use std::path::PathBuf;

    #[test]
    fn suppress_notification_sets_flag() {
        suppress_notification();
        assert!(is_notification_suppressed());
    }

    #[test]
    fn install_method_provides_update_command() {
        assert!(InstallMethod::Cargo.update_command().is_some());
        assert!(InstallMethod::Homebrew.update_command().is_some());
        assert!(InstallMethod::Gem.update_command().is_some());
        assert!(InstallMethod::Pip { python: None }
            .update_command()
            .is_some());
        assert!(InstallMethod::Curl {
            install_dir: PathBuf::from("/home/dev/.local/bin")
        }
        .update_command()
        .is_some());
    }

    #[test]
    fn check_and_prompt_update_non_interactive() {
        let mut ui = MockUI::new();
        let result = check_and_prompt_update(&mut ui).unwrap();
        assert!(!result);
    }

    #[test]
    fn prompt_for_update_with_manual_install_prints_manual_command() {
        let mut ui = MockUI::new();
        let info = UpdateInfo {
            current: "0.1.0".to_string(),
            latest: "0.2.0".to_string(),
            update_available: true,
            release_url: Some("https://github.com/example/releases".to_string()),
            checked_at: Utc::now(),
        };
        let method = InstallMethod::Manual {
            path: PathBuf::from("/tmp/bivvy"),
        };

        let result = prompt_for_update(&mut ui, &info, &method).unwrap();
        assert!(!result);
        assert!(ui.has_message("To update manually, run:"));
        assert!(ui.has_message("Release:"));
    }

    #[test]
    fn prompt_for_update_with_manual_no_url() {
        let mut ui = MockUI::new();
        let info = UpdateInfo {
            current: "0.1.0".to_string(),
            latest: "0.2.0".to_string(),
            update_available: true,
            release_url: None,
            checked_at: Utc::now(),
        };
        let method = InstallMethod::Manual {
            path: PathBuf::from("/tmp/bivvy"),
        };

        let result = prompt_for_update(&mut ui, &info, &method).unwrap();
        assert!(!result);
        assert!(ui.has_message("0.1.0 -> 0.2.0"));
        assert!(ui.has_message("To update manually, run:"));
    }

    #[test]
    fn prompt_for_update_with_unknown_install() {
        let mut ui = MockUI::new();
        let info = UpdateInfo {
            current: "0.1.0".to_string(),
            latest: "0.2.0".to_string(),
            update_available: true,
            release_url: None,
            checked_at: Utc::now(),
        };
        let method = InstallMethod::Unknown;

        let result = prompt_for_update(&mut ui, &info, &method).unwrap();
        assert!(!result);
        assert!(ui.has_message("To update manually, run:"));
    }

    #[test]
    fn prompt_for_update_with_cargo() {
        let mut ui = MockUI::new();
        ui.set_prompt_response("update_bivvy", "false");

        let info = UpdateInfo {
            current: "0.1.0".to_string(),
            latest: "0.2.0".to_string(),
            update_available: true,
            release_url: None,
            checked_at: Utc::now(),
        };
        let method = InstallMethod::Cargo;

        let result = prompt_for_update(&mut ui, &info, &method).unwrap();
        assert!(!result);
    }

    #[test]
    fn execute_update_rejects_unknown_install() {
        assert!(execute_update(&InstallMethod::Unknown, Some("1.0.0")).is_err());
    }
}
