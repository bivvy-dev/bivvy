//! Requirement installation during workflow execution.
//!
//! Handles interactive remediation of requirement gaps found during
//! a workflow run: PATH activation for inactive tools, starting
//! services, and offering to install missing requirements.

use crate::error::{BivvyError, Result};
use crate::requirements::checker::GapChecker;
use crate::requirements::install_command::{template_command, BUILTIN_TEMPLATES};
use crate::requirements::prerequisite::{PrerequisiteFailure, UnmetRequirement};
use crate::requirements::registry::Platform;
use crate::requirements::status::{GapResult, RequirementStatus};
use crate::requirements::tool_install::{activate_existing, find_installer, InstallDesk};
use crate::ui::{OutputWriter, Prompt, PromptType, UserInterface};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SERVICE_CHECKS: u32 = 7;
const SERVICE_CHECK_INTERVAL: Duration = Duration::from_millis(500);

/// Returns the command of the install template with the given name, if there is one.
pub type InstallCommandLookup = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Mockable dependencies for the installer.
///
/// Owns its closures so callers don't have to manage their lifetimes.
/// Construct via [`default_context`] for production, or build directly
/// with `Box::new(...)` closures in tests.
pub struct InstallerContext {
    /// Run a shell command, returning true on success.
    pub run_command: Box<dyn Fn(&str) -> bool + Send + Sync>,
    /// Run a command from the project's config, with the project's variables, returning
    /// true on success.
    pub run_project_command: Box<dyn Fn(&str) -> bool + Send + Sync>,
    /// Check whether the network is reachable.
    pub check_network: Box<dyn Fn() -> bool + Send + Sync>,
    /// Prepend a directory to the PATH of later calls to `run_command`.
    pub prepend_path: Box<dyn Fn(&Path) + Send + Sync>,
    /// Return the command of a named install template for this platform.
    pub resolve_install_command: InstallCommandLookup,
    /// Replace secret values in text that is shown to the user.
    pub mask_secrets: Box<dyn Fn(&str) -> String + Send + Sync>,
}

/// Confirm a yes/no prompt, distinguishing UI failures from user "no".
///
/// Returns:
/// - `Ok(true)` when the user confirms.
/// - `Ok(false)` when the user declines.
/// - `Err(BivvyError::ShellError)` when the prompt itself fails (closed
///   pipe, terminal error, mock returning `Err`), so the caller doesn't
///   mistake the fault for a decline.
/// - `Err(BivvyError::InvalidAnswer)` when an environment variable answers
///   with something else than yes or no.
pub(super) fn confirm_prompt(ui: &mut dyn UserInterface, prompt: &Prompt) -> Result<bool> {
    match ui.prompt(prompt) {
        Ok(result) => result.yes_or_no(&prompt.key),
        Err(e) => Err(question_failure(&prompt.key, e)),
    }
}

fn question_failure(key: &str, error: BivvyError) -> BivvyError {
    match error {
        BivvyError::InvalidAnswer { .. } => error,
        _ => BivvyError::ShellError {
            message: format!("Prompt '{key}' failed: {error}"),
        },
    }
}

/// What came of a step's requirement gaps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GapsOutcome {
    /// The step can run.
    Ready {
        /// Whether something was installed, activated or started.
        changed: bool,
    },
    /// The step can't run without these.
    Unmet(Vec<UnmetRequirement>),
}

/// Handle all requirement gaps for a step.
///
/// # Errors
///
/// Returns an error if the user could not be asked.
pub fn handle_gaps(
    gaps: &[GapResult],
    checker: &mut GapChecker<'_>,
    ui: &mut dyn UserInterface,
    interactive: bool,
    ctx: &InstallerContext,
) -> Result<GapsOutcome> {
    if gaps.is_empty() {
        return Ok(GapsOutcome::Ready { changed: false });
    }

    let mut changed = false;
    let mut unmet = Vec::new();

    for (position, gap) in gaps.iter().enumerate() {
        let outcome = if interactive {
            handle_gap_interactive(gap, checker, ui, ctx)?
        } else {
            handle_gap_non_interactive(gap, checker, ui, ctx)
        };

        match outcome {
            Outcome::Resolved => changed = true,
            Outcome::CanProceed => {}
            Outcome::SystemVersionStays { warning } => ui.warning(&warning),
            Outcome::Unmet(requirement) => {
                unmet.push(requirement);
                if interactive {
                    let remaining = &gaps[position + 1..];
                    unmet.extend(
                        remaining
                            .iter()
                            .filter_map(|gap| unmet_whatever_the_answer(gap, checker, ctx)),
                    );
                    break;
                }
            }
        }
    }

    Ok(if unmet.is_empty() {
        GapsOutcome::Ready { changed }
    } else {
        GapsOutcome::Unmet(unmet)
    })
}

/// What came of handling gaps when nothing can be shown to the user.
#[derive(Debug, PartialEq, Eq)]
pub struct SilentOutcome {
    /// Whether the step can run.
    pub outcome: GapsOutcome,
    /// What the user should know, for a caller that can show or log it.
    pub warnings: Vec<String>,
}

/// Handle all requirement gaps for a step without asking or showing anything.
///
/// Tools of inactive version managers are activated, because that installs nothing.
pub fn handle_gaps_silently(
    gaps: &[GapResult],
    checker: &mut GapChecker<'_>,
    ctx: &InstallerContext,
) -> SilentOutcome {
    let mut changed = false;
    let mut warnings = Vec::new();
    let mut unmet = Vec::new();
    for gap in gaps {
        match activate_or_describe(gap, checker, ctx) {
            Outcome::Resolved => changed = true,
            Outcome::CanProceed => {}
            Outcome::SystemVersionStays { warning } => warnings.push(warning),
            Outcome::Unmet(requirement) => unmet.push(requirement),
        }
    }
    let outcome = if unmet.is_empty() {
        GapsOutcome::Ready { changed }
    } else {
        GapsOutcome::Unmet(unmet)
    };
    SilentOutcome { outcome, warnings }
}

