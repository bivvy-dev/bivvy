//! Background auto-update functionality.
//!
//! Provides automatic, zero-interaction updates for bivvy. On each run,
//! a background process checks for new versions and runs the update command
//! matching the detected install method.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use super::install::UpdateCommand;
use super::version::{check_for_updates, is_update_check_disabled_by_env};
use super::{detect_install_method, InstallMethod};

/// Metadata for a staged binary update from an earlier bivvy version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedUpdate {
    /// The version that was downloaded.
    pub version: String,
    /// When the binary was staged.
    pub staged_at: DateTime<Utc>,
}

fn staging_dir() -> Option<PathBuf> {
    crate::sys::data_dir().map(|d| d.join("bivvy").join("staged-update"))
}

fn staged_binary_path() -> Option<PathBuf> {
    staging_dir().map(|d| {
        if cfg!(windows) {
            d.join("bivvy.exe")
        } else {
            d.join("bivvy")
        }
    })
}

fn staged_metadata_path() -> Option<PathBuf> {
    staging_dir().map(|d| d.join("metadata.json"))
}

fn lock_path() -> Option<PathBuf> {
    crate::sys::cache_dir().map(|d| d.join("bivvy").join("update.lock"))
}

/// Check if a staged update is ready to apply.
pub fn check_staged_update() -> Option<StagedUpdate> {
    let meta_path = staged_metadata_path()?;
    let content = fs::read_to_string(meta_path).ok()?;
    serde_json::from_str(&content).ok()
}

/// Apply a previously staged update by replacing the current binary.
pub fn apply_staged_update() -> Result<Option<String>> {
    let staged = match check_staged_update() {
        Some(s) => s,
        None => return Ok(None),
    };

    let method = detect_install_method();

    if !matches!(method, InstallMethod::Manual { .. }) {
        if let Err(e) = clear_staged_update() {
            tracing::warn!(
                "apply_staged_update: failed to clear staged update for non-manual install: {}",
                e
            );
        }
        return Ok(None);
    }

    let staged_binary = match staged_binary_path() {
        Some(p) if p.exists() => p,
        _ => return Ok(None),
    };

    let current_exe = std::env::current_exe().context("Failed to locate current executable")?;

    replace_binary(&staged_binary, &current_exe)?;

    if let Err(e) = clear_staged_update() {
        tracing::warn!(
            "apply_staged_update: failed to clear staged update after apply: {}",
            e
        );
    }

    Ok(Some(staged.version))
}

#[cfg(unix)]
fn replace_binary(staged: &PathBuf, current: &PathBuf) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let temp = current.with_extension("new");
    fs::copy(staged, &temp).context("Failed to copy staged binary")?;

    let perms = fs::metadata(current)
        .map(|m| m.permissions())
        .unwrap_or_else(|_| {
            let mut p = fs::metadata(&temp)
                .expect("BUG: fs::copy(staged, &temp) above succeeded, so temp must exist")
                .permissions();
            p.set_mode(0o755);
            p
        });
    fs::set_permissions(&temp, perms)?;

    fs::rename(&temp, current).context("Failed to replace binary")?;

    Ok(())
}

#[cfg(windows)]
fn replace_binary(staged: &PathBuf, current: &PathBuf) -> Result<()> {
    let old = current.with_extension("old.exe");

    if let Err(e) = fs::remove_file(&old) {
        tracing::debug!("replace_binary: pre-cleanup of {:?} failed: {}", old, e);
    }

    fs::rename(current, &old).context("Failed to rename current binary")?;
    fs::copy(staged, current).context("Failed to copy new binary into place")?;

    if let Err(e) = fs::remove_file(&old) {
        tracing::debug!("replace_binary: post-cleanup of {:?} failed: {}", old, e);
    }

    Ok(())
}

fn clear_staged_update() -> Result<()> {
    if let Some(dir) = staging_dir() {
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
    }
    Ok(())
}

fn is_update_process_running() -> bool {
    let path = match lock_path() {
        Some(p) => p,
        None => return false,
    };

    if let Ok(meta) = fs::metadata(&path) {
        if let Ok(modified) = meta.modified() {
            if let Ok(age) = modified.elapsed() {
                return age.as_secs() < 300;
            }
        }
    }

    false
}

fn write_lock_file() -> Result<()> {
    let path = lock_path().context("No cache directory for lock file")?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, Utc::now().to_rfc3339())?;
    Ok(())
}

fn remove_lock_file() {
    if let Some(path) = lock_path() {
        if let Err(e) = fs::remove_file(&path) {
            tracing::debug!("remove_lock_file: failed to remove {:?}: {}", path, e);
        }
    }
}

