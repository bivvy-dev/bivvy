//! A pretend machine whose install programs only copy files in a temporary folder.
//!
//! No real installer can run, because the only programs on its PATH are stand-ins
//! and the few system programs that they need.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use bivvy::registry::Registry;
use bivvy::requirements::checker::GapChecker;
use bivvy::requirements::install_environment::{context_for, InstallEnvironment};
use bivvy::requirements::installer::{handle_gaps, GapsOutcome, InstallerContext};
use bivvy::requirements::probe::{EnvironmentProbe, ProbeEnvironment};
use bivvy::requirements::registry::{Platform, RequirementRegistry};
use bivvy::requirements::status::GapResult;
use bivvy::ui::MockUI;
use tempfile::TempDir;

use crate::stand_in_managers;

const SYSTEM_PROGRAMS: [&str; 5] = ["sh", "mkdir", "cp", "cat", "chmod"];
const MANAGED_PROGRAMS: [&str; 5] = ["ruby", "node", "python3", "erl", "php"];

/// What installing does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Install {
    Works,
    Fails,
    /// The installer succeeds but doesn't provide the tool.
    LeavesItMissing,
}

pub struct Machine {
    temp: TempDir,
    install: Install,
    vars: HashMap<String, String>,
    pub project_vars: HashMap<String, String>,
    pub has_network: bool,
    /// Folders at the end of the PATH.
    pub last_on_path: Vec<PathBuf>,
}

pub struct Installed {
    pub outcome: GapsOutcome,
    pub questions: Vec<String>,
    /// The install commands that the stand-ins received.
    pub calls: Vec<String>,
    pub warnings: Vec<String>,
    /// The program that a later install command in the project finds.
    pub found: Option<PathBuf>,
    /// Whether the tool is available according to bivvy after the install.
    pub available: bool,
}

