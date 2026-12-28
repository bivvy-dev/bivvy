//! A project that runs a built-in template against stand-ins for the tools it calls.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::reuse_project::{
    edit_in, one_step, Case, ForcedRun, Report, ReuseProject, FOLDER_CASES, TREE_CASES,
};
use crate::support::{bivvy_cmd, combined_output, init_git_project};

pub const BOTH_MODES: [Case; 2] = [FOLDER_CASES[0], TREE_CASES[0]];

/// The step every [`TemplateProject`] runs.
pub const STEP: &str = "step";

/// Adds one to the count of times the step's command ran.
pub const COUNT: &str = "printf 'run\\n' >> '{outside}step.count'";

/// The arguments a stand-in accepts, and the shell command it runs for them.
pub type Reply<'a> = (&'a str, &'a str);

/// Files of a project, each with its path and content.
pub type Files<'a> = &'a [(&'a str, &'a str)];

/// Stand-in programs, each with its name and replies.
pub type Tools<'a> = &'a [(&'a str, &'a [Reply<'a>])];

const INSTALLERS_THAT_MAY_EXIST: [&str; 8] = [
    "sudo", "gem", "bundle", "pip", "pip3", "apt-get", "yum", "dnf",
];

pub struct TemplateProject {
    pub project: ReuseProject,
}

impl TemplateProject {
    /// Create a git project with one step that uses `template`. `fields` are added to the step.
    ///
    /// Each tool only knows its replies and how to report a version. `{outside}` in a reply
    /// is a folder beside the project. A tool called `./name` is part of the project.
    pub fn new(
        case: Case,
        template: &str,
        fields: &str,
        files: &[(&str, &str)],
        tools: &[(&str, &[Reply<'_>])],
    ) -> Self {
        let config = one_step(STEP, &format!("template: {template}\n{fields}"));
        let created = Self {
            project: ReuseProject::without_git(case, "", &config),
        };
        for (path, content) in files {
            created.project.edit(path, content);
        }
        for name in INSTALLERS_THAT_MAY_EXIST {
            created.add_tool(name, &[]);
        }
        for (name, replies) in tools {
            created.add_tool(name, replies);
        }
        let project = &created.project;
        let config = project.read(".bivvy/config.yml");
        init_git_project(&project.root, &project.home, &config);
        created
    }

    fn add_tool(&self, name: &str, replies: &[Reply<'_>]) {
        let location = match name.strip_prefix("./") {
            Some(in_project) => self.project.root.join(in_project),
            None => self.tools_folder().join(name),
        };
        let replies: String = replies
            .iter()
            .map(|(arguments, command)| format!("  '{arguments}') {command} ;;\n"))
            .collect();
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in\n{replies}  --version|-version|-v|version|info) echo '{name} 1.0.0' ;;\n  *) echo \"{name} $*\" >> '{{outside}}unexpected'; exit 97 ;;\nesac\n"
        )
        .replace("{outside}", self.project.outside("").to_str().unwrap());
        fs::create_dir_all(location.parent().unwrap()).unwrap();
        fs::write(&location, script).unwrap();
        fs::set_permissions(&location, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn tools_folder(&self) -> PathBuf {
        self.project.outside("bin")
    }

    fn search_path(&self) -> String {
        format!(
            "{}:/usr/bin:/bin:/usr/sbin:/sbin",
            self.tools_folder().display()
        )
    }

    pub fn run(&self) -> Report {
        self.run_with(&[], &[])
    }

    pub fn run_with(&self, args: &[&str], env: &[(&str, &str)]) -> Report {
        self.run_from(&self.project.root, args, env)
    }

    /// Run in `shell`, and return the exit code and everything bivvy printed.
    pub fn run_as_text(&self, shell: &str) -> (Option<i32>, String) {
        let path = self.search_path();
        let output = bivvy_cmd(&self.project.root, &self.project.home)
            .args(["run", "--non-interactive"])
            .envs([("PATH", path.as_str()), ("SHELL", shell)])
            .output()
            .unwrap();
        self.assert_only_known_commands_ran();
        (output.status.code(), combined_output(&output))
    }

    fn assert_only_known_commands_ran(&self) {
        let unexpected = fs::read_to_string(self.project.outside("unexpected")).unwrap_or_default();
        assert_eq!(unexpected, "", "commands no stand-in knows");
    }

    /// Run a shell script in the project folder.
    pub fn shell(&self, script: &str) {
        let script = script.replace("{outside}", self.project.outside("").to_str().unwrap());
        let status = Command::new("sh")
            .args(["-ec", &script])
            .current_dir(&self.project.root)
            .status()
            .unwrap();
        assert!(status.success(), "{script}");
    }

    pub fn run_in(&self, folder: &Path) -> Report {
        self.run_from(folder, &[], &[])
    }

    fn run_from(&self, folder: &Path, args: &[&str], env: &[(&str, &str)]) -> Report {
        let path = self.search_path();
        let nvm = self.project.home.join(".nvm");
        let mut variables = vec![
            ("PATH", path.as_str()),
            ("SHELL", "/bin/bash"),
            ("NVM_DIR", nvm.to_str().unwrap()),
        ];
        variables.extend(env);
        let report = self.project.run_in(folder, args, &variables);
        self.assert_only_known_commands_ran();
        report
    }

    /// Start a forced run whose command waits, and kill bivvy while it does.
    pub fn kill_forced_run(&self) {
        let path = self.search_path();
        let variables = [("PATH", path.as_str()), ("SHELL", "/bin/bash")];
        ForcedRun::start_with_env(&self.project, STEP, &variables).kill();
    }

    pub fn commit(&self, message: &str) {
        self.project.git(&["add", "."]);
        self.project.git(&["commit", "-m", message]);
    }

    pub fn remove(&self, path: &str) {
        let location = self.project.root.join(path);
        if location.is_dir() {
            fs::remove_dir_all(location).unwrap();
        } else {
            fs::remove_file(location).unwrap();
        }
    }

    pub fn runs(&self) -> usize {
        self.project.count(STEP)
    }

    pub fn edit(&self, path: &str, content: &str) {
        edit_in(&self.project.root, path, content);
    }
}

pub const NODE: (&str, &[Reply<'static>]) = ("node", &[]);

/// The shells that run a step's command on the systems bivvy supports.
pub fn shells() -> Vec<&'static str> {
    let known = ["/bin/bash", "/bin/zsh"];
    known
        .into_iter()
        .filter(|shell| Path::new(shell).exists())
        .collect()
}

macro_rules! installs {
    ($($written:literal),*) => {
        concat!("printf 'run\\n' >> '{outside}step.count'; ", $($written),*)
    };
}

macro_rules! remembers {
    ($files:literal) => {
        concat!(
            "printf 'run\\n' >> '{outside}step.count'; cat ",
            $files,
            " > '{outside}installed'"
        )
    };
}

macro_rules! still_installed {
    ($files:literal) => {
        concat!("cat ", $files, " | cmp -s - '{outside}installed'")
    };
}

pub(crate) use {installs, remembers, still_installed};
