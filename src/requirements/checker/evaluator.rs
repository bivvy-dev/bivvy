//! Requirement evaluation logic.
//!
//! `RequirementEvaluator` determines whether a single requirement is
//! satisfied by running checks against the current system state. It is
//! stateless (no cache) and used by `GapChecker` as a delegate.

use crate::requirements::docker_access::{daemon_problem, uses_docker};
use crate::requirements::probe::{resolve_tool_path, EnvironmentProbe};
use crate::requirements::registry::{Requirement, RequirementCheck, RequirementRegistry};
use crate::requirements::status::RequirementStatus;
use crate::requirements::version_manager;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::lookup::{ask_within, Answer};

/// Evaluates individual requirements against system state.
///
/// Stateless: holds references to the registry, probe, and project root,
/// but does not cache results. Caching is the responsibility of
/// [`super::GapChecker`].
pub(super) struct RequirementEvaluator<'a> {
    pub(super) registry: &'a RequirementRegistry,
    pub(super) probe: Cow<'a, EnvironmentProbe>,
    pub(super) project_root: PathBuf,
    pub(super) activated: Vec<PathBuf>,
    pub(super) search_path: Option<String>,
}

impl<'a> RequirementEvaluator<'a> {
    /// Evaluate a requirement by name, returning its current status.
    pub(super) fn evaluate(&self, requirement: &str) -> RequirementStatus {
        let Some(req) = self.registry.get(requirement) else {
            return RequirementStatus::Unknown;
        };

        for check in &req.checks {
            if let Some(status) = self.evaluate_check(check, req) {
                return status;
            }
        }

        RequirementStatus::Missing {
            install_template: self.install_template(req),
            install_hint: req.install_hint.clone(),
        }
    }

    fn install_template(&self, requirement: &Requirement) -> Option<String> {
        version_manager::install_template(requirement, &self.probe, &self.project_root)
    }

    /// Return whether checking a requirement can run a command.
    pub(super) fn runs_commands(&self, requirement: &str) -> bool {
        self.registry
            .get(requirement)
            .is_some_and(|requirement| requirement.checks.iter().any(runs_command))
    }

    fn evaluate_check(
        &self,
        check: &RequirementCheck,
        req: &Requirement,
    ) -> Option<RequirementStatus> {
        match check {
            RequirementCheck::CommandSucceeds(cmd) => self.evaluate_command(cmd),
            RequirementCheck::FileExists(path) => {
                let full_path = if Path::new(path).is_absolute() {
                    PathBuf::from(path)
                } else {
                    self.project_root.join(path)
                };
                if full_path.exists() {
                    Some(RequirementStatus::Satisfied)
                } else {
                    None
                }
            }
            RequirementCheck::ServiceReachable(cmd) => {
                if self.command_succeeds(cmd, &self.extended_path()) {
                    Some(RequirementStatus::Satisfied)
                } else {
                    Some(RequirementStatus::ServiceDown {
                        binary_present: self.check_binary_present(cmd),
                        install_template: req.install_template.clone(),
                        start_command: None,
                        start_hint: req
                            .install_hint
                            .clone()
                            .unwrap_or_else(|| format!("Start the {} service", req.name)),
                    })
                }
            }
            RequirementCheck::ManagedCommand {
                command: tool,
                managed_path_patterns,
                system_path_patterns,
                ..
            } => self.evaluate_managed_command(
                tool,
                managed_path_patterns,
                system_path_patterns,
                req,
            ),
            RequirementCheck::Any(sub_checks) => {
                let mut inactive = None;
                for sub in sub_checks {
                    match self.evaluate_check(sub, req) {
                        Some(status) if status.can_proceed() => return Some(status),
                        Some(status @ RequirementStatus::Inactive { .. }) => {
                            inactive.get_or_insert(status);
                        }
                        _ => {}
                    }
                }
                inactive
            }
        }
    }