impl Machine {
    pub fn new(install: Install) -> Self {
        let machine = Self {
            temp: TempDir::new().unwrap(),
            install,
            vars: HashMap::new(),
            project_vars: HashMap::new(),
            has_network: true,
            last_on_path: Vec::new(),
        };
        for folder in ["bin", "usr/bin", "home", "project"] {
            fs::create_dir_all(machine.path(folder)).unwrap();
        }
        for program in SYSTEM_PROGRAMS {
            let real = ["/bin", "/usr/bin"]
                .iter()
                .map(|folder| Path::new(folder).join(program))
                .find(|path| path.exists())
                .unwrap();
            symlink(real, machine.path("bin").join(program)).unwrap();
        }
        for program in MANAGED_PROGRAMS {
            machine.script(&format!("downloads/{program}"), "exit 0");
        }
        machine.script("downloads/elixir", "erl");
        machine
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    /// Set an environment variable for everything that runs on the machine.
    pub fn set_var(&mut self, name: &str, value: &str) {
        self.vars.insert(name.to_string(), value.to_string());
    }

    /// Write a file below the temporary folder.
    pub fn write(&self, path: &str, content: &str) {
        let file = self.path(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }

    pub fn project_files(&self) -> Vec<String> {
        let mut files: Vec<String> = fs::read_dir(self.path("project"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        files
    }

    /// Add an executable shell script. In it, @LOG@ records how the script was called.
    pub fn script(&self, path: &str, body: &str) {
        let file = self.path(path);
        let name = file.file_name().unwrap().to_str().unwrap().to_string();
        let log = format!(
            "printf '%s\\n' \"{name}${{*:+ $*}}\" >> '{}'",
            self.path("calls.log").display()
        );
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            format!("#!/bin/sh\n{}\n", body.replace("@LOG@", &log)),
        )
        .unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Return the shell commands with which a stand-in installs a program at `path`.
    pub fn installs(&self, path: &str) -> String {
        match self.install {
            Install::Fails => "exit 1".to_string(),
            Install::LeavesItMissing => ":".to_string(),
            Install::Works => {
                let target = self.path(path);
                let program = target.file_name().unwrap().to_str().unwrap();
                self.script(&format!("downloads/{program}"), "exit 0");
                format!(
                    "mkdir -p '{}' && cp '{}' '{}'",
                    target.parent().unwrap().display(),
                    self.path("downloads").join(program).display(),
                    target.display()
                )
            }
        }
    }

    /// Add a stand-in `curl` that downloads an install script for a program at `path`.
    pub fn curl_that_installs(&self, path: &str) {
        let download = self.path("install.sh");
        fs::write(&download, format!("{}\n", self.installs(path))).unwrap();
        self.script("bin/curl", &format!("@LOG@\ncat '{}'", download.display()));
    }

    /// Add a `curl` that can't download anything.
    pub fn curl_without_a_connection(&self) {
        self.script("bin/curl", "@LOG@\nexit 22");
    }

    /// Add a stand-in version manager. The programs it installs come from `downloads`.
    pub fn version_manager(&self, name: &str) {
        let path = match name {
            "nvm" => "home/.nvm/stand-in/nvm".to_string(),
            name => format!("bin/{name}"),
        };
        self.version_manager_at(name, &path);
        if name == "nvm" {
            self.write(
                "home/.nvm/nvm.sh",
                &format!("nvm() {{ '{}' \"$@\"; }}\n", self.path(&path).display()),
            );
        }
    }

    pub fn version_manager_at(&self, name: &str, path: &str) {
        let install = match self.install {
            Install::Fails => "exit 1".to_string(),
            Install::LeavesItMissing => ":".to_string(),
            Install::Works => format!(
                "mkdir -p \"$folder\" && cp '{}'/\"$program\" \"$folder/\"",
                self.path("downloads").display()
            ),
        };
        self.script(path, &stand_in_managers::script(name, &install));
    }

    fn vars(&self) -> HashMap<String, String> {
        let path = [self.path("bin"), self.path("usr/bin")]
            .into_iter()
            .chain(self.last_on_path.clone());
        let path = std::env::join_paths(path).unwrap();
        let mut vars = self.vars.clone();
        vars.insert("PATH".to_string(), path.into_string().unwrap());
        vars.insert("HOME".to_string(), self.path("home").display().to_string());
        vars
    }

    /// Run a command in a shell that knows only the stand-ins, and return whether it worked.
    pub fn runs(&self, command: &str) -> bool {
        let path = format!(
            "{}:{}",
            self.path("homebrew/bin").display(),
            self.path("bin").display()
        );
        Command::new("/bin/sh")
            .args(["-c", command])
            .current_dir(self.path("project"))
            .env_clear()
            .envs(self.vars())
            .env("PATH", path)
            .output()
            .unwrap()
            .status
            .success()
    }

    fn context(&self, platform: Platform) -> InstallerContext {
        let has_network = self.has_network;
        InstallerContext {
            check_network: Box::new(move || has_network),
            ..context_for(InstallEnvironment {
                project_root: self.path("project"),
                vars: self.vars(),
                project_vars: self.project_vars.clone(),
                secret_env: Vec::new(),
                templates: Registry::new(None).unwrap(),
                platform,
            })
        }
    }

    /// Install a missing tool the way a step that requires it does, and answer yes.
    pub fn install(&self, tool: &str, requirements: &str, platform: Platform) -> Installed {
        self.provide(tool, requirements, platform, true)
    }

    /// Do the same in a run in which nobody can be asked.
    pub fn provide_without_asking(&self, tool: &str) -> Installed {
        self.provide(tool, "{}", Platform::Linux, false)
    }

    fn provide(
        &self,
        tool: &str,
        requirements: &str,
        platform: Platform,
        interactive: bool,
    ) -> Installed {
        let registry =
            RequirementRegistry::new().with_custom(&serde_yaml::from_str(requirements).unwrap());
        let probe = EnvironmentProbe::for_environment(ProbeEnvironment {
            vars: self.vars(),
            homebrew_prefixes: vec![self.path("homebrew")],
        });
        let project = self.path("project");
        let mut checker = GapChecker::new(&registry, &probe, &project);
        let gaps = [GapResult {
            requirement: tool.to_string(),
            status: checker.check_one(tool),
        }];
        let context = self.context(platform);
        let mut ui = MockUI::new();
        ui.set_interactive(interactive);
        ui.set_default_prompt_response("yes");
        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, interactive, &context).unwrap();
        let found = self.find(program_of(tool), &context);
        Installed {
            outcome,
            questions: ui.questions_shown().to_vec(),
            calls: self.install_calls(),
            warnings: ui.warnings().to_vec(),
            found,
            available: checker.check_one(tool).is_satisfied(),
        }
    }

    fn find(&self, program: &str, context: &InstallerContext) -> Option<PathBuf> {
        let found = self.path("found.txt");
        (context.run_command)(&format!("command -v {program} > '{}'", found.display()));
        fs::read_to_string(found)
            .ok()
            .filter(|path| !path.trim().is_empty())
            .map(|path| PathBuf::from(path.trim()))
    }

    fn install_calls(&self) -> Vec<String> {
        fs::read_to_string(self.path("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

fn program_of(tool: &str) -> &str {
    match tool {
        "python" => "python3",
        "rust" => "rustc",
        "postgres" => "psql",
        "redis" => "redis-cli",
        tool => tool,
    }
}