/// Return what is wrong with a gap when nobody can be asked about it, or `None` when
/// the step can run anyway.
pub fn unmet_without_asking(
    gap: &GapResult,
    checker: &GapChecker<'_>,
    ctx: &InstallerContext,
) -> Option<UnmetRequirement> {
    let (failure, hint) = match &gap.status {
        RequirementStatus::Satisfied | RequirementStatus::SystemOnly { .. } => return None,
        RequirementStatus::Inactive {
            manager,
            activation_hint,
            ..
        } => (
            PrerequisiteFailure::NotActivated,
            Some(format!("Activate {manager}: {activation_hint}")),
        ),
        RequirementStatus::ServiceDown { start_hint, .. } => (
            PrerequisiteFailure::ServiceNotRunning,
            Some(start_hint.clone()),
        ),
        RequirementStatus::Missing {
            install_template,
            install_hint,
        } => match find_installer(
            &gap.requirement,
            install_template.as_deref(),
            install_hint.as_deref(),
            checker,
            ctx,
        ) {
            Ok(_) => (
                PrerequisiteFailure::MissingNonInteractive,
                install_hint.clone(),
            ),
            Err(no_installer) => (PrerequisiteFailure::NoInstaller, no_installer.hint),
        },
        RequirementStatus::NoAccess { hint } => {
            (PrerequisiteFailure::NotActivated, Some(hint.clone()))
        }
        RequirementStatus::Unknown => (
            PrerequisiteFailure::NoInstaller,
            Some(format!(
                "Define {} under 'requirements' in the config, or correct its name in 'requires'",
                gap.requirement
            )),
        ),
    };
    Some(UnmetRequirement {
        requirement: gap.requirement.clone(),
        failure,
        hint,
    })
}

fn unmet_whatever_the_answer(
    gap: &GapResult,
    checker: &GapChecker<'_>,
    ctx: &InstallerContext,
) -> Option<UnmetRequirement> {
    let has_no_question = match &gap.status {
        RequirementStatus::Unknown
        | RequirementStatus::NoAccess { .. }
        | RequirementStatus::Missing { .. } => true,
        RequirementStatus::ServiceDown { start_command, .. } => start_command.is_none(),
        _ => false,
    };
    has_no_question
        .then(|| unmet_without_asking(gap, checker, ctx))
        .flatten()
        .filter(|unmet| unmet.failure != PrerequisiteFailure::MissingNonInteractive)
}

/// Accumulated PATH additions, shared between `prepend_path` and `run_command`
/// in the default installer context. Avoids mutating the global process
/// environment with `set_var`.
type PathAdditions = Arc<Mutex<Vec<std::path::PathBuf>>>;

/// Build the default `InstallerContext` for production use.
///
/// PATH modifications are accumulated in a shared list rather than mutating
/// the global process environment. The `run_command` closure prepends these
/// additions to the inherited PATH when spawning child processes.
///
/// Each call returns an independent context with its own additions list;
/// no state leaks across calls.
pub fn default_context() -> InstallerContext {
    let additions = PathAdditions::default();
    let project_additions = Arc::clone(&additions);
    let prepend_additions = Arc::clone(&additions);

    InstallerContext {
        run_command: Box::new(move |command| run_with_additions(command, &additions)),
        run_project_command: Box::new(move |command| {
            run_with_additions(command, &project_additions)
        }),
        check_network: Box::new(|| {
            use std::net::TcpStream;
            use std::time::Duration;
            let timeout = Duration::from_secs(2);
            let addr: std::net::SocketAddr = "1.1.1.1:443"
                .parse()
                .expect("BUG: '1.1.1.1:443' is a constant valid SocketAddr literal");
            TcpStream::connect_timeout(&addr, timeout).is_ok()
        }),
        prepend_path: Box::new(move |dir: &Path| {
            let mut extras = prepend_additions.lock().unwrap_or_else(|e| e.into_inner());
            let path = dir.to_path_buf();
            if !extras.contains(&path) {
                extras.push(path);
            }
        }),
        resolve_install_command: Box::new(|template| {
            BUILTIN_TEMPLATES
                .as_ref()
                .and_then(|templates| template_command(templates, template, Platform::current()))
        }),
        mask_secrets: Box::new(str::to_string),
    }
}

fn run_with_additions(command: &str, additions: &PathAdditions) -> bool {
    let additions = additions.lock().unwrap_or_else(|e| e.into_inner());
    let own_path = std::env::var_os("PATH").unwrap_or_default();
    let path = additions
        .iter()
        .cloned()
        .chain(std::env::split_paths(&own_path));
    let Ok(path) = std::env::join_paths(path) else {
        return false;
    };
    std::process::Command::new("sh")
        .args(["-c", command])
        .env("PATH", path)
        .status()
        .is_ok_and(|status| status.success())
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Resolved,
    CanProceed,
    SystemVersionStays { warning: String },
    Unmet(UnmetRequirement),
}

fn unmet(requirement: &str, failure: PrerequisiteFailure, hint: Option<&str>) -> Outcome {
    Outcome::Unmet(UnmetRequirement {
        requirement: requirement.to_string(),
        failure,
        hint: hint.map(str::to_string),
    })
}

fn handle_gap_interactive(
    gap: &GapResult,
    checker: &mut GapChecker<'_>,
    ui: &mut dyn UserInterface,
    ctx: &InstallerContext,
) -> Result<Outcome> {
    Ok(match &gap.status {
        RequirementStatus::Satisfied => Outcome::CanProceed,
        RequirementStatus::Inactive { binary_path, .. } => {
            handle_inactive(gap, binary_path, checker, ctx)
        }
        RequirementStatus::ServiceDown {
            start_command,
            start_hint,
            ..
        } => handle_service_down(
            &gap.requirement,
            start_command.as_deref(),
            start_hint,
            checker,
            ui,
            ctx,
        )?,
        RequirementStatus::Missing {
            install_template,
            install_hint,
        } => InstallDesk { checker, ui, ctx }
            .provide(
                &gap.requirement,
                install_template.as_deref(),
                install_hint.as_deref(),
            )?
            .map_or(Outcome::Resolved, Outcome::Unmet),
        RequirementStatus::SystemOnly {
            path,
            warning,
            install_template,
        } => {
            ui.warning(warning);
            let is_replaced = InstallDesk { checker, ui, ctx }.replace_system_version(
                &gap.requirement,
                install_template.as_deref(),
                path,
            )?;
            if is_replaced {
                Outcome::Resolved
            } else {
                Outcome::CanProceed
            }
        }
        RequirementStatus::Unknown | RequirementStatus::NoAccess { .. } => {
            without_asking(gap, checker, ctx)
        }
    })
}

