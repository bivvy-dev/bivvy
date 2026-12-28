//! Installs a missing tool and the tools it needs, and looks for them again.

use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::requirements::checker::GapChecker;
use crate::requirements::install_command::{package_managers, template_installs};
use crate::requirements::installer::{
    activate, confirm_prompt, is_usable_now, unmet_without_asking, InstallerContext,
};
use crate::requirements::prerequisite::{PrerequisiteFailure, UnmetRequirement};
use crate::requirements::status::{GapResult, RequirementStatus};
use crate::requirements::version_manager::{ManagedInstall, ManagedTool};
use crate::ui::{Prompt, PromptType, UserInterface};

/// How bivvy can install a tool.
#[derive(Debug)]
pub(super) struct ToolInstaller {
    command: String,
    managed: Option<ManagedTool>,
    /// Whether the command is the `install_command` from the project's config.
    is_project_command: bool,
}

/// Why bivvy can't install a tool.
#[derive(Debug)]
pub(super) struct NoInstaller {
    /// What the user can do instead.
    pub(super) hint: Option<String>,
    /// Whether only the project's version is missing.
    needs_version: bool,
}

impl NoInstaller {
    fn with_hint(hint: Option<String>) -> Self {
        Self {
            hint,
            needs_version: false,
        }
    }
}

/// What came of offering an install.
enum Offer {
    Installed,
    Unmet(UnmetRequirement),
}

/// Return how to install a missing tool, or a hint for the user when bivvy can't.
pub(super) fn find_installer(
    requirement: &str,
    template: Option<&str>,
    hint: Option<&str>,
    checker: &GapChecker<'_>,
    ctx: &InstallerContext,
) -> std::result::Result<ToolInstaller, NoInstaller> {
    let registry = checker.registry();
    if let Some(command) = registry.install_command(requirement) {
        return Ok(ToolInstaller {
            command: command.to_string(),
            managed: None,
            is_project_command: true,
        });
    }
    let own_hint = || NoInstaller::with_hint(hint.map(str::to_string));
    let template = template.ok_or_else(own_hint)?;
    let command = registry
        .get(requirement)
        .is_none_or(|definition| template_installs(template, definition))
        .then(|| (ctx.resolve_install_command)(template))
        .flatten();
    let Some(command) = command else {
        return Err(if registry.is_custom(requirement) {
            NoInstaller::with_hint(Some(migration_hint(requirement, hint)))
        } else {
            own_hint()
        });
    };
    let managed = ManagedTool::from_template(template, &command);
    if let Some(problem) = managed
        .as_ref()
        .and_then(|managed| managed.version_problem(checker.project_root()))
    {
        return Err(NoInstaller {
            hint: Some(problem),
            needs_version: true,
        });
    }
    let package_managers = package_managers(template, &command);
    if !package_managers.is_empty()
        && !package_managers
            .iter()
            .any(|name| checker.knows_program(name))
    {
        return Err(own_hint());
    }
    Ok(ToolInstaller {
        command,
        managed,
        is_project_command: false,
    })
}

fn migration_hint(requirement: &str, hint: Option<&str>) -> String {
    let migration = format!(
        "set install_command for {requirement} under requirements to have bivvy install it"
    );
    match hint {
        Some(hint) => format!(
            "{} (bivvy only shows install_hint: {migration})",
            hint.trim().trim_end_matches('.')
        ),
        None => migration,
    }
}

/// Activate the version that a version manager already has for a missing tool. Returns
/// whether steps can use it.
pub(super) fn activate_existing(
    requirement: &str,
    template: Option<&str>,
    checker: &mut GapChecker<'_>,
    ctx: &InstallerContext,
) -> bool {
    let Ok(installer) = find_installer(requirement, template, None, checker, ctx) else {
        return false;
    };
    let Some((_, programs)) = installed_by_manager(&installer, checker) else {
        return false;
    };
    activate_programs(requirement, &programs, checker, ctx);
    checker.check_one(requirement).can_proceed()
}

