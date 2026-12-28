//! Words the command that unblocks a step.

use crate::shell::quote::shell_quote;

/// Flags of the current command that a suggested command needs too.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepeatedFlags {
    /// The value of `--project`.
    pub project: Option<String>,
    /// The value of `--config`.
    pub config: Option<String>,
    /// The value of `--env`.
    pub environment: Option<String>,
}

/// The steps a suggested command runs.
#[derive(Debug, Default)]
pub(super) struct UnblockingRun {
    steps: Vec<String>,
    forced_alone: Vec<String>,
    forced_with_dependent: Vec<String>,
    /// Whether the blocked step has to run in the same command.
    pub needs_dependent: bool,
    /// Whether the user has to answer a question.
    pub asks: bool,
    /// Whether a step is not part of the current workflow.
    pub leaves_workflow: bool,
}

impl UnblockingRun {
    pub(super) fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Add a step that a later step in the same command needs.
    pub(super) fn add(&mut self, step: &str) {
        self.add_with_force(step, false, false);
    }

    /// Add a step, and say whether it would be skipped without `--force`.
    pub(super) fn add_with_force(&mut self, step: &str, alone: bool, with_dependent: bool) {
        for (names, is_listed) in [
            (&mut self.steps, true),
            (&mut self.forced_alone, alone),
            (&mut self.forced_with_dependent, with_dependent),
        ] {
            if is_listed && !names.iter().any(|name| name == step) {
                names.push(step.to_string());
            }
        }
    }
}

/// What a suggested command has in common with the current one.
pub(super) struct RunAdvice<'a> {
    pub dependent: &'a str,
    pub workflow_name: Option<&'a str>,
    pub flags: &'a RepeatedFlags,
}

impl RunAdvice<'_> {
    /// Suggest `run`, in `environment` when it is not the current one.
    pub(super) fn describe(&self, run: &UnblockingRun, environment: Option<&str>) -> String {
        let instruction = match (run.needs_dependent, run.asks, run.steps.len()) {
            (true, true, _) => "run them together and answer with",
            (true, false, _) => "run them together with",
            (false, _, 1) => "run it with",
            (false, _, _) => "run them with",
        };
        format!("{instruction}: {}", self.command(run, environment))
    }

    fn command(&self, run: &UnblockingRun, environment: Option<&str>) -> String {
        let mut steps = run.steps.clone();
        let mut forced = &run.forced_alone;
        if run.needs_dependent {
            steps.push(self.dependent.to_string());
            forced = &run.forced_with_dependent;
        }
        let workflow = self.workflow_name.filter(|_| !run.leaves_workflow);
        let selection = if workflow.is_some() { "only" } else { "step" };
        let options = [
            ("project", self.flags.project.clone()),
            ("config", self.flags.config.clone()),
            (
                "workflow",
                workflow
                    .filter(|name| *name != "default")
                    .map(str::to_string),
            ),
            (
                "env",
                environment
                    .map(str::to_string)
                    .or_else(|| self.flags.environment.clone()),
            ),
            (selection, Some(steps.join(","))),
            ("force", (!forced.is_empty()).then(|| forced.join(","))),
        ];
        options
            .into_iter()
            .filter_map(|(option, value)| Some((option, value?)))
            .fold("bivvy run".to_string(), |command, (option, value)| {
                format!("{command} --{option} {}", shell_quote(&value))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_repeats_the_flags_and_quotes_values() {
        let flags = RepeatedFlags {
            project: Some("my project".to_string()),
            config: Some("my config.yml".to_string()),
            environment: Some("ci".to_string()),
        };
        let advice = RunAdvice {
            dependent: "test",
            workflow_name: Some("gate"),
            flags: &flags,
        };
        let mut run = UnblockingRun::default();
        run.add("format");
        run.add_with_force("lint", true, false);

        assert_eq!(
            advice.describe(&run, None),
            "run them with: bivvy run --project 'my project' --config 'my config.yml' --workflow gate --env ci --only format,lint --force lint"
        );

        run.needs_dependent = true;
        run.leaves_workflow = true;
        assert_eq!(
            advice.describe(&run, Some("dev")),
            "run them together with: bivvy run --project 'my project' --config 'my config.yml' --env dev --step format,lint,test"
        );
    }
}
