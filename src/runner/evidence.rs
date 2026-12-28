//! What a step's own conditions say about whether its work is already done.
//!
//! A step can declare `satisfied_when`, `check` or `checks`. This module turns them
//! into one verdict, and reports separately on the conditions that name an output,
//! because a recorded pass is only reused while those outputs are in place.

use std::collections::HashMap;

use crate::checks::evaluator::{CheckEvaluator, EvaluatedCheck};
use crate::checks::{Check, CheckOutcome, CheckResult, PresenceKind, SatisfactionCondition};
use crate::steps::ResolvedStep;

use super::satisfaction::find_named_result;

const MAX_COMMAND_CHARS: usize = 50;

/// What a condition, or a group of conditions, says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The condition holds.
    Passed,
    /// The condition does not hold.
    Failed,
    /// The condition could not be decided, such as a change check without a baseline.
    NoVerdict,
}

impl From<&CheckOutcome> for Verdict {
    fn from(outcome: &CheckOutcome) -> Self {
        match outcome {
            CheckOutcome::Passed => Self::Passed,
            CheckOutcome::Failed => Self::Failed,
            CheckOutcome::Indeterminate(_) => Self::NoVerdict,
        }
    }
}

/// The step field a verdict came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionField {
    /// The step's `satisfied_when` list.
    SatisfiedWhen,
    /// The step's `check` or `checks`.
    Check,
}

impl ConditionField {
    /// Return the field as it is written in the configuration.
    pub fn name(self) -> &'static str {
        match self {
            Self::SatisfiedWhen => "satisfied_when",
            Self::Check => "check",
        }
    }
}

/// The conditions a step declares for its work being done.
#[derive(Debug, Clone, Default)]
pub struct ConfiguredConditions {
    /// The step's `satisfied_when` list. When it has entries, it decides alone.
    pub satisfied_when: Vec<SatisfactionCondition>,
    /// The step's `check`, or its `checks` as one `all` group.
    pub check: Option<Check>,
}

impl ConfiguredConditions {
    /// Return the conditions `step` declares.
    pub fn from_step(step: &ResolvedStep) -> Self {
        Self {
            satisfied_when: step.satisfied_when.clone(),
            check: step.execution.effective_check(),
        }
    }
}

/// The evaluated conditions of a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckEvidence {
    /// The verdict of the field in `decided_by`.
    pub verdict: Verdict,
    /// The field that was evaluated, or `None` when the step declares no conditions.
    pub decided_by: Option<ConditionField>,
    /// The verdict of the conditions that name an output, which are presence and
    /// command conditions. `None` when no condition of the field in `decided_by`
    /// names one, and `NoVerdict` when one was not reached. A group that passed
    /// counts as a passed output, whatever its other alternatives did.
    ///
    /// A condition behind a `ref` is never counted, so `None` does not prove that a
    /// step whose `satisfied_when` uses a `ref` has no output to check.
    pub outputs: Option<Verdict>,
    /// The conditions in `outputs` that did not pass, in words for the user.
    pub output_problem: Option<String>,
    /// The watched targets that are there but could not be compared, in words for the
    /// user. No recorded result is reused while there is one.
    pub history_obstacle: Option<String>,
    /// The conditions behind the verdict. Shows commands as configured, without
    /// the values of their variables.
    pub description: String,
}

impl CheckEvidence {
    /// Evaluate `conditions` for the step called `step_name`.
    ///
    /// `named_check_results` holds the results that `ref` conditions point to.
    pub fn evaluate(
        conditions: &ConfiguredConditions,
        evaluator: &mut CheckEvaluator<'_>,
        named_check_results: &HashMap<String, CheckResult>,
        step_name: &str,
    ) -> Self {
        let (field, evaluated) = if !conditions.satisfied_when.is_empty() {
            let evaluated = conditions
                .satisfied_when
                .iter()
                .map(|condition| match condition {
                    SatisfactionCondition::Check(check) => {
                        EvaluatedCondition::from_check(check, evaluator)
                    }
                    SatisfactionCondition::Ref { check_ref } => EvaluatedCondition::from_ref(
                        check_ref,
                        find_named_result(check_ref, named_check_results, step_name),
                    ),
                })
                .collect();
            (ConditionField::SatisfiedWhen, evaluated)
        } else if let Some(check) = &conditions.check {
            let evaluated = vec![EvaluatedCondition::from_check(check, evaluator)];
            (ConditionField::Check, evaluated)
        } else {
            return Self::without_conditions();
        };
        Self::from_evaluated(field, &evaluated)
    }

