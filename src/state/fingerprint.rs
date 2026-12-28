//! Identifies everything that decides whether a step's recorded result still counts.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::interpolation::{
    interpolate_if_needed, parse_interpolation, InterpolationContext, Segment,
};
use crate::steps::executor::{
    build_step_env, build_step_env_lenient, STEP_EXIT_CODE_ENV, STEP_NAME_ENV, STEP_OUTCOME_ENV,
};

use super::declared_inputs::{
    hash_env_values, hash_key_commands, DeclaredCommand, DeclaredKeyInputs,
};
use super::hashing::{hash_field, hash_len, hash_list};
use super::input_content::{read_project_inputs, InputSpec, ProjectScan};
use super::key_inputs::{current_platform, KeyComputeInputs};

const FINGERPRINT_FORMAT: &str = "1";

/// Identity of a step's effective definition, context and input files.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Fingerprint(String);

impl Fingerprint {
    /// Return the `tree-<sha256 hex>` form.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Result of computing a step's [`Fingerprint`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FingerprintOutcome {
    /// Everything the step declares could be read.
    Known {
        /// Identity to compare recorded results against.
        fingerprint: Fingerprint,
        /// Digest of each selected file, keyed by its path from the project folder.
        file_hashes: BTreeMap<String, String>,
    },
    /// Something the step declares could not be read, so no recorded result matches.
    Unknown {
        /// What could not be read. Never contains a variable's value.
        reason: String,
    },
}

/// Whether a tool in the step's `requires` is installed.
///
/// The version of the tool is not known. An upgrade only changes the fingerprint through a
/// version command in `result_key` or `settings.state.key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolPresence {
    /// The tool is installed.
    Installed,
    /// The tool is not installed, so the fingerprint is unknown.
    Missing,
}

/// Everything needed to compute a step's [`Fingerprint`].
pub struct FingerprintRequest<'a> {
    /// The effective step, its settings and its environment.
    pub key: KeyComputeInputs<'a>,
    /// One entry for each name in the step's `requires`. A name without an entry
    /// makes the fingerprint unknown.
    pub tools: &'a BTreeMap<String, ToolPresence>,
}

impl FingerprintRequest<'_> {
    pub(super) fn runs_commands(&self) -> bool {
        !self.key.state_settings.key.commands.is_empty()
            || self
                .key
                .declared_inputs
                .is_some_and(DeclaredKeyInputs::runs_commands)
    }
}

/// Compute the fingerprint of a step from what `scan` reads in its project.
pub(super) fn compute_fingerprint_from(
    request: &FingerprintRequest<'_>,
    scan: &ProjectScan,
) -> FingerprintOutcome {
    match read_fingerprint(request, scan) {
        Ok((fingerprint, file_hashes)) => FingerprintOutcome::Known {
            fingerprint,
            file_hashes,
        },
        Err(reason) => FingerprintOutcome::Unknown { reason },
    }
}

fn read_fingerprint(
    request: &FingerprintRequest<'_>,
    scan: &ProjectScan,
) -> Result<(Fingerprint, BTreeMap<String, String>), String> {
    let key = &request.key;
    let step_env = effective_environment(key)?;

    let mut hasher = Sha256::new();
    hash_field(&mut hasher, b"format", Some(FINGERPRINT_FORMAT));
    hash_field(&mut hasher, b"step", Some(&key.step.name));
    hash_field(&mut hasher, b"working_folder", scan.subpath());
    hash_run_context(&mut hasher, key);
    if key.state_settings.key.settings {
        hash_step_definition(&mut hasher, key, &step_env)?;
    }
    hash_shared_key(&mut hasher, key, &step_env)?;
    hash_required_tools(&mut hasher, &key.step.requires, request.tools)?;

    let declared = key
        .declared_inputs
        .map(|declared| declared.try_fingerprint(key.project_root))
        .transpose()?;
    hash_field(&mut hasher, b"result_key", declared.as_deref());

    let content = key
        .declared_inputs
        .is_none_or(DeclaredKeyInputs::includes_files)
        .then(|| read_project_inputs(scan, &InputSpec::from_patterns(key.input_files)))
        .transpose()?;
    let digest = content.as_ref().map(|content| content.digest.as_str());
    hash_field(&mut hasher, b"files", digest);

    let fingerprint = Fingerprint(format!("tree-{}", hex::encode(hasher.finalize())));
    let file_hashes = content
        .map(|content| content.file_hashes)
        .unwrap_or_default();
    Ok((fingerprint, file_hashes))
}

