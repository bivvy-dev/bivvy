//! Runs install commands in the project that needs the tool.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::registry::Registry;
use crate::requirements::install_command::template_command;
use crate::requirements::installer::{default_context, InstallerContext};
use crate::requirements::registry::Platform;
use crate::runner::json_report::build_json_secret_masker;
use crate::secrets::relay::relay_masked;
use crate::secrets::OutputMasker;

/// How long to wait for output after a command has ended. A program that it leaves
/// running can keep the output open.
const TIME_TO_SHOW_REMAINING_OUTPUT: Duration = Duration::from_secs(2);

/// Where install commands run, and what they can use.
pub struct InstallEnvironment {
    /// The folder in which install commands run.
    pub project_root: PathBuf,
    /// The environment of bivvy itself, which all install commands get.
    pub vars: HashMap<String, String>,
    /// Variables of the project, which only an `install_command` gets.
    pub project_vars: HashMap<String, String>,
    /// Names of further variables whose values are secret.
    pub secret_env: Vec<String>,
    /// The templates that install tools.
    pub templates: Registry,
    /// The platform to install for.
    pub platform: Platform,
}

/// Build the `InstallerContext` for a project.
pub fn context_for(environment: InstallEnvironment) -> InstallerContext {
    let InstallEnvironment {
        project_root,
        vars,
        mut project_vars,
        secret_env,
        templates,
        platform,
    } = environment;
    project_vars.extend(vars.clone());
    let masker = Arc::new(build_json_secret_masker(&project_vars, &secret_env));
    let project_masker = Arc::clone(&masker);
    let folders: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let project_folders = Arc::clone(&folders);
    let folders_to_extend = Arc::clone(&folders);
    let own_root = project_root.clone();

    InstallerContext {
        run_command: Box::new(move |command| {
            shell(command, &own_root, &vars, &folders)
                .is_some_and(|mut shell| shell.status().is_ok_and(|status| status.success()))
        }),
        run_project_command: Box::new(move |command| {
            shell(command, &project_root, &project_vars, &project_folders).is_some_and(|shell| {
                succeeds_with_masked_output(
                    shell,
                    &project_masker,
                    std::io::stdout(),
                    std::io::stderr(),
                )
            })
        }),
        prepend_path: Box::new(move |folder| {
            let mut folders = folders_to_extend
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !folders.iter().any(|known| known == folder) {
                folders.push(folder.to_path_buf());
            }
        }),
        resolve_install_command: Box::new(move |template| {
            template_command(&templates, template, platform)
        }),
        mask_secrets: Box::new(move |text| masker.mask(text)),
        ..default_context()
    }
}

fn shell(
    command: &str,
    project_root: &Path,
    vars: &HashMap<String, String>,
    folders: &Mutex<Vec<PathBuf>>,
) -> Option<Command> {
    let own_path = vars.get("PATH").map(String::as_str).unwrap_or_default();
    let folders = folders.lock().unwrap_or_else(PoisonError::into_inner);
    let path = folders
        .iter()
        .cloned()
        .chain(std::env::split_paths(own_path));
    let mut shell = Command::new("sh");
    shell
        .args(["-c", command])
        .current_dir(project_root)
        .env_clear()
        .envs(vars)
        .env("PATH", std::env::join_paths(path).ok()?);
    Some(shell)
}

/// Run a command and return whether it succeeds. The user can answer its questions.
///
/// Without secrets, the command writes to the terminal itself.
fn succeeds_with_masked_output(
    mut shell: Command,
    masker: &Arc<OutputMasker>,
    stdout: impl Write + Send + 'static,
    stderr: impl Write + Send + 'static,
) -> bool {
    if masker.secret_count() == 0 {
        return shell.status().is_ok_and(|status| status.success());
    }
    let child = shell.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let Ok(mut child) = child else {
        return false;
    };
    let relays = [
        child
            .stdout
            .take()
            .map(|output| relay(output, stdout, masker)),
        child
            .stderr
            .take()
            .map(|output| relay(output, stderr, masker)),
    ];
    let status = child.wait();
    for has_ended in relays.into_iter().flatten() {
        if has_ended
            .recv_timeout(TIME_TO_SHOW_REMAINING_OUTPUT)
            .is_err()
        {
            tracing::debug!("A program that the install command started is still running");
        }
    }
    status.is_ok_and(|status| status.success())
}

fn relay(
    output: impl Read + Send + 'static,
    terminal: impl Write + Send + 'static,
    masker: &Arc<OutputMasker>,
) -> Receiver<()> {
    let masker = Arc::clone(masker);
    let (ended, has_ended) = mpsc::channel();
    std::thread::spawn(move || {
        if let Err(error) = relay_masked(output, terminal, &masker) {
            tracing::warn!("Could not show the output of the install command: {error}");
        }
        if ended.send(()).is_err() {
            tracing::debug!("The install command ended before its output");
        }
    });
    has_ended
}

#[cfg(test)]
mod tests;
