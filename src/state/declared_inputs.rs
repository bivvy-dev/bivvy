//! Inputs a single step declares for its own tree-keyed result key.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use crate::config::interpolation::{interpolate_if_needed, InterpolationContext};
use crate::config::StepResultKeyConfig;
use crate::steps::executor::build_step_env_lenient;
use crate::steps::ResolvedStep;

use super::tree_results::{hash_bytes, hash_field, hash_len, key_command_output, StepScopeData};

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

#[derive(Clone)]
struct DeclaredCommand {
    configured: String,
    interpolated: String,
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
                .map(|command| DeclaredCommand {
                    configured: command.clone(),
                    interpolated: interpolate_if_needed(command, &step_interpolation),
                })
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

    /// Hash the current value of every declared input, running each declared
    /// command in `project_root` with the step's environment.
    ///
    /// Returns `None` if a command cannot run or exits non-zero.
    pub fn fingerprint(&self, project_root: &Path) -> Option<String> {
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
        hash_len(&mut hasher, b"commands", self.commands.len());
        for command in &self.commands {
            let output = key_command_output(
                &command.interpolated,
                &command.configured,
                project_root,
                &step_env,
            )?;
            hash_field(&mut hasher, b"command", Some(&command.interpolated));
            hash_bytes(&mut hasher, b"output", &output);
        }
        Some(hex::encode(hasher.finalize()))
    }
}

fn hash_env_values(hasher: &mut Sha256, names: &[String], step_env: &HashMap<String, String>) {
    let mut sorted_names: Vec<&str> = names.iter().map(String::as_str).collect();
    sorted_names.sort_unstable();
    sorted_names.dedup();

    hash_len(hasher, b"names", sorted_names.len());
    for name in sorted_names {
        hash_field(hasher, b"name", Some(name));
        hash_field(hasher, b"value", step_env.get(name).map(String::as_str));
    }
}

/// Keep only the `max_scopes` most recently used declared-input scopes that
/// differ from `touched_scope_id` in nothing but their declared inputs.
pub(super) fn prune_declared_input_scopes(
    scopes: &mut HashMap<String, StepScopeData>,
    touched_scope_id: &str,
    max_scopes: usize,
) {
    let Some(touched) = scopes.get(touched_scope_id) else {
        return;
    };
    if touched.key.declared_inputs_hash.is_none() {
        return;
    }
    let shared_key = touched.key.without_declared_inputs();

    let mut siblings: Vec<(String, Option<DateTime<Utc>>)> = scopes
        .iter()
        .filter(|(_, scope)| {
            scope.key.declared_inputs_hash.is_some()
                && scope.key.without_declared_inputs() == shared_key
        })
        .map(|(id, scope)| (id.clone(), last_recorded_at(scope)))
        .collect();
    siblings.sort_by_key(|(id, recorded_at)| Reverse((*recorded_at, id.clone())));

    for (id, _) in siblings.into_iter().skip(max_scopes) {
        scopes.remove(&id);
    }
}

fn last_recorded_at(scope: &StepScopeData) -> Option<DateTime<Utc>> {
    scope.trees.values().map(|entry| entry.recorded_at).max()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::StepConfig;
    use crate::state::tree_results::{StepResultKey, TreeResultStore};
    use std::fs;
    use std::time::Duration;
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

    #[test]
    fn saving_keeps_only_the_most_recent_declared_input_scopes_per_step() {
        let temp = TempDir::new().unwrap();
        let mut store = TreeResultStore::load(temp.path().join("results.json"));
        let key_for = |step: &str, declared: Option<&str>| StepResultKey {
            step: step.to_string(),
            platform: None,
            settings_hash: None,
            environment: None,
            workflow: None,
            declared_inputs_hash: declared.map(str::to_string),
        };
        let mut record = |key: &StepResultKey| {
            store.record_pass(key, "tree".to_string(), Duration::ZERO, Some(0), None);
            store.save(2).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        };

        record(&key_for("review", None));
        record(&key_for("audit", Some("oldest")));
        for declared in ["oldest", "middle", "newest"] {
            record(&key_for("review", Some(declared)));
        }

        let is_recorded = |key: StepResultKey| store.tree_entry(&key, "tree").is_some();
        assert!(!is_recorded(key_for("review", Some("oldest"))));
        assert!(is_recorded(key_for("review", Some("middle"))));
        assert!(is_recorded(key_for("review", Some("newest"))));
        assert!(is_recorded(key_for("review", None)));
        assert!(is_recorded(key_for("audit", Some("oldest"))));
    }
}
