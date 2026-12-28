//! Environment probe for discovering version managers and tools.
//!
//! The biggest source of false negatives in requirement checking is version
//! managers (nvm, rbenv, pyenv, mise) not being on PATH in non-interactive
//! shells. Rust's `Command::new()` spawns a non-interactive, non-login shell
//! where those initializations haven't run.
//!
//! The `EnvironmentProbe` runs before requirement checking to discover tools
//! at well-known locations, producing an augmented PATH that subsequent checks
//! use.
//!
//! # Example
//!
//! ```no_run
//! use bivvy::requirements::probe::EnvironmentProbe;
//!
//! let probe = EnvironmentProbe::run();
//! // Use augmented PATH for subsequent tool lookups
//! for path in probe.augmented_path() {
//!     println!("Additional PATH entry: {}", path.display());
//! }
//! for mgr in probe.inactive_managers() {
//!     println!("{} found at {} but not active", mgr.name, mgr.install_path.display());
//! }
//! ```

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The environment that a probe looks at, instead of that of the running process.
#[derive(Debug, Clone, Default)]
pub struct ProbeEnvironment {
    /// All environment variables. `PATH` and `HOME` decide where tools are looked for.
    pub vars: HashMap<String, String>,
    /// The folders in which Homebrew may be installed.
    pub homebrew_prefixes: Vec<PathBuf>,
}

impl ProbeEnvironment {
    fn path(&self) -> Vec<PathBuf> {
        self.vars
            .get("PATH")
            .map(|path| std::env::split_paths(path).collect())
            .unwrap_or_default()
    }

    fn home(&self) -> PathBuf {
        PathBuf::from(self.vars.get("HOME").map_or("/", String::as_str))
    }
}

/// A version manager detected as installed but not active in the current shell.
#[derive(Debug, Clone)]
pub struct InactiveManager {
    /// Manager name (e.g., "nvm", "rbenv", "mise").
    pub name: String,
    /// Root install path (e.g., ~/.nvm, ~/.rbenv).
    pub install_path: PathBuf,
    /// Shell command to activate this manager.
    pub activation: String,
}

/// Result of probing the environment for version managers and tools.
///
/// The probe checks environment variables first, then falls back to default
/// paths. This handles relocatable managers (e.g., `NVM_DIR=/opt/nvm`).
#[derive(Debug, Clone)]
pub struct EnvironmentProbe {
    /// Additional PATH entries discovered from known version manager locations.
    augmented_path: Vec<PathBuf>,
    /// Version managers detected as installed but not active.
    inactive_managers: Vec<InactiveManager>,
    /// Names of all version managers found.
    found_managers: Vec<String>,
    /// The environment to use, unless it is that of the running process.
    environment: Option<ProbeEnvironment>,
}

/// Definition of a version manager to probe for.
struct ManagerDef {
    name: &'static str,
    env_var: Option<&'static str>,
    default_paths: &'static [&'static str],
    binary_subpath: &'static str,
    path_subpaths: &'static [&'static str],
    activation: &'static str,
}

/// Folders in the home folder in which installers put programs.
const HOME_PROGRAM_FOLDERS: [&str; 2] = [".local/bin", ".cargo/bin"];

/// Folders of a Homebrew prefix with programs. Homebrew doesn't link `postgresql@16`
/// into `bin`.
const HOMEBREW_PROGRAM_FOLDERS: [&str; 3] = ["bin", "sbin", "opt/postgresql@16/bin"];

/// Known version manager definitions.
const MANAGER_DEFS: &[ManagerDef] = &[
    ManagerDef {
        name: "mise",
        env_var: Some("MISE_DATA_DIR"),
        default_paths: &[".local/share/mise"],
        binary_subpath: "bin/mise",
        path_subpaths: &["bin"],
        activation: "eval \"$(mise activate bash)\"",
    },
    ManagerDef {
        name: "mise-local",
        env_var: None,
        default_paths: &[".local/bin"],
        binary_subpath: "mise",
        path_subpaths: &[],
        activation: "eval \"$(mise activate bash)\"",
    },
    ManagerDef {
        name: "nvm",
        env_var: Some("NVM_DIR"),
        default_paths: &[".nvm"],
        binary_subpath: "nvm.sh",
        path_subpaths: &[],
        activation: "source $NVM_DIR/nvm.sh",
    },
    ManagerDef {
        name: "rbenv",
        env_var: Some("RBENV_ROOT"),
        default_paths: &[".rbenv"],
        binary_subpath: "bin/rbenv",
        path_subpaths: &["bin", "shims"],
        activation: "eval \"$(rbenv init -)\"",
    },
    ManagerDef {
        name: "pyenv",
        env_var: Some("PYENV_ROOT"),
        default_paths: &[".pyenv"],
        binary_subpath: "bin/pyenv",
        path_subpaths: &["bin", "shims"],
        activation: "eval \"$(pyenv init -)\"",
    },
    ManagerDef {
        name: "volta",
        env_var: Some("VOLTA_HOME"),
        default_paths: &[".volta"],
        binary_subpath: "bin/volta",
        path_subpaths: &["bin"],
        activation: "export PATH=\"$VOLTA_HOME/bin:$PATH\"",
    },
    ManagerDef {
        name: "homebrew",
        env_var: Some("HOMEBREW_PREFIX"),
        #[cfg(target_arch = "aarch64")]
        default_paths: &[],
        #[cfg(not(target_arch = "aarch64"))]
        default_paths: &[],
        binary_subpath: "bin/brew",
        path_subpaths: &["bin", "sbin"],
        activation: "eval \"$(brew shellenv)\"",
    },
];