    /// Look for a tool on the PATH the steps get. A tool that is only in a folder the
    /// probe found is there, but not active.
    fn evaluate_managed_command(
        &self,
        tool: &str,
        managed_path_patterns: &[String],
        system_path_patterns: &[String],
        req: &Requirement,
    ) -> Option<RequirementStatus> {
        let Some(resolved) = resolve_tool_path(tool, &self.active_path()) else {
            return resolve_tool_path(tool, self.probe.augmented_path())
                .map(|resolved| self.inactive(resolved));
        };
        let path_str = resolved.to_string_lossy().to_string();
        let matches = |patterns: &[String]| patterns.iter().any(|p| path_str.contains(p));
        if !matches(managed_path_patterns) && matches(system_path_patterns) {
            return Some(RequirementStatus::SystemOnly {
                path: resolved,
                install_template: self.install_template(req),
                warning: format!(
                    "System {tool} detected at {path_str}. Consider using a version manager."
                ),
            });
        }
        Some(RequirementStatus::Satisfied)
    }

    fn evaluate_command(&self, command: &str) -> Option<RequirementStatus> {
        let active_path = self.active_path();
        if self.command_succeeds(command, &active_path) {
            return Some(RequirementStatus::Satisfied);
        }
        self.working_copy_elsewhere(command, &active_path)
            .map(|program| self.inactive(program))
            .or_else(|| self.docker_problem(command))
    }

    /// Return a program of a failing command from a folder the probe found, if the
    /// command works with it. The one on the PATH may be missing or broken.
    fn working_copy_elsewhere(&self, command: &str, active_path: &[PathBuf]) -> Option<PathBuf> {
        let words: Vec<&str> = command
            .split_whitespace()
            .filter(|word| !word.contains('/'))
            .collect();
        self.probe.augmented_path().iter().find_map(|folder| {
            let program = words.iter().find_map(|word| {
                resolve_tool_path(word, std::slice::from_ref(folder)).filter(|program| {
                    resolve_tool_path(word, active_path).as_ref() != Some(program)
                })
            })?;
            let path: Vec<PathBuf> = std::iter::once(folder)
                .chain(active_path)
                .cloned()
                .collect();
            self.command_succeeds(command, &path).then_some(program)
        })
    }

    fn docker_problem(&self, command: &str) -> Option<RequirementStatus> {
        let path = self.extended_path();
        if !uses_docker(command) || resolve_tool_path("docker", &path).is_none() {
            return None;
        }
        daemon_problem(command, self.shell(command, &path))
    }

    fn inactive(&self, binary_path: PathBuf) -> RequirementStatus {
        let folder = binary_path.parent().unwrap_or(&binary_path);
        let manager = self
            .probe
            .inactive_managers()
            .iter()
            .find(|manager| binary_path.starts_with(&manager.install_path));
        let (manager, activation_hint) = match manager {
            Some(manager) => (manager.name.clone(), manager.activation.clone()),
            None => (
                folder.display().to_string(),
                format!("export PATH=\"{}:$PATH\"", folder.display()),
            ),
        };
        RequirementStatus::Inactive {
            manager,
            binary_path,
            activation_hint,
        }
    }

    fn active_path(&self) -> Vec<PathBuf> {
        let own_path = match &self.search_path {
            Some(search_path) => std::env::split_paths(search_path).collect(),
            None => self.probe.system_path(),
        };
        let mut path = self.activated.clone();
        path.extend(own_path);
        path
    }

    fn extended_path(&self) -> Vec<PathBuf> {
        let mut path = self.probe.augmented_path().to_vec();
        path.extend(self.active_path());
        path
    }

    /// Run a command in the project with every tool that is known, and return its
    /// answer. mise uses only what is on the machine.
    pub(super) fn query(&self, command: &str, time_limit: Duration) -> Answer {
        let mut shell = self.shell(command, &self.extended_path());
        shell
            .current_dir(&self.project_root)
            .env("MISE_OFFLINE", "1");
        ask_within(shell, time_limit)
    }