/// Return the manager and the programs of the version it would install, if it already
/// has that version and the steps don't use it yet.
fn installed_by_manager(
    installer: &ToolInstaller,
    checker: &GapChecker<'_>,
) -> Option<(&'static str, Vec<PathBuf>)> {
    let managed = installer.managed.as_ref()?;
    let programs = managed.plan(checker).find(checker)?;
    let are_in_use = programs.iter().all(|program| checker.is_in_use(program));
    (!are_in_use).then(|| (managed.manager_name(), programs))
}

fn activate_programs(
    requirement: &str,
    programs: &[PathBuf],
    checker: &mut GapChecker<'_>,
    ctx: &InstallerContext,
) {
    checker.invalidate(requirement);
    for program in programs {
        if let Some(folder) = program.parent().filter(|_| !checker.is_in_use(program)) {
            activate(requirement, folder, checker, ctx);
        }
    }
}

/// Offers installs to the user and carries them out.
pub(super) struct InstallDesk<'d, 'c> {
    pub(super) checker: &'d mut GapChecker<'c>,
    pub(super) ui: &'d mut dyn UserInterface,
    pub(super) ctx: &'d InstallerContext,
}

impl InstallDesk<'_, '_> {
    /// Offer to install a missing tool. Returns why it is still not available, or
    /// `None` when it is.
    pub(super) fn provide(
        &mut self,
        requirement: &str,
        template: Option<&str>,
        hint: Option<&str>,
    ) -> Result<Option<UnmetRequirement>> {
        if activate_existing(requirement, template, self.checker, self.ctx) {
            return Ok(None);
        }
        let installer = find_installer(requirement, template, hint, self.checker, self.ctx);
        let offer = match installer {
            Err(no_installer) => Offer::Unmet(unmet(
                requirement,
                PrerequisiteFailure::NoInstaller,
                no_installer.hint,
            )),
            Ok(_) if !(self.ctx.check_network)() => Offer::Unmet(unmet(
                requirement,
                PrerequisiteFailure::NoNetwork,
                hint.map(str::to_string),
            )),
            Ok(installer) => match self.provide_dependencies(requirement)? {
                Some(missing) => Offer::Unmet(missing),
                None => self.offer(requirement, None, &installer, hint)?,
            },
        };
        Ok(match offer {
            Offer::Installed => None,
            Offer::Unmet(unmet) => Some(unmet),
        })
    }

    /// Offer a managed version of a tool of which a system version is in use. Returns
    /// whether the managed version is used from now on, and tells the user when an
    /// install they agreed to doesn't lead to that.
    pub(super) fn replace_system_version(
        &mut self,
        requirement: &str,
        template: Option<&str>,
        system_version: &Path,
    ) -> Result<bool> {
        let installer = match find_installer(requirement, template, None, self.checker, self.ctx) {
            Ok(installer) => installer,
            Err(no_installer) => {
                if let Some(hint) = no_installer.hint.filter(|_| no_installer.needs_version) {
                    self.ui.warning(&format!(
                        "bivvy can't install a managed version of {requirement}. To change that, {hint}."
                    ));
                }
                return Ok(false);
            }
        };
        let problem = match installed_by_manager(&installer, self.checker) {
            Some((manager, programs)) => {
                let question = format!(
                    "Use the managed version of {requirement} that {manager} already has? ({})",
                    programs
                        .last()
                        .and_then(|program| program.parent())
                        .map(|folder| folder.display().to_string())
                        .unwrap_or_default()
                );
                if !self.agrees_to_managed_version(requirement, question)? {
                    return Ok(false);
                }
                activate_programs(requirement, &programs, self.checker, self.ctx);
                (!self.checker.check_one(requirement).is_satisfied())
                    .then(|| format!("{requirement} from {manager} could not be activated."))
            }
            None => {
                let planned = self.plan(&installer);
                let question = self.question(
                    &format!("Install a managed version of {requirement}?"),
                    requirement,
                    &planned,
                );
                if !self.agrees_to_managed_version(requirement, question)? {
                    return Ok(false);
                }
                self.install_managed_version(requirement, &planned)?
            }
        };
        if let Some(problem) = &problem {
            self.ui.warning(&format!(
                "{problem} Using the system version at {}.",
                system_version.display()
            ));
        }
        Ok(problem.is_none())
    }

