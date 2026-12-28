//! What a step's fingerprint is computed from, besides its files and tools.

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::config::interpolation::InterpolationContext;
use crate::config::StateSettings;
use crate::steps::ResolvedStep;

use super::declared_inputs::DeclaredKeyInputs;

/// Return the canonical platform identifier (`{os}-{arch}`).
pub fn current_platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The step, settings and environment behind a step's [`Fingerprint`](super::Fingerprint).
pub struct KeyComputeInputs<'a> {
    /// The resolved step being evaluated.
    pub step: &'a ResolvedStep,
    /// Effective input globs for this step (including any workflow override).
    pub input_files: &'a [String],
    /// Inputs the step declares under `result_key`, if any.
    pub declared_inputs: Option<&'a DeclaredKeyInputs>,
    /// Repository state settings controlling key dimensions.
    pub state_settings: &'a StateSettings,
    /// Project root directory for executing any configured `key.commands`.
    pub project_root: &'a Path,
    /// Interpolation context for resolving step commands, hooks, and key commands.
    pub interpolation: &'a InterpolationContext,
    /// Merged YAML base environment (settings + workflow).
    pub step_base_env: &'a HashMap<String, String>,
    /// Parent process environment (used only for variables listed in `key.env`).
    pub process_env: &'a HashMap<String, String>,
    /// Active workflow name, or `None` for direct `--step` runs.
    pub workflow_name: Option<&'a str>,
    /// Active Bivvy environment name, if resolved.
    pub active_environment: Option<&'a str>,
    /// Optional platform override (defaults to [`current_platform`]).
    pub platform_override: Option<&'a str>,
}

/// Run a key command and return its raw standard output.
///
/// `configured` is the command as written in the config. Warnings show it instead
/// of `command`, which can contain interpolated secrets.
pub(super) fn key_command_output(
    command: &str,
    configured: &str,
    project_root: &Path,
    extra_env: &HashMap<String, String>,
) -> Option<Vec<u8>> {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };

    let output = cmd
        .current_dir(project_root)
        .envs(extra_env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;

    if !output.status.success() {
        tracing::warn!("Key command '{configured}' exited with non-zero status");
        return None;
    }

    Some(output.stdout)
}
