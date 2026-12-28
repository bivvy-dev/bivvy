//! Finds the version manager that installs a language, and what it installed.

use std::path::{Path, PathBuf};

use crate::requirements::checker::GapChecker;
use crate::requirements::probe::{is_executable, EnvironmentProbe};
use crate::requirements::project_version::{
    fnm_has_a_version, tool_versions_name, version_in, volta_version, VoltaVersion,
};
use crate::requirements::registry::Requirement;
use crate::shell::quote::shell_quote;

const MISE_VERSION_FILES_SETTING: &str = "MISE_IDIOMATIC_VERSION_FILE_ENABLE_TOOLS";
const LOAD_NVM: &str = ". \"${NVM_DIR:-$HOME/.nvm}/nvm.sh\" --no-use; ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VersionManager {
    Mise,
    Asdf,
    Rbenv,
    Pyenv,
    Volta,
    Nvm,
    Fnm,
}

impl VersionManager {
    const ALL: [Self; 7] = [
        Self::Mise,
        Self::Asdf,
        Self::Rbenv,
        Self::Pyenv,
        Self::Volta,
        Self::Nvm,
        Self::Fnm,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Mise => "mise",
            Self::Asdf => "asdf",
            Self::Rbenv => "rbenv",
            Self::Pyenv => "pyenv",
            Self::Volta => "volta",
            Self::Nvm => "nvm",
            Self::Fnm => "fnm",
        }
    }
}

fn managers_of(tool: &str) -> &'static [VersionManager] {
    use VersionManager::{Asdf, Fnm, Mise, Nvm, Pyenv, Rbenv, Volta};
    match tool {
        "ruby" => &[Rbenv, Mise, Asdf],
        "node" => &[Volta, Nvm, Fnm, Mise, Asdf],
        "python" => &[Pyenv, Mise, Asdf],
        "elixir" | "php" => &[Mise, Asdf],
        _ => &[],
    }
}

/// Return the version manager that installs a built-in language for a project, or
/// `None` for other requirements.
///
/// The first detected one that has a version to install wins. mise is used when none is
/// detected.
pub(super) fn choose(
    requirement: &str,
    probe: &EnvironmentProbe,
    project_root: &Path,
) -> Option<VersionManager> {
    if !matches!(requirement, "ruby" | "node" | "python") {
        return None;
    }
    let detected: Vec<VersionManager> = managers_of(requirement)
        .iter()
        .copied()
        .filter(|manager| probe.has_manager(manager.name()))
        .collect();
    let able = detected.iter().find(|manager| {
        ManagedTool::new(**manager, requirement)
            .version_problem(project_root)
            .is_none()
    });
    able.or(detected.first())
        .copied()
        .or(Some(VersionManager::Mise))
}

/// Return the install template of a requirement, which for a built-in language follows
/// the version manager.
pub(super) fn install_template(
    requirement: &Requirement,
    probe: &EnvironmentProbe,
    project_root: &Path,
) -> Option<String> {
    let template = requirement.install_template.clone()?;
    if requirement.install_requires.is_none() {
        return Some(template);
    }
    match choose(&requirement.name, probe, project_root) {
        Some(manager) => Some(format!("{}-{}", manager.name(), requirement.name)),
        None => Some(template),
    }
}

/// A language that a version manager installs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ManagedTool {
    manager: VersionManager,
    tool: String,
}

/// How a version manager installs the version that a project asks for.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ManagedInstall {
    pub(super) command: String,
    /// Commands that print the path of each program that was installed.
    lookups: Vec<String>,
    /// The version that must be found, when the lookup can also find another one.
    expected_version: Option<String>,
}

impl ManagedTool {
    fn new(manager: VersionManager, tool: &str) -> Self {
        Self {
            manager,
            tool: tool.to_string(),
        }
    }

    /// Return what a built-in install template such as `mise-ruby` installs, if its
    /// command is the built-in one.
    pub(super) fn from_template(template: &str, command: &str) -> Option<Self> {
        let name = template.rsplit('/').next().unwrap_or(template);
        VersionManager::ALL
            .into_iter()
            .find_map(|manager| {
                let tool = name.strip_prefix(manager.name())?.strip_prefix('-')?;
                managers_of(tool)
                    .contains(&manager)
                    .then(|| Self::new(manager, tool))
            })
            .filter(|managed| managed.template_command() == command.trim())
    }