    /// Install a managed version, and return what went wrong.
    fn install_managed_version(
        &mut self,
        requirement: &str,
        planned: &PlannedInstall,
    ) -> Result<Option<String>> {
        if !(self.ctx.check_network)() {
            return Ok(Some(format!(
                "A managed version of {requirement} needs a network to install, and there is none."
            )));
        }
        if let Some(missing) = self.provide_dependencies(requirement)? {
            return Ok(Some(format!(
                "The managed install of {requirement} needs {}, which is not installed.",
                missing.requirement
            )));
        }
        if !self.run(planned) {
            return Ok(Some(format!(
                "The managed install of {requirement} failed."
            )));
        }
        let is_managed = self.finds_installed(requirement, planned)
            && self.checker.check_one(requirement).is_satisfied();
        Ok((!is_managed).then(|| {
            format!(
                "The managed install of {requirement} finished, but bivvy can't find that version."
            )
        }))
    }

    /// Provide what a tool needs before it can be installed. Returns the first tool that
    /// is not available.
    fn provide_dependencies(&mut self, requirement: &str) -> Result<Option<UnmetRequirement>> {
        let dependencies = match self.checker.resolve_install_deps(requirement) {
            Ok(dependencies) => dependencies,
            Err(problem) => {
                self.ui.warning(&format!(
                    "Could not resolve dependencies for '{requirement}': {problem}"
                ));
                return Ok(None);
            }
        };
        for dependency in dependencies.iter().filter(|name| *name != requirement) {
            if is_usable_now(dependency, self.checker, self.ctx) {
                continue;
            }
            let status = self.checker.check_one(dependency);
            if let Some(missing) = self.provide_dependency(dependency, status, requirement)? {
                return Ok(Some(missing));
            }
        }
        Ok(None)
    }

    fn provide_dependency(
        &mut self,
        dependency: &str,
        status: RequirementStatus,
        needed_by: &str,
    ) -> Result<Option<UnmetRequirement>> {
        let hint = dependency_hint(dependency, &status, needed_by);
        let RequirementStatus::Missing {
            install_template, ..
        } = &status
        else {
            let gap = GapResult {
                requirement: dependency.to_string(),
                status,
            };
            return Ok(unmet_without_asking(&gap, self.checker, self.ctx));
        };
        let template = install_template.as_deref();
        if activate_existing(dependency, template, self.checker, self.ctx) {
            return Ok(None);
        }
        match find_installer(dependency, template, Some(&hint), self.checker, self.ctx) {
            Err(no_installer) => Ok(Some(unmet(
                dependency,
                PrerequisiteFailure::NoInstaller,
                no_installer.hint,
            ))),
            Ok(installer) => {
                match self.offer(dependency, Some(needed_by), &installer, Some(&hint))? {
                    Offer::Installed => Ok(None),
                    Offer::Unmet(unmet) => Ok(Some(unmet)),
                }
            }
        }
    }

    fn offer(
        &mut self,
        requirement: &str,
        needed_by: Option<&str>,
        installer: &ToolInstaller,
        hint: Option<&str>,
    ) -> Result<Offer> {
        let because = |failure| Offer::Unmet(unmet(requirement, failure, hint.map(str::to_string)));
        let planned = self.plan(installer);
        let request = match needed_by {
            Some(tool) => format!("Install {requirement}, which {tool} needs?"),
            None => format!("Install {requirement}?"),
        };
        let question = self.question(&request, requirement, &planned);
        if !self.agrees(&format!("install_{requirement}"), question, "yes")? {
            return Ok(because(PrerequisiteFailure::Declined));
        }
        if !self.run(&planned) {
            return Ok(because(PrerequisiteFailure::InstallFailed));
        }
        if self.finds_installed(requirement, &planned) {
            return Ok(Offer::Installed);
        }
        let status = self.checker.check_one(requirement);
        let gap = GapResult {
            requirement: requirement.to_string(),
            status,
        };
        let is_installed_but_unusable = matches!(
            gap.status,
            RequirementStatus::NoAccess { .. } | RequirementStatus::ServiceDown { .. }
        );
        Ok(is_installed_but_unusable
            .then(|| unmet_without_asking(&gap, self.checker, self.ctx))
            .flatten()
            .map_or_else(|| because(PrerequisiteFailure::StillMissing), Offer::Unmet))
    }

