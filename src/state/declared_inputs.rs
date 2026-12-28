//! Inputs a single step declares for its own tree-keyed result key.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::config::interpolation::{interpolate_if_needed, InterpolationContext};
use crate::config::StepResultKeyConfig;
use crate::steps::executor::build_step_env_lenient;
use crate::steps::ResolvedStep;

use super::hashing::{hash_bytes, hash_field, hash_len};
use super::key_inputs::key_command_output;

/// One step's `result_key`, bound to the layers that make up the step's environment.
///
/// The environment is read again for every fingerprint, so a value that changes
/// while the step runs is noticed.
#[derive(Clone)]
pub struct DeclaredKeyInputs {
    env_names: Vec<String>,
    commands: Vec<DeclaredCommand>,
    files: bool,
    step: ResolvedStep,
    step_base_env: HashMap<String, String>,
    process_env: HashMap<String, String>,
}

/// A key command as written in the config and as it runs.
#[derive(Clone)]
pub(super) struct DeclaredCommand {
    configured: String,
    interpolated: String,
}

impl DeclaredCommand {
    pub(super) fn new(configured: &str, interpolation: &InterpolationContext) -> Self {
        Self {
            configured: configured.to_string(),
            interpolated: interpolate_if_needed(configured, interpolation),
        }
    }
}

impl fmt::Debug for DeclaredKeyInputs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeclaredKeyInputs")
            .field("step", &self.step.name)
            .field("env_names", &self.env_names)
            .field("files", &self.files)
            .finish_non_exhaustive()
    }
}

impl DeclaredKeyInputs {
    /// Bind the variables and commands `config` names to the environment of `step`.
    pub fn new(
        config: &StepResultKeyConfig,
        step: &ResolvedStep,
        interpolation: &InterpolationContext,
        step_base_env: &HashMap<String, String>,
        process_env: &HashMap<String, String>,
    ) -> Self {
        let step_interpolation = interpolation.with_step_inputs(&step.inputs);
        Self {
            env_names: config.env.clone(),
            commands: config
                .commands
                .iter()
                .map(|command| DeclaredCommand::new(command, &step_interpolation))
                .collect(),
            files: config.files,
            step: step.clone(),
            step_base_env: step_base_env.clone(),
            process_env: process_env.clone(),
        }
    }

    /// Return whether file changes also decide if the step's result still counts.
    pub fn includes_files(&self) -> bool {
        self.files
    }

    pub(super) fn runs_commands(&self) -> bool {
        !self.commands.is_empty()
    }

    /// Hash the current value of every declared input, running each declared
    /// command in `project_root` with the step's environment.
    ///
    /// Returns `None` if a command cannot run or exits non-zero.
    pub fn fingerprint(&self, project_root: &Path) -> Option<String> {
        self.try_fingerprint(project_root).ok()
    }

    /// Hash the same values as [`Self::fingerprint`], or return why they can't be read.
    /// The reason names a command as it is written in the config.
    pub(super) fn try_fingerprint(&self, project_root: &Path) -> Result<String, String> {
        let step_env = build_step_env_lenient(
            &self.step,
            project_root,
            &self.step_base_env,
            &self.process_env,
        );
        let mut hasher = Sha256::new();
        hash_field(
            &mut hasher,
            b"files",
            Some(if self.files { "true" } else { "false" }),
        );
        hash_env_values(&mut hasher, &self.env_names, &step_env);
        hash_key_commands(&mut hasher, &self.commands, project_root, &step_env)?;
        Ok(hex::encode(hasher.finalize()))
    }
}

pub(super) fn hash_key_commands(
    hasher: &mut Sha256,
    commands: &[DeclaredCommand],
    project_root: &Path,
    step_env: &HashMap<String, String>,
) -> Result<(), String> {
    hash_len(hasher, b"commands", commands.len());
    for command in commands {
        let output = key_command_output(
            &command.interpolated,
            &command.configured,
            project_root,
            step_env,
        )
        .ok_or_else(|| {
            format!(
                "key command '{}' failed; fix the command so earlier results can be compared",
                command.configured
            )
        })?;
        hash_field(hasher, b"command", Some(&command.interpolated));
        hash_bytes(hasher, b"output", &output);
    }
    Ok(())
}