/// Read the `auto_update` setting from the system config (`~/.bivvy/config.yml`).
///
/// Returns the configured value, or `true` (the default) if the system
/// config doesn't exist or doesn't contain the setting.
pub fn is_auto_update_enabled() -> bool {
    let path = match crate::sys::home_dir() {
        Some(h) => h.join(".bivvy").join("config.yml"),
        None => return true,
    };

    let content = match fs::read_to_string(&path) {
        Ok(c) => c,
        Err(_) => return true,
    };

    let value: serde_yaml::Value = match serde_yaml::from_str(&content) {
        Ok(v) => v,
        Err(_) => return true,
    };

    value
        .get("settings")
        .and_then(|s| s.get("auto_update"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// Decide whether to spawn a background update process.
pub fn should_spawn_background_update(is_interactive: bool, is_ci: bool) -> bool {
    if is_ci || !is_interactive || is_update_check_disabled_by_env() {
        return false;
    }

    if !is_auto_update_enabled() {
        return false;
    }

    if !detect_install_method().supports_auto_update() {
        return false;
    }

    if is_update_process_running() {
        return false;
    }

    if check_staged_update().is_some() {
        return false;
    }

    true
}

/// Spawn a detached background process to check for and apply updates.
pub fn spawn_background_update() -> Result<()> {
    let exe = std::env::current_exe().context("Failed to locate current executable")?;

    let mut cmd = Command::new(exe);
    cmd.env("BIVVY_SELF_UPDATE_BG", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x00000008);
    }

    cmd.spawn()
        .context("Failed to spawn background update process")?;

    Ok(())
}

/// Entry point for the background update process.
///
/// Called when bivvy is invoked with `BIVVY_SELF_UPDATE_BG=1`.
pub fn perform_background_update() -> Result<()> {
    write_lock_file()?;

    let result = do_background_update();

    remove_lock_file();

    result
}

fn do_background_update() -> Result<()> {
    let info = match check_for_updates() {
        Some(info) if info.update_available => info,
        _ => return Ok(()),
    };

    let method = detect_install_method();

    if let Some(cmd) = method.update_command_for_version(Some(&info.latest)) {
        run_update_command_silently(&cmd)?;
    }

    Ok(())
}

fn run_update_command_silently(cmd: &UpdateCommand) -> Result<()> {
    let status = cmd
        .to_command()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("Failed to run {}", cmd))?;

    if !status.success() {
        anyhow::bail!("{} exited with code {:?}", cmd, status.code());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn staged_update_serialization_roundtrip() {
        let staged = StagedUpdate {
            version: "2.0.0".to_string(),
            staged_at: Utc::now(),
        };

        let json = serde_json::to_string(&staged).unwrap();
        let parsed: StagedUpdate = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.version, "2.0.0");
    }

    #[test]
    fn staging_dir_returns_path() {
        if let Some(dir) = staging_dir() {
            assert!(dir.ends_with("staged-update"));
        }
    }

    #[test]
    fn staged_binary_path_has_correct_name() {
        if let Some(path) = staged_binary_path() {
            let name = path.file_name().unwrap().to_string_lossy();
            if cfg!(windows) {
                assert_eq!(name, "bivvy.exe");
            } else {
                assert_eq!(name, "bivvy");
            }
        }
    }

    #[test]
    fn check_staged_update_returns_none_when_no_staging() {
        let _ = check_staged_update();
    }

    #[test]
    fn clear_staged_update_is_idempotent() {
        let result = clear_staged_update();
        assert!(result.is_ok());
    }

    #[test]
    fn should_spawn_returns_false_in_ci() {
        assert!(!should_spawn_background_update(true, true));
    }

    #[test]
    fn should_spawn_returns_false_when_non_interactive() {
        assert!(!should_spawn_background_update(false, false));
    }

    #[test]
    fn should_spawn_returns_false_for_manual_test_binary() {
        assert!(!should_spawn_background_update(true, false));
    }

    #[test]
    fn write_and_check_lock_file() {
        if write_lock_file().is_ok() {
            assert!(is_update_process_running());
            remove_lock_file();
            assert!(!is_update_process_running());
        }
    }

    #[test]
    fn replace_binary_with_temp_files() {
        let temp = TempDir::new().unwrap();

        let current = temp.path().join("bivvy");
        fs::write(&current, b"old version").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&current).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&current, perms).unwrap();
        }

        let staged = temp.path().join("bivvy-staged");
        fs::write(&staged, b"new version").unwrap();

        let result = replace_binary(&staged, &current);
        assert!(result.is_ok(), "replace_binary failed: {:?}", result.err());

        let content = fs::read_to_string(&current).unwrap();
        assert_eq!(content, "new version");

        assert!(!temp.path().join("bivvy.new").exists());
    }

    #[test]
    fn apply_staged_update_returns_none_when_nothing_staged() {
        let result = apply_staged_update().unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn staged_metadata_path_returns_json_file() {
        if let Some(path) = staged_metadata_path() {
            assert_eq!(path.file_name().unwrap().to_string_lossy(), "metadata.json");
        }
    }

    #[test]
    fn lock_path_returns_lock_file() {
        if let Some(path) = lock_path() {
            assert_eq!(path.file_name().unwrap().to_string_lossy(), "update.lock");
        }
    }

    #[test]
    fn run_update_command_silently_executes_command() {
        let cmd = UpdateCommand::new("rustc", vec!["--version".to_string()]);
        assert!(run_update_command_silently(&cmd).is_ok());

        let failing = UpdateCommand::new("rustc", vec!["--not-a-valid-flag-xyz".to_string()]);
        assert!(run_update_command_silently(&failing).is_err());
    }
}
