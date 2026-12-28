//! Why something a step needs is not available, in words for the user.

/// Why bivvy could not provide a tool or service that a step needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrerequisiteFailure {
    /// The user declined the install.
    Declined,
    /// The install command failed.
    InstallFailed,
    /// The install succeeded, but the tool still can't be found.
    StillMissing,
    /// Bivvy has no installer for the tool.
    NoInstaller,
    /// The install needs a network, and there is none.
    NoNetwork,
    /// The service is not running or can't be reached.
    ServiceNotRunning,
    /// The tool is installed by a version manager that is not active in this shell.
    NotActivated,
    /// The tool is missing and nobody can be asked about installing it.
    MissingNonInteractive,
}

/// A tool or service that a step needs and that is not available.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmetRequirement {
    /// The name of the requirement.
    pub requirement: String,
    /// Why it is not available.
    pub failure: PrerequisiteFailure,
    /// How the user can provide it.
    pub hint: Option<String>,
}

impl UnmetRequirement {
    /// Describe what is wrong and what to do next.
    ///
    /// ```
    /// use bivvy::requirements::prerequisite::{PrerequisiteFailure, UnmetRequirement};
    ///
    /// let unmet = UnmetRequirement {
    ///     requirement: "ruby".to_string(),
    ///     failure: PrerequisiteFailure::Declined,
    ///     hint: Some("Install Ruby with mise".to_string()),
    /// };
    ///
    /// assert_eq!(
    ///     unmet.message(),
    ///     "Blocked (ruby is missing: you declined the install). Next: Install Ruby with mise, then run bivvy again"
    /// );
    /// ```
    pub fn message(&self) -> String {
        describe_unmet([self])
    }

    fn cause(&self) -> String {
        let name = &self.requirement;
        match self.failure {
            PrerequisiteFailure::Declined => {
                format!("{name} is missing: you declined the install")
            }
            PrerequisiteFailure::InstallFailed => format!("{name} is missing: the install failed"),
            PrerequisiteFailure::StillMissing => {
                format!("{name} is still missing after the install")
            }
            PrerequisiteFailure::NoInstaller => {
                format!("{name} is missing: bivvy can't install it")
            }
            PrerequisiteFailure::NoNetwork => {
                format!("{name} is missing: the install needs a network, and there is none")
            }
            PrerequisiteFailure::ServiceNotRunning => format!("{name} is not running"),
            PrerequisiteFailure::NotActivated => {
                format!("{name} is installed but not active in this shell")
            }
            PrerequisiteFailure::MissingNonInteractive => {
                format!("{name} is missing: nobody can be asked about installing it")
            }
        }
    }

    fn next_step(&self) -> String {
        let hint = self
            .hint
            .as_deref()
            .map(|hint| hint.trim().trim_end_matches('.'))
            .filter(|hint| !hint.is_empty());
        let verb = match self.failure {
            PrerequisiteFailure::Declined
            | PrerequisiteFailure::InstallFailed
            | PrerequisiteFailure::NoInstaller => "install",
            PrerequisiteFailure::ServiceNotRunning => "start",
            PrerequisiteFailure::NotActivated => "activate",
            PrerequisiteFailure::StillMissing => {
                return with_install_hint("open a new shell and run bivvy again", hint);
            }
            PrerequisiteFailure::NoNetwork => {
                return with_install_hint("connect to a network and run bivvy again", hint);
            }
            PrerequisiteFailure::MissingNonInteractive => {
                return with_install_hint(
                    "run bivvy in a terminal without --non-interactive",
                    hint,
                );
            }
        };
        let action = hint.map_or_else(|| format!("{verb} {}", self.requirement), str::to_string);
        format!("{action}, then run bivvy again")
    }
}

fn with_install_hint(action: &str, hint: Option<&str>) -> String {
    match hint {
        Some(hint) => format!("{action}. Install hint: {hint}"),
        None => action.to_string(),
    }
}

/// Describe everything that keeps a step from running, and what to do next.
pub(crate) fn describe_unmet<'u>(unmet: impl IntoIterator<Item = &'u UnmetRequirement>) -> String {
    let (causes, next_steps): (Vec<String>, Vec<String>) = unmet
        .into_iter()
        .map(|unmet| (unmet.cause(), unmet.next_step()))
        .unzip();
    format!(
        "Blocked ({}). Next: {}",
        causes.join("; "),
        next_steps.join(". Also: ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(failure: PrerequisiteFailure, hint: Option<&str>) -> String {
        UnmetRequirement {
            requirement: "ruby".to_string(),
            failure,
            hint: hint.map(str::to_string),
        }
        .message()
    }

    #[test]
    fn each_failure_names_the_tool_the_cause_and_the_hint() {
        for (failure, expected) in [
            (
                PrerequisiteFailure::Declined,
                "Blocked (ruby is missing: you declined the install). Next: Use mise, then run bivvy again",
            ),
            (
                PrerequisiteFailure::InstallFailed,
                "Blocked (ruby is missing: the install failed). Next: Use mise, then run bivvy again",
            ),
            (
                PrerequisiteFailure::StillMissing,
                "Blocked (ruby is still missing after the install). Next: open a new shell and run bivvy again. Install hint: Use mise",
            ),
            (
                PrerequisiteFailure::NoInstaller,
                "Blocked (ruby is missing: bivvy can't install it). Next: Use mise, then run bivvy again",
            ),
            (
                PrerequisiteFailure::NoNetwork,
                "Blocked (ruby is missing: the install needs a network, and there is none). Next: connect to a network and run bivvy again. Install hint: Use mise",
            ),
            (
                PrerequisiteFailure::ServiceNotRunning,
                "Blocked (ruby is not running). Next: Use mise, then run bivvy again",
            ),
            (
                PrerequisiteFailure::NotActivated,
                "Blocked (ruby is installed but not active in this shell). Next: Use mise, then run bivvy again",
            ),
            (
                PrerequisiteFailure::MissingNonInteractive,
                "Blocked (ruby is missing: nobody can be asked about installing it). Next: run bivvy in a terminal without --non-interactive. Install hint: Use mise",
            ),
        ] {
            assert_eq!(message(failure, Some("Use mise")), expected);
            assert_eq!(message(failure, Some(" Use mise. ")), expected);
        }
    }

    #[test]
    fn failure_without_a_hint_still_says_what_to_do() {
        for (failure, expected) in [
            (
                PrerequisiteFailure::Declined,
                "Next: install ruby, then run bivvy again",
            ),
            (
                PrerequisiteFailure::InstallFailed,
                "Next: install ruby, then run bivvy again",
            ),
            (
                PrerequisiteFailure::StillMissing,
                "Next: open a new shell and run bivvy again",
            ),
            (
                PrerequisiteFailure::NoInstaller,
                "Next: install ruby, then run bivvy again",
            ),
            (
                PrerequisiteFailure::NoNetwork,
                "Next: connect to a network and run bivvy again",
            ),
            (
                PrerequisiteFailure::ServiceNotRunning,
                "Next: start ruby, then run bivvy again",
            ),
            (
                PrerequisiteFailure::NotActivated,
                "Next: activate ruby, then run bivvy again",
            ),
            (
                PrerequisiteFailure::MissingNonInteractive,
                "Next: run bivvy in a terminal without --non-interactive",
            ),
        ] {
            for hint in [None, Some(""), Some(" ")] {
                let message = message(failure, hint);
                assert!(message.ends_with(expected), "{message}");
            }
        }
    }
}