    /// Return whether the step's own conditions decide, so its history does not matter.
    pub fn decides_alone(&self) -> bool {
        match self.decided_by {
            Some(ConditionField::SatisfiedWhen) => true,
            Some(ConditionField::Check) => self.verdict != Verdict::NoVerdict,
            None => false,
        }
    }

    fn without_conditions() -> Self {
        Self {
            verdict: Verdict::NoVerdict,
            decided_by: None,
            outputs: None,
            output_problem: None,
            history_obstacle: None,
            description: "no conditions configured".to_string(),
        }
    }

    fn from_evaluated(field: ConditionField, evaluated: &[EvaluatedCondition]) -> Self {
        let verdict = verdict_of_all(evaluated.iter().map(|condition| condition.verdict))
            .unwrap_or(Verdict::NoVerdict);
        let reasons: Vec<&str> = evaluated
            .iter()
            .filter(|condition| condition.verdict == verdict)
            .flat_map(|condition| condition.reasons.iter().map(String::as_str))
            .collect();
        let problems: Vec<&str> = evaluated
            .iter()
            .flat_map(|condition| condition.output_problems.iter().map(String::as_str))
            .collect();
        let obstacles: Vec<&str> = evaluated
            .iter()
            .flat_map(|condition| condition.history_obstacles.iter().map(String::as_str))
            .collect();
        Self {
            verdict,
            decided_by: Some(field),
            outputs: verdict_of_all(evaluated.iter().filter_map(|condition| condition.outputs)),
            output_problem: (!problems.is_empty()).then(|| problems.join(", ")),
            history_obstacle: (!obstacles.is_empty()).then(|| obstacles.join(", ")),
            description: reasons.join(", "),
        }
    }
}

struct EvaluatedCondition {
    verdict: Verdict,
    outputs: Option<Verdict>,
    output_problems: Vec<String>,
    history_obstacles: Vec<String>,
    reasons: Vec<String>,
}

impl EvaluatedCondition {
    fn from_check(check: &Check, evaluator: &mut CheckEvaluator<'_>) -> Self {
        let evaluated = evaluator.evaluate_with_parts(check);
        Self {
            verdict: Verdict::from(&evaluated.result.outcome),
            outputs: output_verdict(check, &evaluated),
            output_problems: output_problems(check, &evaluated),
            history_obstacles: history_obstacles(&evaluated),
            reasons: deciding_reasons(check, &evaluated),
        }
    }

    fn from_ref(check_ref: &str, result: Option<&CheckResult>) -> Self {
        let (verdict, reason) = match result {
            Some(result) => {
                let verdict = Verdict::from(&result.outcome);
                (verdict, describe_verdict(check_ref, verdict))
            }
            None => (
                Verdict::Failed,
                format!("named check '{check_ref}' not found"),
            ),
        };
        Self {
            verdict,
            outputs: None,
            output_problems: Vec::new(),
            history_obstacles: Vec::new(),
            reasons: vec![reason],
        }
    }
}

fn verdict_of_all(verdicts: impl Iterator<Item = Verdict>) -> Option<Verdict> {
    verdicts.reduce(|combined, verdict| match (combined, verdict) {
        (Verdict::Failed, _) | (_, Verdict::Failed) => Verdict::Failed,
        (Verdict::NoVerdict, _) | (_, Verdict::NoVerdict) => Verdict::NoVerdict,
        (Verdict::Passed, Verdict::Passed) => Verdict::Passed,
    })
}