/// Check whether a file has executable permission bits set.
#[cfg(unix)]
pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match path.metadata() {
        Ok(m) => m.permissions().mode() & 0o111 != 0,
        Err(e) => {
            tracing::debug!("is_executable: metadata({:?}) failed: {}", path, e);
            false
        }
    }
}

/// On Windows, executability is determined by file extension, not permission bits.
#[cfg(not(unix))]
pub fn is_executable(_path: &Path) -> bool {
    true
}

/// Resolve a tool's binary path by iterating over PATH entries.
///
/// Returns the first match that exists and is executable. Does NOT use
/// the `which` command — `which` behavior varies across systems and
/// is sometimes a shell builtin with inconsistent error handling.
pub fn resolve_tool_path(tool: &str, path_entries: &[PathBuf]) -> Option<PathBuf> {
    for dir in path_entries {
        let candidate = dir.join(tool);
        if candidate.is_file() && is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Probe a single manager location, checking env var first then default paths.
///
/// Returns the install root path if the manager's binary is found.
pub fn probe_manager_location<F>(
    env_var: Option<&str>,
    default_paths: &[PathBuf],
    binary_subpath: &str,
    env_fn: &F,
) -> Option<PathBuf>
where
    F: Fn(&str) -> Result<String, std::env::VarError>,
{
    if let Some(var) = env_var {
        if let Ok(val) = env_fn(var) {
            let path = PathBuf::from(val);
            if path.join(binary_subpath).exists() {
                return Some(path);
            }
        }
    }

    for default in default_paths {
        if default.join(binary_subpath).exists() {
            return Some(default.clone());
        }
    }

    None
}

/// Parse the system PATH environment variable into a list of directories.
pub fn parse_system_path() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default()
}

impl EnvironmentProbe {
    /// Probe the environment using actual environment variables and filesystem.
    pub fn run() -> Self {
        Self::run_with_env(|key: &str| std::env::var(key))
    }

    /// Probe the environment with a custom env var lookup function.
    ///
    /// This allows testing without modifying actual environment variables.
    pub fn run_with_env<F>(env_fn: F) -> Self
    where
        F: Fn(&str) -> Result<String, std::env::VarError>,
    {
        let home = crate::sys::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        Self::look_around(
            &home,
            &parse_system_path(),
            homebrew_default_prefixes(),
            env_fn,
        )
    }

    /// Probe exactly the given environment and nothing of the running process.
    pub fn for_environment(environment: ProbeEnvironment) -> Self {
        let probe = Self::look_around(
            &environment.home(),
            &environment.path(),
            environment.homebrew_prefixes.clone(),
            |name: &str| {
                environment
                    .vars
                    .get(name)
                    .cloned()
                    .ok_or(std::env::VarError::NotPresent)
            },
        );
        Self {
            environment: Some(environment),
            ..probe
        }
    }

    fn look_around<F>(
        home: &Path,
        system_path: &[PathBuf],
        homebrew_prefixes: Vec<PathBuf>,
        env_fn: F,
    ) -> Self
    where
        F: Fn(&str) -> Result<String, std::env::VarError>,
    {
        let mut augmented_path = Vec::new();
        let mut inactive_managers = Vec::new();
        let mut found_managers = Vec::new();

        for def in MANAGER_DEFS {
            if let Some(result) = probe_manager(home, def, &env_fn, system_path) {
                found_managers.push(def.name.to_string());
                for path in &result.path_additions {
                    if !system_path.contains(path) && !augmented_path.contains(path) {
                        augmented_path.push(path.clone());
                    }
                }
                if !result.already_on_path {
                    inactive_managers.push(InactiveManager {
                        name: def.name.to_string(),
                        install_path: result.install_path,
                        activation: def.activation.to_string(),
                    });
                }
            }
        }

        let own_prefix = env_fn("HOMEBREW_PREFIX").ok().map(PathBuf::from);
        for prefix in own_prefix.into_iter().chain(homebrew_prefixes) {
            let brew = prefix.join("bin/brew");
            if brew.is_file() && is_executable(&brew) {
                for subfolder in HOMEBREW_PROGRAM_FOLDERS {
                    add_folder(prefix.join(subfolder), system_path, &mut augmented_path);
                }
            }
        }

        for folder in HOME_PROGRAM_FOLDERS {
            add_folder(home.join(folder), system_path, &mut augmented_path);
        }

        Self {
            augmented_path,
            inactive_managers,
            found_managers,
            environment: None,
        }
    }

    /// Return the PATH of the environment, without what the probe discovered.
    pub fn system_path(&self) -> Vec<PathBuf> {
        match &self.environment {
            Some(environment) => environment.path(),
            None => parse_system_path(),
        }
    }

    /// Return the variables that a command run for this environment needs, unless it
    /// is the environment of the running process.
    pub fn variables(&self) -> Option<&HashMap<String, String>> {
        self.environment
            .as_ref()
            .map(|environment| &environment.vars)
    }

    /// Get the additional PATH entries discovered by the probe.
    pub fn augmented_path(&self) -> &[PathBuf] {
        &self.augmented_path
    }

    /// Get the list of inactive version managers.
    pub fn inactive_managers(&self) -> &[InactiveManager] {
        &self.inactive_managers
    }

    /// Return whether a version manager is installed, on the PATH or elsewhere.
    pub fn has_manager(&self, name: &str) -> bool {
        self.found_managers.iter().any(|found| found == name)
            || resolve_tool_path(name, &self.full_path()).is_some()
    }

    /// Build a combined PATH: augmented entries prepended to system PATH.
    pub fn full_path(&self) -> Vec<PathBuf> {
        let system = self.system_path();
        let mut result = self.augmented_path.clone();
        result.extend(system);
        result
    }

    /// Probe again after an install, and add what is new to what was found before.
    pub fn refresh(&mut self) {
        let refreshed = match self.environment.take() {
            Some(environment) => Self::for_environment(environment),
            None => Self::run(),
        };
        self.environment = refreshed.environment;
        for folder in refreshed.augmented_path {
            if !self.augmented_path.contains(&folder) {
                self.augmented_path.push(folder);
            }
        }
        for manager in refreshed.inactive_managers {
            if !self
                .inactive_managers
                .iter()
                .any(|known| known.install_path == manager.install_path)
            {
                self.inactive_managers.push(manager);
            }
        }
        self.found_managers.extend(refreshed.found_managers);
    }
}

fn add_folder(folder: PathBuf, system_path: &[PathBuf], folders: &mut Vec<PathBuf>) {
    if folder.is_dir() && !system_path.contains(&folder) && !folders.contains(&folder) {
        folders.push(folder);
    }
}

/// Result of probing a single manager.
struct ProbeResult {
    install_path: PathBuf,
    path_additions: Vec<PathBuf>,
    already_on_path: bool,
}

/// Probe a single manager definition.
fn probe_manager<F>(
    home: &Path,
    def: &ManagerDef,
    env_fn: &F,
    system_path: &[PathBuf],
) -> Option<ProbeResult>
where
    F: Fn(&str) -> Result<String, std::env::VarError>,
{
    let install_path = if let Some(var) = def.env_var {
        if let Ok(val) = env_fn(var) {
            let path = PathBuf::from(val);
            if path.join(def.binary_subpath).exists() {
                Some(path)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let install_path = install_path.or_else(|| {
        for default in def.default_paths {
            let path = home.join(default);
            if path.join(def.binary_subpath).exists() {
                return Some(path);
            }
        }
        None
    })?;

    let path_additions: Vec<PathBuf> = def
        .path_subpaths
        .iter()
        .map(|sub| install_path.join(sub))
        .filter(|p| p.is_dir())
        .collect();

    let already_on_path = path_additions.iter().all(|p| system_path.contains(p));

    Some(ProbeResult {
        install_path,
        path_additions,
        already_on_path,
    })
}

/// Default Homebrew prefix paths to check (absolute, not relative to home).
fn homebrew_default_prefixes() -> Vec<PathBuf> {
    let mut prefixes = Vec::new();
    if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            prefixes.push(PathBuf::from("/opt/homebrew"));
        } else {
            prefixes.push(PathBuf::from("/usr/local"));
        }
    } else if cfg!(target_os = "linux") {
        prefixes.push(PathBuf::from("/home/linuxbrew/.linuxbrew"));
    }
    prefixes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Create a fake binary at a path (creates parent dirs as needed).
    fn create_fake_binary(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// Create a non-executable file at a path.
    #[cfg(unix)]
    fn create_non_executable_file(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, "not executable").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[test]
    fn resolve_tool_path_finds_first_match() {
        let temp = TempDir::new().unwrap();
        let dir_a = temp.path().join("a");
        let dir_b = temp.path().join("b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        create_fake_binary(&dir_a.join("ruby"));
        create_fake_binary(&dir_b.join("ruby"));

        let result = resolve_tool_path("ruby", &[dir_a.clone(), dir_b.clone()]);
        assert_eq!(result, Some(dir_a.join("ruby")));
    }

    #[test]
    fn resolve_tool_path_returns_none_when_not_found() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join("empty");
        fs::create_dir_all(&dir).unwrap();

        let result = resolve_tool_path("ruby", &[dir]);
        assert!(result.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_tool_path_skips_non_executable() {
        let temp = TempDir::new().unwrap();
        let dir_a = temp.path().join("a");
        let dir_b = temp.path().join("b");

        create_non_executable_file(&dir_a.join("ruby"));
        create_fake_binary(&dir_b.join("ruby"));

        let result = resolve_tool_path("ruby", &[dir_a.clone(), dir_b.clone()]);
        assert_eq!(result, Some(dir_b.join("ruby")));
    }

    #[cfg(unix)]
    #[test]
    fn is_executable_returns_true_for_executable_file() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("test_bin");
        create_fake_binary(&path);
        assert!(is_executable(&path));
    }

    #[cfg(unix)]
    #[test]
    fn is_executable_returns_false_for_non_executable_file() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("test_file");
        create_non_executable_file(&path);
        assert!(!is_executable(&path));
    }

    #[test]
    fn is_executable_returns_false_for_nonexistent_file() {
        assert!(!is_executable(Path::new("/nonexistent/path/to/file")));
    }

    #[test]
    fn probe_checks_env_var_before_default() {
        let temp = TempDir::new().unwrap();
        let custom_nvm = temp.path().join("custom-nvm");
        let default_nvm = temp.path().join("default-nvm");

        create_fake_binary(&custom_nvm.join("nvm.sh"));
        create_fake_binary(&default_nvm.join("nvm.sh"));

        let custom_nvm_str = custom_nvm.to_string_lossy().to_string();

        let result = probe_manager_location(
            Some("NVM_DIR"),
            std::slice::from_ref(&default_nvm),
            "nvm.sh",
            &|var| {
                if var == "NVM_DIR" {
                    Ok(custom_nvm_str.clone())
                } else {
                    Err(std::env::VarError::NotPresent)
                }
            },
        );

        assert_eq!(result, Some(custom_nvm));
    }

    #[test]
    fn probe_falls_back_to_default_when_env_unset() {
        let temp = TempDir::new().unwrap();
        let default_nvm = temp.path().join("default-nvm");
        create_fake_binary(&default_nvm.join("nvm.sh"));

        let result = probe_manager_location(
            Some("NVM_DIR"),
            std::slice::from_ref(&default_nvm),
            "nvm.sh",
            &|_| Err(std::env::VarError::NotPresent),
        );

        assert_eq!(result, Some(default_nvm));
    }

    #[test]
    fn probe_returns_none_when_nothing_found() {
        let result = probe_manager_location(
            Some("NVM_DIR"),
            &[PathBuf::from("/nonexistent/path")],
            "nvm.sh",
            &|_| Err(std::env::VarError::NotPresent),
        );

        assert!(result.is_none());
    }

    #[test]
    fn probe_respects_rbenv_root() {
        let temp = TempDir::new().unwrap();
        let custom_rbenv = temp.path().join("custom-rbenv");
        create_fake_binary(&custom_rbenv.join("bin/rbenv"));

        let custom_str = custom_rbenv.to_string_lossy().to_string();

        let result = probe_manager_location(Some("RBENV_ROOT"), &[], "bin/rbenv", &|var| {
            if var == "RBENV_ROOT" {
                Ok(custom_str.clone())
            } else {
                Err(std::env::VarError::NotPresent)
            }
        });

        assert_eq!(result, Some(custom_rbenv));
    }

    #[test]
    fn probe_augments_path_with_discovered_locations() {
        let temp = TempDir::new().unwrap();
        let fake_home = temp.path();

        let rbenv_root = fake_home.join(".rbenv");
        create_fake_binary(&rbenv_root.join("bin/rbenv"));
        fs::create_dir_all(rbenv_root.join("shims")).unwrap();

        let system_path: Vec<PathBuf> = vec![];
        let def = ManagerDef {
            name: "rbenv",
            env_var: None,
            default_paths: &[],
            binary_subpath: "bin/rbenv",
            path_subpaths: &["bin", "shims"],
            activation: "eval \"$(rbenv init -)\"",
        };

        let path_additions: Vec<PathBuf> = def
            .path_subpaths
            .iter()
            .map(|sub| rbenv_root.join(sub))
            .filter(|p| p.is_dir())
            .collect();

        assert!(path_additions.contains(&rbenv_root.join("bin")));
        assert!(path_additions.contains(&rbenv_root.join("shims")));
        for p in &path_additions {
            assert!(!system_path.contains(p));
        }
    }

    #[test]
    fn probe_manager_location_finds_binary_at_subpath() {
        let temp = TempDir::new().unwrap();
        let manager_root = temp.path().join("manager");
        create_fake_binary(&manager_root.join("bin/tool"));

        let result = probe_manager_location(
            None,
            std::slice::from_ref(&manager_root),
            "bin/tool",
            &|_| Err(std::env::VarError::NotPresent),
        );

        assert_eq!(result, Some(manager_root));
    }

    #[test]
    fn probe_env_var_with_nonexistent_path_falls_through() {
        let temp = TempDir::new().unwrap();
        let default_path = temp.path().join("default");
        create_fake_binary(&default_path.join("bin/tool"));

        let result = probe_manager_location(
            Some("CUSTOM_ROOT"),
            std::slice::from_ref(&default_path),
            "bin/tool",
            &|var| {
                if var == "CUSTOM_ROOT" {
                    Ok("/nonexistent/path".to_string())
                } else {
                    Err(std::env::VarError::NotPresent)
                }
            },
        );

        assert_eq!(result, Some(default_path));
    }

    #[test]
    fn full_path_prepends_augmented() {
        let probe = EnvironmentProbe {
            augmented_path: vec![PathBuf::from("/extra/bin")],
            inactive_managers: vec![],
            found_managers: vec![],
            environment: None,
        };

        let full = probe.full_path();
        assert_eq!(full[0], PathBuf::from("/extra/bin"));
        assert!(full.len() > 1 || std::env::var_os("PATH").is_none());
    }

    #[test]
    fn probe_for_an_environment_ignores_the_running_process() {
        let temp = TempDir::new().unwrap();
        let bin = temp.path().join("bin");
        let home = temp.path().join("home");
        let prefix = temp.path().join("homebrew");
        create_fake_binary(&home.join(".rbenv/bin/rbenv"));
        create_fake_binary(&prefix.join("bin/brew"));
        let mut probe = EnvironmentProbe::for_environment(ProbeEnvironment {
            vars: HashMap::from([
                ("PATH".to_string(), bin.display().to_string()),
                ("HOME".to_string(), home.display().to_string()),
            ]),
            homebrew_prefixes: vec![prefix.clone()],
        });

        assert_eq!(
            probe.full_path(),
            [home.join(".rbenv/bin"), prefix.join("bin"), bin.clone()]
        );
        assert_eq!(probe.system_path(), [bin]);
        assert_eq!(probe.inactive_managers()[0].name, "rbenv");

        create_fake_binary(&home.join(".pyenv/bin/pyenv"));
        probe.refresh();
        assert!(probe.full_path().contains(&home.join(".pyenv/bin")));
        assert_eq!(probe.full_path().len(), 4);
    }

    #[test]
    fn empty_probe_has_no_augmented_path() {
        let probe = EnvironmentProbe {
            augmented_path: vec![],
            inactive_managers: vec![],
            found_managers: vec![],
            environment: None,
        };

        assert!(probe.augmented_path().is_empty());
        assert!(probe.inactive_managers().is_empty());
    }

    #[test]
    fn inactive_manager_fields_accessible() {
        let mgr = InactiveManager {
            name: "nvm".to_string(),
            install_path: PathBuf::from("/home/user/.nvm"),
            activation: "source $NVM_DIR/nvm.sh".to_string(),
        };
        assert_eq!(mgr.name, "nvm");
        assert_eq!(mgr.install_path, PathBuf::from("/home/user/.nvm"));
        assert!(mgr.activation.contains("nvm.sh"));
    }
}