    fn plan(&self, installer: &ToolInstaller) -> PlannedInstall {
        let install = installer
            .managed
            .as_ref()
            .map(|managed| managed.plan(self.checker));
        PlannedInstall {
            command: install
                .as_ref()
                .map_or(&installer.command, |install| &install.command)
                .clone(),
            side_effect: installer
                .managed
                .as_ref()
                .and_then(ManagedTool::side_effect),
            is_project_command: installer.is_project_command,
            managed: install,
        }
    }

    fn finds_installed(&mut self, requirement: &str, planned: &PlannedInstall) -> bool {
        self.checker.look_again();
        let Some(managed) = &planned.managed else {
            return is_usable_now(requirement, self.checker, self.ctx);
        };
        let Some(programs) = managed.find(self.checker) else {
            return false;
        };
        activate_programs(requirement, &programs, self.checker, self.ctx);
        self.checker.check_one(requirement).can_proceed()
    }

    fn run(&self, planned: &PlannedInstall) -> bool {
        for folder in self.checker.known_folders() {
            (self.ctx.prepend_path)(folder);
        }
        if planned.is_project_command {
            (self.ctx.run_project_command)(&planned.command)
        } else {
            (self.ctx.run_command)(&planned.command)
        }
    }

    /// Return a question that shows the command, and show a command with several lines
    /// above it.
    fn question(&mut self, request: &str, requirement: &str, planned: &PlannedInstall) -> String {
        let request = match planned.side_effect {
            Some(side_effect) => format!("{request} {side_effect}"),
            None => request.to_string(),
        };
        let command = (self.ctx.mask_secrets)(planned.command.trim());
        let lines: Vec<String> = command.split('\n').map(visible).collect();
        if let [line] = lines.as_slice() {
            return format!("{request} ({line})");
        }
        self.ui
            .message(&format!("Commands that install {requirement}:"));
        for line in &lines {
            self.ui.message(&format!("  {line}"));
        }
        format!("{request} (runs the commands above)")
    }

    fn agrees_to_managed_version(&mut self, requirement: &str, question: String) -> Result<bool> {
        self.agrees(&format!("managed_install_{requirement}"), question, "no")
    }

    fn agrees(&mut self, key: &str, question: String, default: &str) -> Result<bool> {
        confirm_prompt(
            self.ui,
            &Prompt {
                key: key.to_string(),
                question,
                prompt_type: PromptType::Confirm,
                default: Some(default.to_string()),
            },
        )
    }
}

/// An install as the user agreed to it.
struct PlannedInstall {
    command: String,
    side_effect: Option<&'static str>,
    is_project_command: bool,
    managed: Option<ManagedInstall>,
}

/// Replace characters that could hide a part of the text from the user.
fn visible(text: &str) -> String {
    let can_hide_text = |character: char| {
        character.is_control()
            || matches!(
                character,
                '\u{ad}'
                    | '\u{61c}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{2800}'
                    | '\u{3164}'
                    | '\u{feff}'
                    | '\u{e0000}'..='\u{e007f}'
            )
    };
    text.chars()
        .map(|character| {
            if character == '\t' {
                "    ".to_string()
            } else if can_hide_text(character) {
                character.escape_default().to_string()
            } else {
                character.to_string()
            }
        })
        .collect()
}

fn unmet(
    requirement: &str,
    failure: PrerequisiteFailure,
    hint: Option<String>,
) -> UnmetRequirement {
    UnmetRequirement {
        requirement: requirement.to_string(),
        failure,
        hint,
    }
}

fn dependency_hint(dependency: &str, status: &RequirementStatus, needed_by: &str) -> String {
    let install = match status {
        RequirementStatus::Missing {
            install_hint: Some(hint),
            ..
        } => hint.trim().trim_end_matches('.').to_string(),
        _ => format!("Install {dependency}"),
    };
    format!("{install} ({needed_by} needs {dependency})")
}

#[cfg(test)]
mod tests;