fn without_asking(gap: &GapResult, checker: &GapChecker<'_>, ctx: &InstallerContext) -> Outcome {
    unmet_without_asking(gap, checker, ctx).map_or(Outcome::CanProceed, Outcome::Unmet)
}

fn handle_gap_non_interactive(
    gap: &GapResult,
    checker: &mut GapChecker<'_>,
    ui: &mut dyn OutputWriter,
    ctx: &InstallerContext,
) -> Outcome {
    if let RequirementStatus::SystemOnly { warning, .. } = &gap.status {
        ui.warning(warning);
    }
    activate_or_describe(gap, checker, ctx)
}

fn activate_or_describe(
    gap: &GapResult,
    checker: &mut GapChecker<'_>,
    ctx: &InstallerContext,
) -> Outcome {
    match &gap.status {
        RequirementStatus::Inactive { binary_path, .. } => {
            handle_inactive(gap, binary_path, checker, ctx)
        }
        RequirementStatus::Missing {
            install_template, ..
        } if activate_existing(&gap.requirement, install_template.as_deref(), checker, ctx) => {
            Outcome::Resolved
        }
        _ => without_asking(gap, checker, ctx),
    }
}

fn handle_inactive(
    gap: &GapResult,
    binary_path: &Path,
    checker: &mut GapChecker<'_>,
    ctx: &InstallerContext,
) -> Outcome {
    let Some(folder) = binary_path.parent() else {
        return without_asking(gap, checker, ctx);
    };
    activate(&gap.requirement, folder, checker, ctx);
    match checker.check_one(&gap.requirement) {
        RequirementStatus::SystemOnly { path, .. } => Outcome::SystemVersionStays {
            warning: format!(
                "{} from {} could not be activated. Using the system version at {}.",
                gap.requirement,
                folder.display(),
                path.display()
            ),
        },
        status if status.can_proceed() => Outcome::Resolved,
        _ => without_asking(gap, checker, ctx),
    }
}

pub(super) fn activate(
    requirement: &str,
    folder: &Path,
    checker: &mut GapChecker<'_>,
    ctx: &InstallerContext,
) {
    (ctx.prepend_path)(folder);
    checker.activate(requirement, folder);
}

/// Check a requirement again, activate it if that is all it needs, and return whether
/// steps can use it.
pub(super) fn is_usable_now(
    requirement: &str,
    checker: &mut GapChecker<'_>,
    ctx: &InstallerContext,
) -> bool {
    checker.invalidate(requirement);
    let status = checker.check_one(requirement);
    if let RequirementStatus::Inactive { binary_path, .. } = &status {
        if let Some(folder) = binary_path.parent() {
            activate(requirement, folder, checker, ctx);
            return checker.check_one(requirement).can_proceed();
        }
    }
    status.can_proceed()
}

/// Return whether a service that was just started can be reached, giving it time to start.
fn is_reachable_soon(requirement: &str, checker: &mut GapChecker<'_>) -> bool {
    (0..SERVICE_CHECKS).any(|attempt| {
        if attempt > 0 {
            std::thread::sleep(SERVICE_CHECK_INTERVAL);
        }
        checker.invalidate(requirement);
        checker.check_one(requirement).can_proceed()
    })
}