fn group_checks(check: &Check) -> Option<&[Check]> {
    match check {
        Check::All { checks, .. } | Check::Any { checks, .. } => Some(checks),
        Check::Presence { .. } | Check::Execution { .. } | Check::Change { .. } => None,
    }
}

/// Return whether `check` contains a presence or command condition.
pub(crate) fn names_output(check: &Check) -> bool {
    match check {
        Check::Presence { .. } | Check::Execution { .. } => true,
        Check::Change { .. } => false,
        Check::All { checks, .. } | Check::Any { checks, .. } => checks.iter().any(names_output),
    }
}

fn output_verdict(check: &Check, evaluated: &EvaluatedCheck) -> Option<Verdict> {
    if !names_output(check) {
        return None;
    }
    let verdict = Verdict::from(&evaluated.result.outcome);
    match group_checks(check) {
        Some(checks) if verdict != Verdict::Passed => {
            verdict_of_all(checks.iter().enumerate().filter_map(|(position, check)| {
                match evaluated.parts.get(position) {
                    Some(part) => output_verdict(check, part),
                    None => names_output(check).then_some(Verdict::NoVerdict),
                }
            }))
        }
        _ => Some(verdict),
    }
}

fn output_problems(check: &Check, evaluated: &EvaluatedCheck) -> Vec<String> {
    let verdict = Verdict::from(&evaluated.result.outcome);
    if verdict == Verdict::Passed || !names_output(check) {
        return Vec::new();
    }
    match group_checks(check) {
        Some(checks) => checks
            .iter()
            .zip(&evaluated.parts)
            .flat_map(|(check, part)| output_problems(check, part))
            .collect(),
        None => vec![describe_result(check, &evaluated.result)],
    }
}

fn history_obstacles(evaluated: &EvaluatedCheck) -> Vec<String> {
    let own = evaluated
        .blocks_history
        .then(|| evaluated.result.description.clone());
    own.into_iter()
        .chain(evaluated.parts.iter().flat_map(history_obstacles))
        .collect()
}

fn deciding_reasons(check: &Check, evaluated: &EvaluatedCheck) -> Vec<String> {
    let verdict = Verdict::from(&evaluated.result.outcome);
    match group_checks(check) {
        Some(checks) if !evaluated.parts.is_empty() => checks
            .iter()
            .zip(&evaluated.parts)
            .filter(|(_, part)| Verdict::from(&part.result.outcome) == verdict)
            .flat_map(|(check, part)| deciding_reasons(check, part))
            .collect(),
        _ => vec![describe_result(check, &evaluated.result)],
    }
}

fn describe_result(check: &Check, result: &CheckResult) -> String {
    match command_of(check) {
        Some(command) if command.contains("${") => {
            let shown = shortened(command);
            describe_verdict(&shown, Verdict::from(&result.outcome))
        }
        _ => result.description.clone(),
    }
}

fn shortened(command: &str) -> String {
    let command = command.split_whitespace().collect::<Vec<_>>().join(" ");
    if command.chars().count() <= MAX_COMMAND_CHARS {
        return command;
    }
    let start: String = command.chars().take(MAX_COMMAND_CHARS - 3).collect();
    format!("{start}...")
}

fn command_of(check: &Check) -> Option<&str> {
    match check {
        Check::Execution { command, .. } => Some(command),
        Check::Presence {
            command,
            kind: None | Some(PresenceKind::Custom),
            ..
        } => command.as_deref(),
        _ => None,
    }
}

fn describe_verdict(name: &str, verdict: Verdict) -> String {
    let outcome = match verdict {
        Verdict::Passed => "passed",
        Verdict::Failed => "failed",
        Verdict::NoVerdict => "gave no verdict",
    };
    format!("'{name}' {outcome}")
}

#[cfg(test)]
mod tests;