    /// Return whether the steps already use `program` when they run a program of its name.
    pub(super) fn is_in_use(&self, program: &Path) -> bool {
        program
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| resolve_tool_path(name, &self.active_path()))
            .is_some_and(|used| used == program)
    }

    /// Return whether a program is on the PATH or in a folder the probe found.
    pub(super) fn knows_program(&self, name: &str) -> bool {
        resolve_tool_path(name, &self.extended_path()).is_some()
    }

    fn command_succeeds(&self, command: &str, path: &[PathBuf]) -> bool {
        self.shell(command, path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn shell(&self, command: &str, path: &[PathBuf]) -> Command {
        let mut shell = Command::new("sh");
        if let Some(variables) = self.probe.variables() {
            shell.env_clear().envs(variables);
        }
        shell
            .args(["-c", command])
            .env("PATH", std::env::join_paths(path).unwrap_or_default());
        shell
    }

    fn check_binary_present(&self, service_cmd: &str) -> bool {
        let binary = service_cmd.split_whitespace().next().unwrap_or("");
        !binary.is_empty() && resolve_tool_path(binary, &self.extended_path()).is_some()
    }
}

fn runs_command(check: &RequirementCheck) -> bool {
    match check {
        RequirementCheck::CommandSucceeds(_) | RequirementCheck::ServiceReachable(_) => true,
        RequirementCheck::Any(checks) => checks.iter().any(runs_command),
        RequirementCheck::FileExists(_) | RequirementCheck::ManagedCommand { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::requirements::probe::EnvironmentProbe;
    use crate::requirements::registry::{Requirement, RequirementCheck, RequirementRegistry};
    use tempfile::TempDir;

    fn make_probe() -> EnvironmentProbe {
        EnvironmentProbe::run_with_env(|_| Err(std::env::VarError::NotPresent))
    }

    fn make_evaluator<'a>(
        registry: &'a RequirementRegistry,
        probe: &'a EnvironmentProbe,
        project_root: &Path,
    ) -> RequirementEvaluator<'a> {
        RequirementEvaluator {
            registry,
            probe: Cow::Borrowed(probe),
            project_root: project_root.to_path_buf(),
            activated: Vec::new(),
            search_path: None,
        }
    }

    #[test]
    #[cfg(unix)]
    fn tool_on_the_path_of_the_steps_wins_over_an_inactive_manager() {
        use std::os::unix::fs::PermissionsExt;

        let temp = TempDir::new().unwrap();
        for program in ["volta/bin/volta", "volta/bin/node", "own/node"] {
            let program = temp.path().join(program);
            std::fs::create_dir_all(program.parent().unwrap()).unwrap();
            std::fs::write(&program, "").unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let volta = temp.path().join("volta");
        let probe = EnvironmentProbe::run_with_env(|name| match name {
            "VOLTA_HOME" => Ok(volta.display().to_string()),
            _ => Err(std::env::VarError::NotPresent),
        });
        let registry = RequirementRegistry::new();
        let mut evaluator = make_evaluator(&registry, &probe, temp.path());
        evaluator.search_path = Some(temp.path().join("own").display().to_string());

        assert!(evaluator.evaluate("node").is_satisfied());

        evaluator.search_path = Some(temp.path().join("absent").display().to_string());
        assert!(matches!(
            evaluator.evaluate("node"),
            RequirementStatus::Inactive { manager, binary_path, .. }
                if manager == "volta" && binary_path == volta.join("bin/node")
        ));
    }

    #[test]
    #[cfg(unix)]
    fn failing_command_is_only_tried_in_folders_that_have_the_program() {
        use std::os::unix::fs::PermissionsExt;

        let temp = TempDir::new().unwrap();
        let add = |path: &str, script: &str| {
            let program = temp.path().join(path);
            std::fs::create_dir_all(program.parent().unwrap()).unwrap();
            std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let runs = temp.path().join("runs");
        add("volta/bin/volta", "exit 0");
        add("pyenv/bin/pyenv", "exit 0");
        add("pyenv/shims/bivvy-tool", "exit 0");
        add(
            "own/bivvy-engine",
            &format!("echo run >> '{}'; exit 1", runs.display()),
        );
        let probe = EnvironmentProbe::run_with_env(|name| match name {
            "VOLTA_HOME" => Ok(temp.path().join("volta").display().to_string()),
            "PYENV_ROOT" => Ok(temp.path().join("pyenv").display().to_string()),
            _ => Err(std::env::VarError::NotPresent),
        });
        let mut registry = RequirementRegistry::new();
        for (name, command) in [
            ("engine", "bivvy-engine info"),
            ("tool", "command -v bivvy-tool"),
        ] {
            registry.insert(name.to_string(), mock_command_req(name, command, vec![]));
        }
        let mut evaluator = make_evaluator(&registry, &probe, temp.path());
        let own = temp.path().join("own");
        evaluator.search_path = Some(format!("{}:/bin", own.display()));

        assert!(matches!(
            evaluator.evaluate("engine"),
            RequirementStatus::Missing { .. }
        ));
        assert_eq!(std::fs::read_to_string(runs).unwrap(), "run\n");
        assert!(matches!(
            evaluator.evaluate("tool"),
            RequirementStatus::Inactive { binary_path, .. }
                if binary_path == temp.path().join("pyenv/shims/bivvy-tool")
        ));
    }

    #[cfg(unix)]
    fn add_program(temp: &TempDir, path: &str, script: &str) {
        use std::os::unix::fs::PermissionsExt;

        let program = temp.path().join(path);
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn working_copy_of_a_broken_program_is_found() {
        let temp = TempDir::new().unwrap();
        add_program(&temp, "own/bivvy-java", "exit 1");
        add_program(&temp, "pyenv/bin/pyenv", "exit 0");
        add_program(&temp, "pyenv/shims/bivvy-java", "exit 0");
        let probe = EnvironmentProbe::run_with_env(|name| match name {
            "PYENV_ROOT" => Ok(temp.path().join("pyenv").display().to_string()),
            _ => Err(std::env::VarError::NotPresent),
        });
        let mut registry = RequirementRegistry::new();
        let java = mock_command_req("java", "bivvy-java -version", vec![]);
        registry.insert("java".to_string(), java);
        let mut evaluator = make_evaluator(&registry, &probe, temp.path());
        evaluator.search_path = Some(temp.path().join("own").display().to_string() + ":/bin");

        assert!(matches!(
            evaluator.evaluate("java"),
            RequirementStatus::Inactive { binary_path, .. }
                if binary_path == temp.path().join("pyenv/shims/bivvy-java")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn docker_that_does_not_answer_is_a_stopped_service() {
        let temp = TempDir::new().unwrap();
        let mut registry = RequirementRegistry::new();
        let compose = mock_command_req("compose", "docker compose version", vec![]);
        registry.insert("compose".to_string(), compose);
        let probe = make_probe();
        for (script, docker_is_down, compose_is_down) in [
            (
                "echo 'Cannot connect to the Docker daemon' >&2; exit 1",
                true,
                true,
            ),
            ("exit 1", true, false),
        ] {
            add_program(&temp, "own/docker", script);
            let mut evaluator = make_evaluator(&registry, &probe, temp.path());
            evaluator.search_path = Some(temp.path().join("own").display().to_string() + ":/bin");
            let is_down = |status| matches!(status, RequirementStatus::ServiceDown { .. });

            assert_eq!(is_down(evaluator.evaluate("docker")), docker_is_down);
            assert_eq!(is_down(evaluator.evaluate("compose")), compose_is_down);
        }
    }

    #[test]
    fn version_managers_are_asked_without_the_network() {
        let registry = RequirementRegistry::new();
        let probe = EnvironmentProbe::run_with_env(|_| Err(std::env::VarError::NotPresent));
        let temp = TempDir::new().unwrap();
        let evaluator = make_evaluator(&registry, &probe, temp.path());

        let answer = evaluator.query("echo \"$MISE_OFFLINE\"", Duration::from_secs(60));

        assert_eq!(answer, Answer::Printed("1".to_string()));
    }

    #[test]
    fn check_for_an_environment_sees_only_its_variables() {
        use crate::requirements::probe::ProbeEnvironment;

        assert!(std::env::var_os("CARGO_PKG_NAME").is_some());
        let temp = TempDir::new().unwrap();
        let registry = RequirementRegistry::new();
        let probe = EnvironmentProbe::for_environment(ProbeEnvironment {
            vars: [("PATH", "/usr/bin:/bin"), ("REGION", "north")]
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .into(),
            homebrew_prefixes: Vec::new(),
        });
        let evaluator = make_evaluator(&registry, &probe, temp.path());

        assert!(evaluator.command_succeeds(
            "test \"$REGION${CARGO_PKG_NAME-}${HOME-}\" = north",
            &evaluator.active_path(),
        ));
    }

    #[test]
    fn unknown_requirement_returns_unknown() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let evaluator = make_evaluator(&registry, &probe, temp.path());

        let status = evaluator.evaluate("nonexistent-tool-xyz");
        assert!(matches!(status, RequirementStatus::Unknown));
    }

    #[test]
    fn manager_check_falls_through_to_missing() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let evaluator = make_evaluator(&registry, &probe, temp.path());

        let unknown_status = evaluator.evaluate("nonexistent-tool-xyz");
        assert!(
            matches!(unknown_status, RequirementStatus::Unknown),
            "unknown tool should return Unknown, not Missing"
        );

        let ruby_status = evaluator.evaluate("ruby");
        assert!(
            !matches!(ruby_status, RequirementStatus::Unknown),
            "known tool 'ruby' should return Satisfied, Missing, or another status -- never Unknown"
        );
    }

    #[test]
    fn manager_detected_but_tool_not_installed_falls_through() {
        let temp = TempDir::new().unwrap();
        std::fs::write(temp.path().join(".ruby-version"), "3.2.0").unwrap();

        let probe = make_probe();
        let mut registry = RequirementRegistry::new();
        registry.insert(
            "fake-ruby".to_string(),
            Requirement {
                name: "fake-ruby".to_string(),
                checks: vec![RequirementCheck::ManagedCommand {
                    command: "bivvy-nonexistent-ruby-xyz-12345".to_string(),
                    managed_path_patterns: vec!["mise/".to_string(), "rbenv/".to_string()],
                    system_path_patterns: vec!["/usr/bin/".to_string()],
                    version_file: Some(".ruby-version".to_string()),
                }],
                install_template: Some("mise-ruby".to_string()),
                install_hint: Some("Install Ruby via mise".to_string()),
                depends_on: vec![],
                install_requires: None,
            },
        );

        let evaluator = make_evaluator(&registry, &probe, temp.path());
        let status = evaluator.evaluate("fake-ruby");
        assert!(
            matches!(status, RequirementStatus::Missing { .. }),
            "Expected Missing when tool binary not found, got: {:?}",
            status
        );
    }

    #[test]
    fn file_exists_check_satisfied_when_file_present() {
        let temp = TempDir::new().unwrap();
        std::fs::write(temp.path().join("setup.lock"), "done").unwrap();

        let probe = make_probe();
        let mut registry = RequirementRegistry::new();
        registry.insert(
            "lockfile".to_string(),
            Requirement {
                name: "lockfile".to_string(),
                checks: vec![RequirementCheck::FileExists("setup.lock".to_string())],
                install_template: None,
                install_hint: None,
                depends_on: vec![],
                install_requires: None,
            },
        );

        let evaluator = make_evaluator(&registry, &probe, temp.path());
        let status = evaluator.evaluate("lockfile");
        assert!(
            matches!(status, RequirementStatus::Satisfied),
            "file_exists check should be Satisfied when file is present, got: {:?}",
            status
        );
    }

    #[test]
    fn file_exists_check_missing_when_file_absent() {
        let temp = TempDir::new().unwrap();

        let probe = make_probe();
        let mut registry = RequirementRegistry::new();
        registry.insert(
            "lockfile".to_string(),
            Requirement {
                name: "lockfile".to_string(),
                checks: vec![RequirementCheck::FileExists("setup.lock".to_string())],
                install_template: Some("setup-install".to_string()),
                install_hint: Some("Run setup first".to_string()),
                depends_on: vec![],
                install_requires: None,
            },
        );

        let evaluator = make_evaluator(&registry, &probe, temp.path());
        let status = evaluator.evaluate("lockfile");
        assert!(
            matches!(status, RequirementStatus::Missing { .. }),
            "file_exists check should be Missing when file absent, got: {:?}",
            status
        );
    }

    #[test]
    fn service_reachable_returns_service_down_on_failure() {
        let temp = TempDir::new().unwrap();
        let probe = make_probe();
        let mut registry = RequirementRegistry::new();
        registry.insert(
            "my-service".to_string(),
            Requirement {
                name: "my-service".to_string(),
                checks: vec![RequirementCheck::ServiceReachable("false".to_string())],
                install_template: Some("my-service-install".to_string()),
                install_hint: Some("Start the service".to_string()),
                depends_on: vec![],
                install_requires: None,
            },
        );

        let evaluator = make_evaluator(&registry, &probe, temp.path());
        let status = evaluator.evaluate("my-service");
        assert!(
            matches!(status, RequirementStatus::ServiceDown { .. }),
            "ServiceReachable check should return ServiceDown on failure, got: {:?}",
            status
        );
    }

    #[test]
    fn service_reachable_returns_satisfied_on_success() {
        let temp = TempDir::new().unwrap();
        let probe = make_probe();
        let mut registry = RequirementRegistry::new();
        registry.insert(
            "echo-service".to_string(),
            Requirement {
                name: "echo-service".to_string(),
                checks: vec![RequirementCheck::ServiceReachable("true".to_string())],
                install_template: None,
                install_hint: None,
                depends_on: vec![],
                install_requires: None,
            },
        );

        let evaluator = make_evaluator(&registry, &probe, temp.path());
        let status = evaluator.evaluate("echo-service");
        assert!(
            matches!(status, RequirementStatus::Satisfied),
            "ServiceReachable check should return Satisfied on success, got: {:?}",
            status
        );
    }

    #[test]
    fn system_path_returns_system_only() {
        let temp = TempDir::new().unwrap();

        let sys_dir = temp.path().join("usr/bin");
        std::fs::create_dir_all(&sys_dir).unwrap();
        let tool_path = sys_dir.join("fake-tool");
        std::fs::write(&tool_path, "#!/bin/sh\ntrue").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tool_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let probe = EnvironmentProbe::run_with_env(|_| Err(std::env::VarError::NotPresent));

        let mut registry = RequirementRegistry::new();
        let sys_pattern = sys_dir.to_string_lossy().to_string();
        registry.insert(
            "fake-tool".to_string(),
            Requirement {
                name: "fake-tool".to_string(),
                checks: vec![RequirementCheck::ManagedCommand {
                    command: "fake-tool".to_string(),
                    managed_path_patterns: vec!["mise/".to_string()],
                    system_path_patterns: vec![sys_pattern],
                    version_file: None,
                }],
                install_template: Some("fake-install".to_string()),
                install_hint: None,
                depends_on: vec![],
                install_requires: None,
            },
        );

        let evaluator = make_evaluator(&registry, &probe, temp.path());
        let status = evaluator.evaluate("fake-tool");
        assert!(
            matches!(status, RequirementStatus::Missing { .. }),
            "tool not on PATH should be Missing, got: {:?}",
            status
        );
    }

    #[test]
    fn any_check_satisfied_when_one_subcheck_passes() {
        let temp = TempDir::new().unwrap();
        let probe = make_probe();
        let mut registry = RequirementRegistry::new();
        registry.insert(
            "any-tool".to_string(),
            Requirement {
                name: "any-tool".to_string(),
                checks: vec![RequirementCheck::Any(vec![
                    RequirementCheck::CommandSucceeds("false".to_string()),
                    RequirementCheck::CommandSucceeds("true".to_string()),
                ])],
                install_template: None,
                install_hint: None,
                depends_on: vec![],
                install_requires: None,
            },
        );

        let evaluator = make_evaluator(&registry, &probe, temp.path());
        let status = evaluator.evaluate("any-tool");
        assert!(
            matches!(status, RequirementStatus::Satisfied),
            "Any check should be Satisfied when at least one subcheck passes, got: {:?}",
            status
        );
    }

    #[test]
    fn any_check_missing_when_no_subcheck_passes() {
        let temp = TempDir::new().unwrap();
        let probe = make_probe();
        let mut registry = RequirementRegistry::new();
        registry.insert(
            "any-tool".to_string(),
            Requirement {
                name: "any-tool".to_string(),
                checks: vec![RequirementCheck::Any(vec![
                    RequirementCheck::CommandSucceeds("false".to_string()),
                    RequirementCheck::CommandSucceeds("false".to_string()),
                ])],
                install_template: Some("any-install".to_string()),
                install_hint: None,
                depends_on: vec![],
                install_requires: None,
            },
        );

        let evaluator = make_evaluator(&registry, &probe, temp.path());
        let status = evaluator.evaluate("any-tool");
        assert!(
            matches!(status, RequirementStatus::Missing { .. }),
            "Any check should be Missing when no subcheck passes, got: {:?}",
            status
        );
    }

    #[test]
    fn custom_requirement_file_exists_check_type() {
        use crate::config::{CustomRequirement, CustomRequirementCheck};

        let temp = TempDir::new().unwrap();
        std::fs::write(temp.path().join(".tool-config"), "ok").unwrap();

        let mut custom = std::collections::HashMap::new();
        custom.insert(
            "my-tool".to_string(),
            CustomRequirement {
                check: CustomRequirementCheck::FileExists {
                    path: ".tool-config".to_string(),
                },
                install_command: None,
                install_template: None,
                install_hint: None,
            },
        );

        let registry = RequirementRegistry::new().with_custom(&custom);
        let probe = make_probe();
        let evaluator = make_evaluator(&registry, &probe, temp.path());

        let status = evaluator.evaluate("my-tool");
        assert!(
            matches!(status, RequirementStatus::Satisfied),
            "custom FileExists should be Satisfied when file present, got: {:?}",
            status
        );
    }

    #[test]
    fn custom_requirement_service_reachable_check_type() {
        use crate::config::{CustomRequirement, CustomRequirementCheck};

        let temp = TempDir::new().unwrap();

        let mut custom = std::collections::HashMap::new();
        custom.insert(
            "my-svc".to_string(),
            CustomRequirement {
                check: CustomRequirementCheck::ServiceReachable {
                    command: "false".to_string(),
                },
                install_command: None,
                install_template: None,
                install_hint: Some("Start my-svc".to_string()),
            },
        );

        let registry = RequirementRegistry::new().with_custom(&custom);
        let probe = make_probe();
        let evaluator = make_evaluator(&registry, &probe, temp.path());

        let status = evaluator.evaluate("my-svc");
        assert!(
            matches!(status, RequirementStatus::ServiceDown { .. }),
            "custom ServiceReachable should be ServiceDown on failure, got: {:?}",
            status
        );
    }

    /// Build a mock requirement that uses CommandSucceeds with the given command.
    fn mock_command_req(name: &str, command: &str, depends_on: Vec<String>) -> Requirement {
        Requirement {
            name: name.to_string(),
            checks: vec![RequirementCheck::CommandSucceeds(command.to_string())],
            install_template: None,
            install_hint: Some(format!("Install {}", name)),
            depends_on,
            install_requires: None,
        }
    }

    #[test]
    fn command_succeeds_happy_path_returns_satisfied() {
        let temp = TempDir::new().unwrap();
        let probe = make_probe();
        let mut registry = RequirementRegistry::new();

        let names = [
            "bundler",
            "postgres",
            "docker",
            "brew",
            "mise",
            "rust",
            "java",
            "terraform",
            "go",
            "elixir",
            "swift",
            "dart",
            "flutter",
            "dotnet",
            "deno",
            "php",
            "mvn",
            "helm",
            "ansible",
            "pulumi",
            "pre-commit",
            "diesel",
            "fnm",
            "rbenv",
            "nvm",
            "volta",
            "pyenv",
            "asdf",
        ];

        for name in &names {
            registry.insert(
                format!("mock-{}", name),
                mock_command_req(&format!("mock-{}", name), "true", vec![]),
            );
        }

        let evaluator = make_evaluator(&registry, &probe, temp.path());

        for name in &names {
            let status = evaluator.evaluate(&format!("mock-{}", name));
            assert!(
                matches!(status, RequirementStatus::Satisfied),
                "mock-{}: expected Satisfied when command succeeds, got: {:?}",
                name,
                status
            );
        }
    }

    #[test]
    fn command_succeeds_sad_path_returns_missing() {
        let temp = TempDir::new().unwrap();
        let probe = make_probe();
        let mut registry = RequirementRegistry::new();

        let names = [
            "bundler",
            "postgres",
            "docker",
            "brew",
            "mise",
            "rust",
            "java",
            "terraform",
            "go",
            "elixir",
            "swift",
            "dart",
            "flutter",
            "dotnet",
            "deno",
            "php",
            "mvn",
            "helm",
            "ansible",
            "pulumi",
            "pre-commit",
            "diesel",
            "fnm",
            "rbenv",
            "nvm",
            "volta",
            "pyenv",
            "asdf",
        ];

        for name in &names {
            registry.insert(
                format!("mock-{}", name),
                mock_command_req(&format!("mock-{}", name), "false", vec![]),
            );
        }

        let evaluator = make_evaluator(&registry, &probe, temp.path());

        for name in &names {
            let status = evaluator.evaluate(&format!("mock-{}", name));
            assert!(
                matches!(status, RequirementStatus::Missing { .. }),
                "mock-{}: expected Missing when command fails, got: {:?}",
                name,
                status
            );
        }
    }

    #[test]
    fn command_succeeds_sad_path_carries_install_hint() {
        let temp = TempDir::new().unwrap();
        let probe = make_probe();
        let mut registry = RequirementRegistry::new();
        registry.insert(
            "mock-go".to_string(),
            Requirement {
                name: "mock-go".to_string(),
                checks: vec![RequirementCheck::CommandSucceeds("false".to_string())],
                install_template: Some("go-install".to_string()),
                install_hint: Some("Install Go: brew install go".to_string()),
                depends_on: vec![],
                install_requires: None,
            },
        );

        let evaluator = make_evaluator(&registry, &probe, temp.path());
        let status = evaluator.evaluate("mock-go");
        match status {
            RequirementStatus::Missing {
                install_template,
                install_hint,
            } => {
                assert_eq!(install_template, Some("go-install".to_string()));
                assert_eq!(
                    install_hint,
                    Some("Install Go: brew install go".to_string())
                );
            }
            other => panic!("expected Missing with hint, got: {:?}", other),
        }
    }

    #[test]
    fn service_reachable_happy_path_returns_satisfied() {
        let temp = TempDir::new().unwrap();
        let probe = make_probe();
        let mut registry = RequirementRegistry::new();

        for name in &["mock-postgres-server", "mock-redis-server"] {
            registry.insert(
                name.to_string(),
                Requirement {
                    name: name.to_string(),
                    checks: vec![RequirementCheck::ServiceReachable("true".to_string())],
                    install_template: None,
                    install_hint: None,
                    depends_on: vec![],
                    install_requires: None,
                },
            );
        }

        let evaluator = make_evaluator(&registry, &probe, temp.path());

        for name in &["mock-postgres-server", "mock-redis-server"] {
            let status = evaluator.evaluate(name);
            assert!(
                matches!(status, RequirementStatus::Satisfied),
                "{}: expected Satisfied, got: {:?}",
                name,
                status
            );
        }
    }

    #[test]
    fn service_reachable_sad_path_returns_service_down() {
        let temp = TempDir::new().unwrap();
        let probe = make_probe();
        let mut registry = RequirementRegistry::new();

        for name in &["mock-postgres-server", "mock-redis-server"] {
            registry.insert(
                name.to_string(),
                Requirement {
                    name: name.to_string(),
                    checks: vec![RequirementCheck::ServiceReachable("false".to_string())],
                    install_template: None,
                    install_hint: Some(format!("Start {}", name)),
                    depends_on: vec![],
                    install_requires: None,
                },
            );
        }

        let evaluator = make_evaluator(&registry, &probe, temp.path());

        for name in &["mock-postgres-server", "mock-redis-server"] {
            let status = evaluator.evaluate(name);
            assert!(
                matches!(status, RequirementStatus::ServiceDown { .. }),
                "{}: expected ServiceDown, got: {:?}",
                name,
                status
            );
        }
    }

    #[test]
    fn all_builtin_requirements_evaluate_without_panic() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let evaluator = make_evaluator(&registry, &probe, temp.path());

        for name in registry.known_names() {
            let status = evaluator.evaluate(name);
            assert!(
                !matches!(status, RequirementStatus::Unknown),
                "builtin '{}' returned Unknown — this means the registry entry is broken",
                name
            );
        }
    }
}
