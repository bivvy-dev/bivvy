use std::collections::HashMap;
use std::fs;

use tempfile::TempDir;

use crate::requirements::checker::GapChecker;
use crate::requirements::probe::{EnvironmentProbe, ProbeEnvironment};
use crate::requirements::registry::RequirementRegistry;
use crate::requirements::status::RequirementStatus;

/// A machine on which only the given files, in the folders `bin`, `usr/bin` and
/// `home`, are installed.
struct Machine {
    temp: TempDir,
}

impl Machine {
    fn with(files: &[&str]) -> Self {
        let machine = Self {
            temp: TempDir::new().unwrap(),
        };
        for file in files {
            machine.install(file);
        }
        machine
    }

    fn install(&self, file: &str) {
        let path = self.temp.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn write(&self, file: &str, content: &str) {
        fs::write(self.temp.path().join(file), content).unwrap();
    }

    /// Choose a version in the file that `manager` reads for `tool`.
    fn choose_version(&self, tool: &str, manager: &str) {
        match manager {
            "rbenv" => self.write(".ruby-version", "3.2.2\n"),
            "pyenv" => self.write(".python-version", "3.12.1\n"),
            "fnm" => self.write(".node-version", "20.11.1\n"),
            "nvm" => self.write(".nvmrc", "20.11.1\n"),
            "asdf" => {
                let name = if tool == "node" { "nodejs" } else { tool };
                self.write(".tool-versions", &format!("{name} 3.2.2\n"));
            }
            _ => {}
        }
    }

    fn probe(&self) -> EnvironmentProbe {
        let folder = |name: &str| self.temp.path().join(name);
        let path = std::env::join_paths([folder("bin"), folder("usr/bin")]).unwrap();
        EnvironmentProbe::for_environment(ProbeEnvironment {
            vars: HashMap::from([
                ("PATH".to_string(), path.into_string().unwrap()),
                ("HOME".to_string(), folder("home").display().to_string()),
            ]),
            homebrew_prefixes: Vec::new(),
        })
    }

    fn check(
        &self,
        registry: &RequirementRegistry,
        tool: &str,
    ) -> (RequirementStatus, Vec<String>) {
        let probe = self.probe();
        let mut checker = GapChecker::new(registry, &probe, self.temp.path());
        (
            checker.check_one(tool),
            checker.resolve_install_deps(tool).unwrap(),
        )
    }

    fn assert_missing_with(&self, tool: &str, manager: &str) {
        let (status, needed) = self.check(&RequirementRegistry::new(), tool);
        let RequirementStatus::Missing {
            install_template, ..
        } = status
        else {
            panic!("expected {tool} to be missing, got {status:?}");
        };
        assert_eq!(install_template, Some(format!("{manager}-{tool}")));
        assert_eq!(needed, [manager, tool]);
    }
}

#[test]
fn detected_version_manager_chooses_the_template() {
    for (tool, manager) in [
        ("ruby", "rbenv"),
        ("ruby", "mise"),
        ("ruby", "asdf"),
        ("node", "volta"),
        ("node", "fnm"),
        ("node", "mise"),
        ("node", "asdf"),
        ("python", "pyenv"),
        ("python", "mise"),
        ("python", "asdf"),
    ] {
        let machine = Machine::with(&[&format!("bin/{manager}")]);
        machine.choose_version(tool, manager);
        machine.assert_missing_with(tool, manager);
    }
}

#[test]
fn version_manager_outside_the_path_chooses_the_template() {
    for (tool, manager, file) in [
        ("ruby", "rbenv", "home/.rbenv/bin/rbenv"),
        ("python", "pyenv", "home/.pyenv/bin/pyenv"),
        ("node", "volta", "home/.volta/bin/volta"),
        ("node", "nvm", "home/.nvm/nvm.sh"),
        ("ruby", "mise", "home/.local/bin/mise"),
    ] {
        let machine = Machine::with(&[file]);
        machine.choose_version(tool, manager);
        machine.assert_missing_with(tool, manager);
    }
}

#[test]
fn mise_is_used_when_no_version_manager_is_detected() {
    for tool in ["ruby", "node", "python"] {
        Machine::with(&[]).assert_missing_with(tool, "mise");
    }
}

#[test]
fn manager_for_one_language_is_preferred_over_mise() {
    for (tool, manager) in [("ruby", "rbenv"), ("python", "pyenv"), ("node", "volta")] {
        let machine = Machine::with(&["bin/mise", "bin/asdf", &format!("bin/{manager}")]);
        machine.choose_version(tool, manager);
        machine.choose_version(tool, "asdf");
        machine.assert_missing_with(tool, manager);
    }
    Machine::with(&["bin/rbenv"]).assert_missing_with("node", "mise");
}

#[test]
fn node_version_managers_are_preferred_in_order() {
    let managers = [
        ("volta", "bin/volta"),
        ("nvm", "home/.nvm/nvm.sh"),
        ("fnm", "bin/fnm"),
        ("mise", "bin/mise"),
        ("asdf", "bin/asdf"),
    ];
    for (first, (manager, _)) in managers.iter().enumerate() {
        let files: Vec<&str> = managers[first..].iter().map(|(_, file)| *file).collect();
        let machine = Machine::with(&files);
        for (name, _) in managers {
            machine.choose_version("node", name);
        }

        machine.assert_missing_with("node", manager);
    }
}

#[test]
fn manager_that_has_no_version_to_install_is_skipped() {
    for (tool, manager) in [
        ("ruby", "rbenv"),
        ("python", "pyenv"),
        ("node", "fnm"),
        ("ruby", "asdf"),
        ("python", "asdf"),
    ] {
        for config in [None, Some(format!("[tools]\n{tool} = \"3.2.2\"\n"))] {
            let machine = Machine::with(&["bin/mise", &format!("bin/{manager}")]);
            if let Some(config) = config {
                machine.write("mise.toml", &config);
            }

            machine.assert_missing_with(tool, "mise");
        }
    }
}

#[test]
fn asdf_ignores_a_tool_versions_file_that_does_not_name_the_tool() {
    let machine = Machine::with(&["bin/mise", "bin/asdf"]);
    machine.write(".tool-versions", "nodejs 20.11.1\n");

    machine.assert_missing_with("ruby", "mise");
}

#[test]
fn managed_version_of_a_system_tool_uses_the_detected_version_manager() {
    for (tool, program, manager) in [
        ("ruby", "ruby", "rbenv"),
        ("node", "node", "volta"),
        ("python", "python3", "pyenv"),
    ] {
        let machine = Machine::with(&[&format!("usr/bin/{program}"), &format!("bin/{manager}")]);
        machine.choose_version(tool, manager);

        let (status, _) = machine.check(&RequirementRegistry::new(), tool);

        let RequirementStatus::SystemOnly {
            install_template, ..
        } = status
        else {
            panic!("expected a system {tool}, got {status:?}");
        };
        assert_eq!(install_template, Some(format!("{manager}-{tool}")));
    }
}

#[test]
fn custom_requirement_keeps_its_own_template() {
    let registry = RequirementRegistry::new().with_custom(
        &serde_yaml::from_str(
            "ruby: {check: {type: file_exists, path: ruby}, install_template: company-ruby}",
        )
        .unwrap(),
    );

    let (status, needed) = Machine::with(&["bin/rbenv"]).check(&registry, "ruby");

    let RequirementStatus::Missing {
        install_template, ..
    } = status
    else {
        panic!("expected ruby to be missing, got {status:?}");
    };
    assert_eq!(install_template.as_deref(), Some("company-ruby"));
    assert_eq!(needed, ["ruby"]);
}