pub(super) fn hash_env_values(
    hasher: &mut Sha256,
    names: &[String],
    step_env: &HashMap<String, String>,
) {
    let mut sorted_names: Vec<&str> = names.iter().map(String::as_str).collect();
    sorted_names.sort_unstable();
    sorted_names.dedup();

    hash_len(hasher, b"names", sorted_names.len());
    for name in sorted_names {
        hash_field(hasher, b"name", Some(name));
        hash_field(hasher, b"value", step_env.get(name).map(String::as_str));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::StepConfig;
    use std::fs;
    use tempfile::TempDir;

    fn review_step(config_yaml: &str) -> ResolvedStep {
        let config: StepConfig = serde_yaml::from_str(config_yaml).unwrap();
        ResolvedStep::from_config("review", &config, None)
    }

    fn fingerprint_of(
        step: &ResolvedStep,
        project_root: &Path,
        process_env: &HashMap<String, String>,
    ) -> Option<String> {
        DeclaredKeyInputs::new(
            step.execution.result_key.as_ref().unwrap(),
            step,
            &InterpolationContext::new(),
            &HashMap::new(),
            process_env,
        )
        .fingerprint(project_root)
    }

    fn env_of(name: &str, value: &str) -> HashMap<String, String> {
        HashMap::from([(name.to_string(), value.to_string())])
    }

    #[test]
    fn fingerprint_tracks_declared_variables_only() {
        let temp = TempDir::new().unwrap();
        let step = review_step("command: git status\nresult_key:\n  env: [COMMIT_MESSAGE]\n");
        let fingerprint = |env: &HashMap<String, String>| fingerprint_of(&step, temp.path(), env);

        let first = fingerprint(&env_of("COMMIT_MESSAGE", "First"));
        assert!(first.is_some());
        assert_eq!(first, fingerprint(&env_of("COMMIT_MESSAGE", "First")));
        assert_ne!(first, fingerprint(&env_of("COMMIT_MESSAGE", "Second")));

        let unset = fingerprint(&HashMap::new());
        assert_eq!(unset, fingerprint(&env_of("UNRELATED", "value")));
        assert_ne!(unset, fingerprint(&env_of("COMMIT_MESSAGE", "")));
    }

    #[test]
    fn debug_output_leaves_out_environment_values() {
        let step = review_step("command: git status\nresult_key:\n  env: [COMMIT_MESSAGE]\n");
        let declared = DeclaredKeyInputs::new(
            step.execution.result_key.as_ref().unwrap(),
            &step,
            &InterpolationContext::new(),
            &HashMap::new(),
            &env_of("COMMIT_MESSAGE", "fake-message-value"),
        );

        let debug_output = format!("{declared:?}");
        assert!(debug_output.contains("COMMIT_MESSAGE"));
        assert!(!debug_output.contains("fake-message-value"));
    }

    #[test]
    fn fingerprint_reads_variables_from_the_steps_env_file() {
        let temp = TempDir::new().unwrap();
        let step = review_step(
            "command: git status\nenv_file: review.env\nresult_key:\n  env: [REVIEW_LEVEL]\n",
        );
        let env_file = temp.path().join("review.env");

        fs::write(&env_file, "REVIEW_LEVEL=basic\n").unwrap();
        let basic = fingerprint_of(&step, temp.path(), &HashMap::new());
        fs::write(&env_file, "REVIEW_LEVEL=strict\n").unwrap();
        let strict = fingerprint_of(&step, temp.path(), &HashMap::new());

        assert_ne!(basic, strict);
    }

    #[test]
    fn fingerprint_tracks_exact_command_output_and_fails_with_the_command() {
        let temp = TempDir::new().unwrap();
        let step = review_step(
            "command: git status\nresult_key:\n  commands: ['git hash-object diff.txt', 'git config --file diff.txt --list']\n",
        );
        let diff_file = temp.path().join("diff.txt");
        let fingerprint = || fingerprint_of(&step, temp.path(), &HashMap::new());

        assert_eq!(fingerprint(), None);
        fs::write(&diff_file, "[review]\nlevel = basic\n").unwrap();
        let first = fingerprint();
        assert!(first.is_some());
        assert_eq!(first, fingerprint());
        fs::write(&diff_file, "[review]\nlevel = strict\n").unwrap();
        assert_ne!(first, fingerprint());
    }
}