    pub(super) fn manager_name(&self) -> &'static str {
        self.manager.name()
    }

    /// Return what else the install changes on the user's machine.
    pub(super) fn side_effect(&self) -> Option<&'static str> {
        (self.manager == VersionManager::Volta)
            .then_some("This also changes Volta's default Node version.")
    }

    fn template_command(&self) -> String {
        let tool = self.asdf_name();
        match self.manager {
            VersionManager::Mise => format!(
                "{}mise install {}",
                self.mise_version_files(),
                self.mise_tools().join(" ")
            ),
            VersionManager::Asdf if tool == "elixir" => {
                "asdf plugin add erlang 2>/dev/null; asdf plugin add elixir 2>/dev/null; asdf install erlang && asdf install elixir".to_string()
            }
            VersionManager::Asdf => {
                format!("asdf plugin add {tool} 2>/dev/null; asdf install {tool}")
            }
            VersionManager::Rbenv => "rbenv install --skip-existing".to_string(),
            VersionManager::Pyenv => "pyenv install --skip-existing".to_string(),
            VersionManager::Volta => "volta install node".to_string(),
            VersionManager::Nvm => format!("{LOAD_NVM}nvm install"),
            VersionManager::Fnm => "fnm install".to_string(),
        }
    }

    /// Return what the user has to do before the manager has a version to install.
    pub(super) fn version_problem(&self, project_root: &Path) -> Option<String> {
        let missing = |file: &str| {
            Some(format!(
                "set the {} version for {} in {file}",
                self.tool,
                self.manager.name()
            ))
        };
        match self.manager {
            VersionManager::Mise | VersionManager::Nvm => None,
            VersionManager::Rbenv if version_in(project_root, ".ruby-version").is_some() => None,
            VersionManager::Rbenv => missing(".ruby-version"),
            VersionManager::Pyenv if version_in(project_root, ".python-version").is_some() => None,
            VersionManager::Pyenv => missing(".python-version"),
            VersionManager::Fnm if fnm_has_a_version(project_root) => None,
            VersionManager::Fnm => missing(".node-version"),
            VersionManager::Asdf if tool_versions_name(project_root, self.asdf_name()) => None,
            VersionManager::Asdf => missing(".tool-versions"),
            VersionManager::Volta => match volta_version(project_root) {
                VoltaVersion::Unreadable(file) => Some(format!(
                    "set the node version for volta in {file} as a number, such as 22.11.0"
                )),
                VoltaVersion::Set(_) | VoltaVersion::Unset => None,
            },
        }
    }

    /// Work out how to install the version that the project asks for.
    pub(super) fn plan(&self, checker: &GapChecker<'_>) -> ManagedInstall {
        let root = checker.project_root();
        let lookup = |command: &str| vec![command.to_string()];
        let (command, lookups) = match self.manager {
            VersionManager::Mise => return self.plan_mise(checker),
            VersionManager::Volta => return plan_volta(root),
            VersionManager::Nvm => return plan_nvm(root),
            VersionManager::Asdf if self.tool == "elixir" => (
                self.template_command(),
                vec![
                    "asdf which erl".to_string(),
                    "asdf which elixir".to_string(),
                ],
            ),
            VersionManager::Asdf => (
                self.template_command(),
                lookup(&format!("asdf which {}", program_of(&self.tool))),
            ),
            VersionManager::Rbenv => (self.template_command(), lookup("rbenv which ruby")),
            VersionManager::Pyenv => (self.template_command(), lookup("pyenv which python3")),
            VersionManager::Fnm => (
                self.template_command(),
                lookup("fnm exec -- sh -c 'command -v node'"),
            ),
        };
        ManagedInstall {
            command,
            lookups,
            expected_version: None,
        }
    }

    fn plan_mise(&self, checker: &GapChecker<'_>) -> ManagedInstall {
        let setting = format!("{MISE_VERSION_FILES_SETTING}={} ", self.tool);
        let mut prefix = "";
        let mut specs = Vec::new();
        for tool in self.mise_tools() {
            specs.push(match mise_selection(tool, &setting, checker) {
                MiseSelection::Configured => tool.to_string(),
                MiseSelection::VersionFile => {
                    prefix = &setting;
                    tool.to_string()
                }
                MiseSelection::Nothing => format!("{tool}@latest"),
            });
        }
        let lookups = specs
            .iter()
            .map(|spec| {
                let tool = spec.split('@').next().unwrap_or(spec);
                format!(
                    "folder=\"$({prefix}mise where {spec})\" && echo \"$folder/bin/{}\"",
                    program_of(tool)
                )
            })
            .collect();
        ManagedInstall {
            command: format!("{prefix}mise install {}", specs.join(" ")),
            lookups,
            expected_version: None,
        }
    }

    /// Return the setting with which mise templates read the version files of a language.
    fn mise_version_files(&self) -> String {
        match self.tool.as_str() {
            "ruby" | "node" | "python" => format!("{MISE_VERSION_FILES_SETTING}={} ", self.tool),
            _ => String::new(),
        }
    }

    fn mise_tools(&self) -> Vec<&str> {
        match self.tool.as_str() {
            "elixir" => vec!["erlang", "elixir"],
            tool => vec![tool],
        }
    }

    fn asdf_name(&self) -> &str {
        match self.tool.as_str() {
            "node" => "nodejs",
            tool => tool,
        }
    }
}