fn effective_environment(key: &KeyComputeInputs<'_>) -> Result<HashMap<String, String>, String> {
    build_step_env(
        key.step,
        key.project_root,
        key.step_base_env,
        key.process_env,
    )
    .map_err(|_| match &key.step.env_vars.env_file {
        Some(path) => format!("could not load the step's env_file '{}'", path.display()),
        None => "could not read the step's environment variables".to_string(),
    })
}

fn hash_run_context(hasher: &mut Sha256, key: &KeyComputeInputs<'_>) {
    let included = &key.state_settings.key;
    let platform = included.platform.then(|| {
        key.platform_override
            .map(str::to_string)
            .unwrap_or_else(current_platform)
    });
    let environment = included
        .environment
        .then(|| key.active_environment.unwrap_or("default"));
    let workflow = key.workflow_name.filter(|_| included.workflow);
    hash_field(hasher, b"platform", platform.as_deref());
    hash_field(hasher, b"environment", environment);
    hash_field(hasher, b"workflow", workflow);
}

fn hash_step_definition(
    hasher: &mut Sha256,
    key: &KeyComputeInputs<'_>,
    step_env: &HashMap<String, String>,
) -> Result<(), String> {
    let step = key.step;
    let context = step_interpolation(key, step_env);
    let mut after_context = context.clone();
    for name in [STEP_OUTCOME_ENV, STEP_NAME_ENV, STEP_EXIT_CODE_ENV] {
        after_context
            .env
            .insert(name.to_string(), format!("${{{name}}}"));
    }

    let command = resolve_text(&step.execution.command, &context)?;
    hash_field(hasher, b"command", Some(&command));
    hash_list(
        hasher,
        b"before",
        &resolve_all(&step.hooks.before, &context)?,
    );
    hash_list(
        hasher,
        b"after",
        &resolve_all(&step.hooks.after, &after_context)?,
    );
    hash_field(
        hasher,
        b"after_always",
        step.hooks.after_always.map(yes_or_no),
    );
    hash_field(
        hasher,
        b"requires_sudo",
        Some(yes_or_no(step.execution.requires_sudo)),
    );
    hash_list(hasher, b"requires", &step.requires);
    hash_list(hasher, b"input_files", key.input_files);
    hash_env_values(hasher, &configured_variable_names(key), step_env);
    Ok(())
}

fn hash_shared_key(
    hasher: &mut Sha256,
    key: &KeyComputeInputs<'_>,
    step_env: &HashMap<String, String>,
) -> Result<(), String> {
    let shared = &key.state_settings.key;
    let context = step_interpolation(key, step_env);
    let commands: Vec<DeclaredCommand> = shared
        .commands
        .iter()
        .map(|command| DeclaredCommand::new(command, &context))
        .collect();
    hash_env_values(hasher, &shared.env, step_env);
    hash_key_commands(hasher, &commands, key.project_root, step_env)
}

fn hash_required_tools(
    hasher: &mut Sha256,
    requires: &[String],
    tools: &BTreeMap<String, ToolPresence>,
) -> Result<(), String> {
    let required: BTreeSet<&String> = requires.iter().collect();
    hash_len(hasher, b"tools", required.len());
    for tool in required {
        hash_field(hasher, b"tool", Some(tool));
        match tools.get(tool) {
            Some(ToolPresence::Installed) => {}
            Some(ToolPresence::Missing) => {
                return Err(format!("this step requires '{tool}', which is not installed, so earlier results can't be compared"));
            }
            None => {
                return Err(format!("this step requires '{tool}', but bivvy did not look for it, so earlier results can't be compared"));
            }
        }
    }
    Ok(())
}

fn configured_variable_names(key: &KeyComputeInputs<'_>) -> Vec<String> {
    build_step_env_lenient(
        key.step,
        key.project_root,
        key.step_base_env,
        &HashMap::new(),
    )
    .into_keys()
    .collect()
}

fn step_interpolation(
    key: &KeyComputeInputs<'_>,
    step_env: &HashMap<String, String>,
) -> InterpolationContext {
    key.interpolation
        .with_step_inputs(&key.step.inputs)
        .with_env(step_env.clone())
}

fn resolve_all(texts: &[String], context: &InterpolationContext) -> Result<Vec<String>, String> {
    texts
        .iter()
        .map(|text| resolve_text(text, context))
        .collect()
}

fn resolve_text(text: &str, context: &InterpolationContext) -> Result<String, String> {
    let unresolved = parse_interpolation(text)
        .into_iter()
        .find_map(|segment| match segment {
            Segment::Variable(name) if context.resolve(&name).is_none() => Some(name),
            _ => None,
        });
    match unresolved {
        Some(name) => Err(format!(
            "the step's command or hooks use '${{{name}}}', which has no value"
        )),
        None => Ok(interpolate_if_needed(text, context)),
    }
}

fn yes_or_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

#[cfg(test)]
mod tests;