fn handle_service_down(
    requirement: &str,
    start_command: Option<&str>,
    start_hint: &str,
    checker: &mut GapChecker<'_>,
    ui: &mut dyn UserInterface,
    ctx: &InstallerContext,
) -> Result<Outcome> {
    let not_running = || {
        unmet(
            requirement,
            PrerequisiteFailure::ServiceNotRunning,
            Some(start_hint),
        )
    };
    let Some(cmd) = start_command else {
        return Ok(not_running());
    };

    let prompt = Prompt {
        key: format!("start_{}", requirement),
        question: format!("Start {}? ({})", requirement, cmd),
        prompt_type: PromptType::Confirm,
        default: Some("yes".to_string()),
    };

    if !confirm_prompt(ui, &prompt)? {
        return Ok(not_running());
    }

    let is_running = (ctx.run_command)(cmd) && is_reachable_soon(requirement, checker);
    Ok(if is_running {
        Outcome::Resolved
    } else {
        not_running()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::requirements::probe::{EnvironmentProbe, ProbeEnvironment};
    use crate::requirements::registry::{Requirement, RequirementCheck, RequirementRegistry};
    use crate::requirements::status::RequirementStatus;
    use crate::ui::MockUI;
    use std::path::PathBuf;
    use tempfile::TempDir;

    /// Return the built-in requirements, with mise as available on every machine.
    fn registry_with_mise() -> RequirementRegistry {
        RequirementRegistry::new().with_custom(
            &serde_yaml::from_str("mise: {check: {type: file_exists, path: .}}").unwrap(),
        )
    }

    fn make_probe() -> EnvironmentProbe {
        EnvironmentProbe::for_environment(ProbeEnvironment::default())
    }

    fn blocked_by(requirement: &str, failure: PrerequisiteFailure, hint: &str) -> GapsOutcome {
        GapsOutcome::Unmet(vec![UnmetRequirement {
            requirement: requirement.to_string(),
            failure,
            hint: Some(hint.to_string()),
        }])
    }

    fn stub_ctx(command_succeeds: bool, network_ok: bool) -> InstallerContext {
        InstallerContext {
            run_command: Box::new(move |_| command_succeeds),
            run_project_command: Box::new(move |_| command_succeeds),
            check_network: Box::new(move || network_ok),
            prepend_path: Box::new(|_| {}),
            resolve_install_command: Box::new(|template| Some(format!("run {template}"))),
            mask_secrets: Box::new(str::to_string),
        }
    }

    fn make_checker<'a>(
        registry: &'a RequirementRegistry,
        probe: &'a EnvironmentProbe,
        temp: &TempDir,
    ) -> GapChecker<'a> {
        GapChecker::new(registry, probe, temp.path())
    }

    #[test]
    fn inactive_prepends_path_and_resolves() {
        for interactive in [false, true] {
            let temp = TempDir::new().unwrap();
            std::fs::write(temp.path().join("tool"), "").unwrap();
            let registry = RequirementRegistry::new().with_custom(
                &serde_yaml::from_str("tool: {check: {type: file_exists, path: tool}}").unwrap(),
            );
            let probe = make_probe();
            let mut checker = make_checker(&registry, &probe, &temp);
            let mut ui = MockUI::new();
            ui.set_interactive(true);
            let prepended = Arc::new(Mutex::new(Vec::new()));
            let noted = Arc::clone(&prepended);
            let ctx = InstallerContext {
                run_command: Box::new(|_| true),
                check_network: Box::new(|| true),
                prepend_path: Box::new(move |dir| noted.lock().unwrap().push(dir.to_path_buf())),
                ..stub_ctx(true, true)
            };

            let gaps = vec![GapResult {
                requirement: "tool".to_string(),
                status: RequirementStatus::Inactive {
                    manager: "rbenv".to_string(),
                    binary_path: PathBuf::from("/home/user/.rbenv/versions/3.2/bin/tool"),
                    activation_hint: "eval \"$(rbenv init -)\"".to_string(),
                },
            }];

            let result = handle_gaps(&gaps, &mut checker, &mut ui, interactive, &ctx);
            assert_eq!(result.unwrap(), GapsOutcome::Ready { changed: true });
            assert_eq!(
                *prepended.lock().unwrap(),
                [PathBuf::from("/home/user/.rbenv/versions/3.2/bin")]
            );
            assert!(checker.check_one("tool").is_satisfied());
        }
    }

    #[cfg(unix)]
    #[test]
    fn activation_that_leaves_the_system_version_in_use_says_so() {
        use std::os::unix::fs::PermissionsExt;

        let temp = TempDir::new().unwrap();
        let system = temp.path().join("usr/bin/ruby");
        std::fs::create_dir_all(system.parent().unwrap()).unwrap();
        std::fs::write(&system, "").unwrap();
        std::fs::set_permissions(&system, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = system.parent().unwrap().display().to_string();
        let probe = EnvironmentProbe::for_environment(ProbeEnvironment {
            vars: [("PATH".to_string(), path)].into(),
            homebrew_prefixes: Vec::new(),
        });
        let registry = RequirementRegistry::new();
        let mut checker = make_checker(&registry, &probe, &temp);
        let gaps = [GapResult {
            requirement: "ruby".to_string(),
            status: RequirementStatus::Inactive {
                manager: "rbenv".to_string(),
                binary_path: PathBuf::from("/nonexistent/rbenv/ruby"),
                activation_hint: "rbenv init".to_string(),
            },
        }];

        let expected = format!(
            "ruby from /nonexistent/rbenv could not be activated. Using the system version at {}.",
            system.display()
        );

        let silent = handle_gaps_silently(&gaps, &mut checker, &stub_ctx(true, true));
        assert_eq!(silent.outcome, GapsOutcome::Ready { changed: false });
        assert_eq!(silent.warnings, [expected.as_str()]);

        for interactive in [false, true] {
            let mut ui = MockUI::new();
            let ctx = stub_ctx(true, true);
            let outcome = handle_gaps(&gaps, &mut checker, &mut ui, interactive, &ctx);

            assert_eq!(outcome.unwrap(), GapsOutcome::Ready { changed: false });
            assert_eq!(ui.warnings(), [expected.as_str()], "{interactive}");
        }
    }

    #[test]
    fn inactive_tool_without_a_folder_is_not_activated() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let gaps = [GapResult {
            requirement: "tool".to_string(),
            status: RequirementStatus::Inactive {
                manager: "rbenv".to_string(),
                binary_path: PathBuf::new(),
                activation_hint: "rbenv init".to_string(),
            },
        }];

        let outcome = handle_gaps(
            &gaps,
            &mut checker,
            &mut MockUI::new(),
            true,
            &stub_ctx(true, true),
        );

        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "tool",
                PrerequisiteFailure::NotActivated,
                "Activate rbenv: rbenv init"
            )
        );
    }

    #[test]
    fn invalid_answer_is_reported_as_it_is() {
        let invalid = BivvyError::InvalidAnswer {
            variable: "INSTALL_RUBY".to_string(),
        };

        assert!(matches!(
            question_failure("install_ruby", invalid),
            BivvyError::InvalidAnswer { variable } if variable == "INSTALL_RUBY"
        ));
    }
    fn stopped_redis() -> GapResult {
        GapResult {
            requirement: "redis".to_string(),
            status: RequirementStatus::ServiceDown {
                binary_present: true,
                install_template: None,
                start_command: Some("redis-server".to_string()),
                start_hint: "Start redis".to_string(),
            },
        }
    }

    fn redis_that_runs_while_a_file_exists(temp: &TempDir) -> RequirementRegistry {
        let config = format!(
            "redis: {{check: {{type: service_reachable, command: \"test -f '{}'\"}}}}",
            temp.path().join("running").display()
        );
        RequirementRegistry::new().with_custom(&serde_yaml::from_str(&config).unwrap())
    }

    fn ctx_starting(start: impl Fn() -> bool + Send + Sync + 'static) -> InstallerContext {
        InstallerContext {
            run_command: Box::new(move |_| start()),
            ..stub_ctx(true, true)
        }
    }

    #[test]
    fn started_service_is_checked_again() {
        let temp = TempDir::new().unwrap();
        let registry = redis_that_runs_while_a_file_exists(&temp);
        let probe = EnvironmentProbe::run_with_env(|_| Err(std::env::VarError::NotPresent));
        let mut checker = make_checker(&registry, &probe, &temp);
        checker.seed_cache("ruby", RequirementStatus::Satisfied);
        checker.seed_cache("redis", stopped_redis().status);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        let running = temp.path().join("running");
        let ctx = ctx_starting(move || {
            let running = running.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(700));
                std::fs::write(running, "").unwrap();
            });
            true
        });

        let outcome = handle_gaps(&[stopped_redis()], &mut checker, &mut ui, true, &ctx);

        assert_eq!(outcome.unwrap(), GapsOutcome::Ready { changed: true });
        assert_eq!(ui.prompts_shown(), ["start_redis"]);
        assert!(checker.check_one("redis").is_satisfied());
        assert!(checker.cache_contains("ruby"));
    }

    #[test]
    fn service_that_is_still_down_after_the_start_is_not_running() {
        let temp = TempDir::new().unwrap();
        let registry = redis_that_runs_while_a_file_exists(&temp);
        let probe = make_probe();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);

        let outcome = handle_gaps(
            &[stopped_redis()],
            &mut checker,
            &mut ui,
            true,
            &ctx_starting(|| true),
        );

        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "redis",
                PrerequisiteFailure::ServiceNotRunning,
                "Start redis"
            )
        );
    }

    #[cfg(unix)]
    fn add_program(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    fn managed_tool(
        name: &str,
        depends_on: &[&str],
        system_folder: &Path,
    ) -> (String, Requirement) {
        let requirement = Requirement {
            name: name.to_string(),
            checks: vec![RequirementCheck::ManagedCommand {
                command: name.to_string(),
                managed_path_patterns: vec!["rbenv/".to_string()],
                system_path_patterns: vec![system_folder.display().to_string()],
                version_file: None,
            }],
            install_template: Some("install".to_string()),
            install_hint: Some("install it".to_string()),
            depends_on: depends_on.iter().map(ToString::to_string).collect(),
            install_requires: None,
        };
        (name.to_string(), requirement)
    }

    #[test]
    #[cfg(unix)]
    fn installed_tool_is_usable_from_a_system_folder_or_an_inactive_manager() {
        for folder in ["system", "rbenv/shims"] {
            let temp = TempDir::new().unwrap();
            add_program(&temp.path().join("rbenv/bin/rbenv"));
            std::fs::create_dir_all(temp.path().join("rbenv/shims")).unwrap();
            let system = temp.path().join("system");
            let mut registry = RequirementRegistry::new();
            let (name, tool) = managed_tool("bivvy-tool", &[], &system);
            registry.insert(name, tool);
            let root = temp.path().join("rbenv").display().to_string();
            let probe = EnvironmentProbe::run_with_env(|name| match name {
                "RBENV_ROOT" => Ok(root.clone()),
                _ => Err(std::env::VarError::NotPresent),
            });
            let mut checker =
                make_checker(&registry, &probe, &temp).with_search_path(system.to_str());
            let gaps = [GapResult {
                requirement: "bivvy-tool".to_string(),
                status: checker.check_one("bivvy-tool"),
            }];
            let mut ui = MockUI::new();
            ui.set_interactive(true);
            let installed = temp.path().join(folder).join("bivvy-tool");
            let ctx = ctx_starting(move || {
                add_program(&installed);
                true
            });

            let outcome = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);

            assert_eq!(
                outcome.unwrap(),
                GapsOutcome::Ready { changed: true },
                "{folder}"
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn inactive_dependency_is_activated_without_a_question() {
        let temp = TempDir::new().unwrap();
        add_program(&temp.path().join("rbenv/bin/rbenv"));
        add_program(&temp.path().join("rbenv/shims/bivvy-base"));
        let system = temp.path().join("system");
        let mut registry = RequirementRegistry::new();
        for (name, tool) in [
            managed_tool("bivvy-base", &[], &system),
            managed_tool("bivvy-tool", &["bivvy-base"], &system),
        ] {
            registry.insert(name, tool);
        }
        let root = temp.path().join("rbenv").display().to_string();
        let probe = EnvironmentProbe::run_with_env(|name| match name {
            "RBENV_ROOT" => Ok(root.clone()),
            _ => Err(std::env::VarError::NotPresent),
        });
        let mut checker = make_checker(&registry, &probe, &temp).with_search_path(system.to_str());
        let gaps = [GapResult {
            requirement: "bivvy-tool".to_string(),
            status: checker.check_one("bivvy-tool"),
        }];
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        let installed = temp.path().join("system/bivvy-tool");
        let ctx = ctx_starting(move || {
            add_program(&installed);
            true
        });

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);

        assert_eq!(outcome.unwrap(), GapsOutcome::Ready { changed: true });
        assert_eq!(ui.prompts_shown(), ["install_bivvy-tool"]);
        assert_eq!(
            checker.activated_folders(),
            [temp.path().join("rbenv/shims")]
        );
    }
    #[test]
    fn service_that_fails_to_start_is_not_running() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.set_prompt_response("start_postgres", "yes");
        let ctx = stub_ctx(false, true);

        let gaps = vec![GapResult {
            requirement: "postgres".to_string(),
            status: RequirementStatus::ServiceDown {
                binary_present: true,
                install_template: None,
                start_command: Some("brew services start postgresql@16".to_string()),
                start_hint: "Start PostgreSQL manually".to_string(),
            },
        }];

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "postgres",
                PrerequisiteFailure::ServiceNotRunning,
                "Start PostgreSQL manually"
            )
        );
        assert!(ui.warnings().is_empty(), "{:?}", ui.warnings());
    }

    #[test]
    fn service_without_a_start_command_is_not_running() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "postgres".to_string(),
            status: RequirementStatus::ServiceDown {
                binary_present: false,
                install_template: None,
                start_command: None,
                start_hint: "Install and start PostgreSQL".to_string(),
            },
        }];

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "postgres",
                PrerequisiteFailure::ServiceNotRunning,
                "Install and start PostgreSQL"
            )
        );
        assert!(ui.warnings().is_empty(), "{:?}", ui.warnings());
    }

    #[test]
    fn service_the_user_does_not_start_is_not_running() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.set_prompt_response("start_postgres", "no");
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "postgres".to_string(),
            status: RequirementStatus::ServiceDown {
                binary_present: true,
                install_template: None,
                start_command: Some("brew services start postgresql@16".to_string()),
                start_hint: "Start PostgreSQL manually".to_string(),
            },
        }];

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "postgres",
                PrerequisiteFailure::ServiceNotRunning,
                "Start PostgreSQL manually"
            )
        );
        assert!(ui.warnings().is_empty(), "{:?}", ui.warnings());
    }

    #[test]
    fn missing_prompts_install() {
        let registry = registry_with_mise();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.set_prompt_response("install_mise", "yes");
        ui.set_prompt_response("install_ruby", "yes");
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "ruby".to_string(),
            status: RequirementStatus::Missing {
                install_template: Some("mise-ruby".to_string()),
                install_hint: Some("Install Ruby via mise".to_string()),
            },
        }];

        let _ = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert!(ui.prompts_shown().contains(&"install_ruby".to_string()));
    }

    #[test]
    fn missing_reports_a_declined_install() {
        let registry = registry_with_mise();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.set_prompt_response("install_mise", "yes");
        ui.set_prompt_response("install_ruby", "no");
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "ruby".to_string(),
            status: RequirementStatus::Missing {
                install_template: Some("mise-ruby".to_string()),
                install_hint: Some("Install Ruby via mise".to_string()),
            },
        }];

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "ruby",
                PrerequisiteFailure::Declined,
                "Install Ruby via mise"
            )
        );
        assert!(ui.warnings().is_empty(), "{:?}", ui.warnings());
    }

    #[test]
    fn missing_reports_no_network() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        let ctx = stub_ctx(true, false);

        let gaps = vec![GapResult {
            requirement: "ruby".to_string(),
            status: RequirementStatus::Missing {
                install_template: Some("mise-ruby".to_string()),
                install_hint: Some("Install Ruby via mise".to_string()),
            },
        }];

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "ruby",
                PrerequisiteFailure::NoNetwork,
                "Install Ruby via mise"
            )
        );
        assert!(ui.warnings().is_empty(), "{:?}", ui.warnings());
    }

    #[test]
    fn missing_reports_a_failed_install() {
        let registry = registry_with_mise();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.set_prompt_response("install_mise", "yes");
        ui.set_prompt_response("install_ruby", "yes");
        let ctx = stub_ctx(false, true);

        let gaps = vec![GapResult {
            requirement: "ruby".to_string(),
            status: RequirementStatus::Missing {
                install_template: Some("mise-ruby".to_string()),
                install_hint: Some("Install Ruby via mise".to_string()),
            },
        }];

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "ruby",
                PrerequisiteFailure::InstallFailed,
                "Install Ruby via mise"
            )
        );
        assert!(ui.warnings().is_empty(), "{:?}", ui.warnings());
    }

    #[test]
    fn missing_without_template_reports_no_installer() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "custom-tool".to_string(),
            status: RequirementStatus::Missing {
                install_template: None,
                install_hint: Some("Download from company intranet".to_string()),
            },
        }];

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "custom-tool",
                PrerequisiteFailure::NoInstaller,
                "Download from company intranet"
            )
        );
        assert!(ui.warnings().is_empty(), "{:?}", ui.warnings());
    }

    #[test]
    fn system_only_warns_and_proceeds() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "ruby".to_string(),
            status: RequirementStatus::SystemOnly {
                path: PathBuf::from("/usr/bin/ruby"),
                install_template: None,
                warning: "System Ruby detected at /usr/bin/ruby".to_string(),
            },
        }];

        let result = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert_eq!(result.unwrap(), GapsOutcome::Ready { changed: false });
        assert!(ui.has_warning("System Ruby"));
    }

    #[test]
    fn system_only_offers_managed_install() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.set_prompt_response("managed_install_ruby", "no");
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "ruby".to_string(),
            status: RequirementStatus::SystemOnly {
                path: PathBuf::from("/usr/bin/ruby"),
                install_template: Some("mise-ruby".to_string()),
                warning: "System Ruby detected".to_string(),
            },
        }];

        let result = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert_eq!(result.unwrap(), GapsOutcome::Ready { changed: false });
        assert!(ui
            .prompts_shown()
            .contains(&"managed_install_ruby".to_string()));
    }

    #[test]
    fn non_interactive_system_only_warns_and_proceeds() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "ruby".to_string(),
            status: RequirementStatus::SystemOnly {
                path: PathBuf::from("/usr/bin/ruby"),
                install_template: None,
                warning: "System Ruby".to_string(),
            },
        }];

        let result = handle_gaps(&gaps, &mut checker, &mut ui, false, &ctx);
        assert_eq!(result.unwrap(), GapsOutcome::Ready { changed: false });
        assert!(ui.has_warning("System Ruby"));
    }

    #[test]
    fn non_interactive_missing_blocks() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "ruby".to_string(),
            status: RequirementStatus::Missing {
                install_template: Some("mise-ruby".to_string()),
                install_hint: Some("Install Ruby".to_string()),
            },
        }];

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, false, &ctx);
        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "ruby",
                PrerequisiteFailure::MissingNonInteractive,
                "Install Ruby"
            )
        );
        assert!(ui.warnings().is_empty(), "{:?}", ui.warnings());
    }

    #[test]
    fn non_interactive_service_down_blocks() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "postgres".to_string(),
            status: RequirementStatus::ServiceDown {
                binary_present: true,
                install_template: None,
                start_command: Some("pg_ctl start".to_string()),
                start_hint: "Start PostgreSQL".to_string(),
            },
        }];

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, false, &ctx);
        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "postgres",
                PrerequisiteFailure::ServiceNotRunning,
                "Start PostgreSQL"
            )
        );
        assert!(ui.warnings().is_empty(), "{:?}", ui.warnings());
    }

    #[test]
    fn non_interactive_unknown_blocks() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "mystery-tool".to_string(),
            status: RequirementStatus::Unknown,
        }];

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, false, &ctx);
        assert_eq!(
            outcome.unwrap(),
            blocked_by("mystery-tool", PrerequisiteFailure::NoInstaller, "Define mystery-tool under 'requirements' in the config, or correct its name in 'requires'")
        );
        assert!(ui.warnings().is_empty(), "{:?}", ui.warnings());
    }

    #[test]
    fn missing_reports_a_tool_that_is_still_missing() {
        use crate::config::{CustomRequirement, CustomRequirementCheck};
        use std::collections::HashMap;

        let mut custom = HashMap::new();
        custom.insert(
            "phantom-tool".to_string(),
            CustomRequirement {
                check: CustomRequirementCheck::CommandSucceeds {
                    command: "false".to_string(),
                },
                install_command: None,
                install_template: Some("phantom-install".to_string()),
                install_hint: Some("install-phantom-tool".to_string()),
            },
        );

        let registry = RequirementRegistry::new().with_custom(&custom);
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.set_prompt_response("install_phantom-tool", "yes");

        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "phantom-tool".to_string(),
            status: RequirementStatus::Missing {
                install_template: Some("phantom-install".to_string()),
                install_hint: Some("install-phantom-tool".to_string()),
            },
        }];

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "phantom-tool",
                PrerequisiteFailure::StillMissing,
                "install-phantom-tool"
            )
        );
        assert!(ui.warnings().is_empty(), "{:?}", ui.warnings());
    }

    #[test]
    fn non_interactive_inactive_blocks_when_activation_does_not_help() {
        let registry = RequirementRegistry::new().with_custom(
            &serde_yaml::from_str("tool: {check: {type: file_exists, path: absent}}").unwrap(),
        );
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "tool".to_string(),
            status: RequirementStatus::Inactive {
                manager: "rbenv".to_string(),
                binary_path: PathBuf::from("/home/user/.rbenv/versions/3.2/bin/ruby"),
                activation_hint: "eval \"$(rbenv init -)\"".to_string(),
            },
        }];

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, false, &ctx);
        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "tool",
                PrerequisiteFailure::NotActivated,
                "Activate rbenv: eval \"$(rbenv init -)\""
            )
        );
        assert!(ui.warnings().is_empty(), "{:?}", ui.warnings());
    }

    #[test]
    fn system_only_accepts_managed_install() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.set_prompt_response("managed_install_ruby", "yes");
        ui.set_prompt_response("install_mise", "yes");
        ui.set_prompt_response("install_ruby", "yes");
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "ruby".to_string(),
            status: RequirementStatus::SystemOnly {
                path: PathBuf::from("/usr/bin/ruby"),
                install_template: Some("mise-ruby".to_string()),
                warning: "System Ruby detected".to_string(),
            },
        }];

        let result = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert_eq!(result.unwrap(), GapsOutcome::Ready { changed: false });
        assert!(ui
            .prompts_shown()
            .contains(&"managed_install_ruby".to_string()));
    }

    #[test]
    fn empty_gaps_proceeds() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        let ctx = stub_ctx(true, true);

        let result = handle_gaps(&[], &mut checker, &mut ui, true, &ctx);
        assert_eq!(result.unwrap(), GapsOutcome::Ready { changed: false });
    }

    #[test]
    fn satisfied_gap_proceeds() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "ruby".to_string(),
            status: RequirementStatus::Satisfied,
        }];

        let result = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert_eq!(result.unwrap(), GapsOutcome::Ready { changed: false });
    }

    #[test]
    fn default_context_prepend_path_does_not_mutate_global_env() {
        let original_path = std::env::var("PATH").unwrap_or_default();

        let ctx = default_context();
        (ctx.prepend_path)(Path::new("/fake/prepended/dir"));

        let after_path = std::env::var("PATH").unwrap_or_default();
        assert_eq!(
            original_path, after_path,
            "prepend_path should not mutate global PATH"
        );
    }

    #[test]
    fn default_context_run_command_sees_prepended_path() {
        let temp = TempDir::new().unwrap();
        let bin_dir = temp.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();

        let script_path = bin_dir.join("bivvy_test_tool");
        std::fs::write(&script_path, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let ctx = default_context();

        assert!(
            !(ctx.run_command)("bivvy_test_tool"),
            "tool should not be on PATH before prepend"
        );

        (ctx.prepend_path)(&bin_dir);

        assert!(
            (ctx.run_command)("bivvy_test_tool"),
            "tool should be found after prepend_path"
        );
    }

    #[test]
    fn service_down_prompt_failure_is_propagated() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.fail_prompt("start_postgres");
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "postgres".to_string(),
            status: RequirementStatus::ServiceDown {
                binary_present: true,
                install_template: None,
                start_command: Some("brew services start postgresql@16".to_string()),
                start_hint: "Start PostgreSQL manually".to_string(),
            },
        }];

        let result = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        match result {
            Err(BivvyError::ShellError { message }) => {
                assert!(
                    message.contains("start_postgres"),
                    "expected message to identify the prompt key, got: {message}"
                );
            }
            other => panic!("expected ShellError, got: {other:?}"),
        }
    }

    #[test]
    fn missing_install_prompt_failure_is_propagated() {
        let registry = registry_with_mise();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.fail_prompt("install_ruby");
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "ruby".to_string(),
            status: RequirementStatus::Missing {
                install_template: Some("mise-ruby".to_string()),
                install_hint: Some("Install Ruby via mise".to_string()),
            },
        }];

        let result = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert!(
            matches!(result, Err(BivvyError::ShellError { .. })),
            "expected ShellError on prompt failure, got: {result:?}"
        );
    }

    #[test]
    fn missing_dep_prompt_failure_is_propagated() {
        use crate::config::{CustomRequirement, CustomRequirementCheck};
        use std::collections::HashMap;

        let mut custom = HashMap::new();
        custom.insert(
            "needs-dep".to_string(),
            CustomRequirement {
                check: CustomRequirementCheck::CommandSucceeds {
                    command: "false".to_string(),
                },
                install_command: None,
                install_template: Some("needs-dep-install".to_string()),
                install_hint: Some("install-needs-dep".to_string()),
            },
        );

        let registry = RequirementRegistry::new().with_custom(&custom);
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.fail_prompt("install_needs-dep");
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "needs-dep".to_string(),
            status: RequirementStatus::Missing {
                install_template: Some("needs-dep-install".to_string()),
                install_hint: Some("install-needs-dep".to_string()),
            },
        }];

        let result = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert!(
            matches!(result, Err(BivvyError::ShellError { .. })),
            "expected ShellError on prompt failure, got: {result:?}"
        );
    }

    #[test]
    fn system_only_managed_install_prompt_failure_is_propagated() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.fail_prompt("managed_install_ruby");
        let ctx = stub_ctx(true, true);

        let gaps = vec![GapResult {
            requirement: "ruby".to_string(),
            status: RequirementStatus::SystemOnly {
                path: PathBuf::from("/usr/bin/ruby"),
                install_template: Some("mise-ruby".to_string()),
                warning: "System Ruby detected".to_string(),
            },
        }];

        let result = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);
        assert!(
            matches!(result, Err(BivvyError::ShellError { .. })),
            "expected ShellError on prompt failure, got: {result:?}"
        );
    }

    #[test]
    fn default_context_prepend_path_deduplicates() {
        let ctx = default_context();
        let dir = Path::new("/some/test/dir");

        (ctx.prepend_path)(dir);
        (ctx.prepend_path)(dir);

        assert!(!(ctx.run_command)("nonexistent_binary_xyz123"));
    }

    #[test]
    fn default_context_calls_are_independent() {
        let temp = TempDir::new().unwrap();
        let bin_a = temp.path().join("a-bin");
        let bin_b = temp.path().join("b-bin");
        std::fs::create_dir_all(&bin_a).unwrap();
        std::fs::create_dir_all(&bin_b).unwrap();

        let script_path = bin_a.join("bivvy_m1_independence_tool");
        std::fs::write(&script_path, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let ctx_a = default_context();
        (ctx_a.prepend_path)(&bin_a);
        assert!(
            (ctx_a.run_command)("bivvy_m1_independence_tool"),
            "ctx_a should see its own prepended PATH"
        );

        let ctx_b = default_context();
        assert!(
            !(ctx_b.run_command)("bivvy_m1_independence_tool"),
            "ctx_b must not inherit ctx_a's prepended PATH"
        );
    }

    #[test]
    fn declined_dependency_is_named_with_the_tool_that_needs_it() {
        let requirement = |name: &str, depends_on: Vec<String>| Requirement {
            name: name.to_string(),
            checks: vec![RequirementCheck::FileExists(format!("absent-{name}"))],
            install_template: Some(format!("{name}-install")),
            install_hint: Some(format!("Install {name} by hand")),
            depends_on,
            install_requires: None,
        };
        let mut registry = RequirementRegistry::new();
        registry.insert("base".to_string(), requirement("base", vec![]));
        registry.insert(
            "tool".to_string(),
            requirement("tool", vec!["base".to_string()]),
        );
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let gaps = vec![GapResult {
            requirement: "tool".to_string(),
            status: checker.check_one("tool"),
        }];
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        ui.set_prompt_response("install_base", "no");

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, true, &stub_ctx(true, true));

        assert_eq!(
            outcome.unwrap(),
            blocked_by(
                "base",
                PrerequisiteFailure::Declined,
                "Install base by hand (tool needs base)"
            )
        );
        assert_eq!(ui.prompts_shown(), ["install_base"]);
    }

    #[test]
    fn successful_install_changes_what_is_available() {
        let mut registry = RequirementRegistry::new();
        let temp = TempDir::new().unwrap();
        let tool = temp.path().join("tool");
        registry = registry.with_custom(
            &serde_yaml::from_str(
                "tool: {check: {type: file_exists, path: tool}, install_template: tool-install, install_hint: install tool}",
            )
            .unwrap(),
        );
        let probe = make_probe();
        let mut checker = make_checker(&registry, &probe, &temp);
        let gaps = vec![GapResult {
            requirement: "tool".to_string(),
            status: checker.check_one("tool"),
        }];
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        let ctx = InstallerContext {
            run_command: Box::new(move |_| std::fs::write(&tool, "").is_ok()),
            check_network: Box::new(|| true),
            prepend_path: Box::new(|_| {}),
            ..stub_ctx(true, true)
        };

        let outcome = handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx);

        assert_eq!(outcome.unwrap(), GapsOutcome::Ready { changed: true });
        assert!(checker.check_one("tool").is_satisfied());
    }

    #[test]
    fn every_missing_requirement_is_reported_when_nobody_can_be_asked() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = make_checker(&registry, &probe, &temp);
        let missing = |name: &str, hint: &str| GapResult {
            requirement: name.to_string(),
            status: RequirementStatus::Missing {
                install_template: None,
                install_hint: Some(hint.to_string()),
            },
        };
        let gaps = [missing("ruby", "Use mise"), missing("node", "Use volta")];

        let outcome = handle_gaps(
            &gaps,
            &mut checker,
            &mut MockUI::new(),
            false,
            &stub_ctx(true, true),
        );

        let GapsOutcome::Unmet(unmet) = outcome.unwrap() else {
            panic!("expected unmet requirements");
        };
        let described: Vec<(&str, PrerequisiteFailure, Option<&str>)> = unmet
            .iter()
            .map(|unmet| {
                (
                    unmet.requirement.as_str(),
                    unmet.failure,
                    unmet.hint.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            described,
            [
                ("ruby", PrerequisiteFailure::NoInstaller, Some("Use mise")),
                ("node", PrerequisiteFailure::NoInstaller, Some("Use volta")),
            ]
        );
    }
}