impl ManagedInstall {
    /// Return the installed programs, or `None` when the version manager can't find one of
    /// them.
    pub(super) fn find(&self, checker: &GapChecker<'_>) -> Option<Vec<PathBuf>> {
        self.lookups
            .iter()
            .map(|lookup| {
                let printed = checker.query(lookup)?;
                let program = PathBuf::from(printed.lines().last()?.trim());
                let is_program =
                    program.is_absolute() && program.is_file() && is_executable(&program);
                (is_program && self.is_expected(program.parent()?)).then_some(program)
            })
            .collect()
    }

    fn is_expected(&self, folder: &Path) -> bool {
        self.expected_version.as_deref().is_none_or(|expected| {
            folder.iter().filter_map(|part| part.to_str()).any(|part| {
                part.strip_prefix(expected)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
            })
        })
    }
}

fn plan_volta(project_root: &Path) -> ManagedInstall {
    let version = match volta_version(project_root) {
        VoltaVersion::Set(version) => version,
        VoltaVersion::Unset | VoltaVersion::Unreadable(_) => "lts".to_string(),
    };
    ManagedInstall {
        command: format!("volta install {}", shell_quote(&format!("node@{version}"))),
        lookups: vec!["volta which node".to_string()],
        expected_version: version
            .starts_with(|c: char| c.is_ascii_digit())
            .then_some(version),
    }
}

fn plan_nvm(project_root: &Path) -> ManagedInstall {
    let version = if version_in(project_root, ".nvmrc").is_some() {
        String::new()
    } else {
        let version = version_in(project_root, ".node-version").unwrap_or("node".to_string());
        format!(" {}", shell_quote(&version))
    };
    ManagedInstall {
        command: format!("{LOAD_NVM}nvm install{version}"),
        lookups: vec![format!("{LOAD_NVM}nvm which{version}")],
        expected_version: None,
    }
}

enum MiseSelection {
    /// mise selects a version by itself.
    Configured,
    /// mise selects the project's version only when it is told to read version files.
    VersionFile,
    /// Nothing selects a version.
    Nothing,
}

fn mise_selection(tool: &str, setting: &str, checker: &GapChecker<'_>) -> MiseSelection {
    let root = checker.project_root();
    let version_files: &[&str] = match tool {
        "ruby" => &[".ruby-version"],
        "node" => &[".node-version", ".nvmrc"],
        "python" => &[".python-version"],
        _ => &[],
    };
    let has_version_file = version_files
        .iter()
        .any(|file| version_in(root, file).is_some());
    let selected =
        |prefix: &str| checker.query(&format!("{prefix}mise ls --current --json {tool}"));
    let Some(by_itself) = selected("") else {
        return selection_without_mise(root, tool, has_version_file);
    };
    let selects_nothing = |listing: &str| matches!(listing, "" | "[]");
    if has_version_file {
        let with_files = selected(setting).unwrap_or_default();
        if !selects_nothing(&with_files) && with_files != by_itself {
            return MiseSelection::VersionFile;
        }
    }
    if selects_nothing(&by_itself) {
        MiseSelection::Nothing
    } else {
        MiseSelection::Configured
    }
}

fn selection_without_mise(root: &Path, tool: &str, has_version_file: bool) -> MiseSelection {
    let has_config = tool_versions_name(root, tool)
        || ["mise.toml", ".mise.toml", ".config/mise.toml"]
            .iter()
            .any(|file| root.ancestors().any(|folder| folder.join(file).is_file()));
    if has_config {
        MiseSelection::Configured
    } else if has_version_file {
        MiseSelection::VersionFile
    } else {
        MiseSelection::Nothing
    }
}

fn program_of(tool: &str) -> &str {
    match tool {
        "python" => "python3",
        "erlang" => "erl",
        tool => tool,
    }
}

#[cfg(test)]
mod tests;
