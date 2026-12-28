//! Where the commands of a check run and find their tools.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The project folder of a check, and the PATH its commands use.
#[derive(Debug, Clone, Copy)]
pub struct CheckFolder<'a> {
    /// The project folder.
    pub project_root: &'a Path,
    /// The PATH for commands, or `None` to use Bivvy's own.
    pub search_path: Option<&'a str>,
}

impl CheckFolder<'_> {
    pub(super) fn shell_command(&self, command: &str) -> Command {
        let mut shell = Command::new("sh");
        shell.arg("-c").arg(command).current_dir(self.project_root);
        if let Some(search_path) = self.search_path {
            shell.env("PATH", search_path);
        }
        shell
    }
}

impl<'a> From<&'a Path> for CheckFolder<'a> {
    fn from(project_root: &'a Path) -> Self {
        Self {
            project_root,
            search_path: None,
        }
    }
}

impl<'a> From<&'a PathBuf> for CheckFolder<'a> {
    fn from(project_root: &'a PathBuf) -> Self {
        project_root.as_path().into()
    }
}
