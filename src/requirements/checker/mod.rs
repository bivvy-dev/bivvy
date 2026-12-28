//! Gap checker for requirement evaluation.
//!
//! The `GapChecker` evaluates whether system-level requirements are met,
//! caching results within a run to avoid redundant command executions.

mod deps;
mod evaluator;
mod lookup;
mod network;

use crate::requirements::probe::EnvironmentProbe;
use crate::requirements::registry::RequirementRegistry;
use crate::requirements::status::{GapResult, RequirementStatus};
use crate::steps::resolved::ResolvedStep;
use deps::DependencyResolver;
use evaluator::RequirementEvaluator;
use lookup::Answer;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// Checks whether requirements are satisfied on the system.
///
/// Caches results per-run so the same requirement checked multiple times
/// only executes commands once.
pub struct GapChecker<'a> {
    evaluator: RequirementEvaluator<'a>,
    cache: HashMap<String, RequirementStatus>,
    command_checks_run: usize,
    lookup_time_limit: Duration,
    /// What commands answered since something may last have been installed or activated.
    answers: Mutex<HashMap<String, Answer>>,
}

impl<'a> GapChecker<'a> {
    /// Create a new gap checker.
    pub fn new(
        registry: &'a RequirementRegistry,
        probe: &'a EnvironmentProbe,
        project_root: &Path,
    ) -> Self {
        Self {
            evaluator: RequirementEvaluator {
                registry,
                probe: Cow::Borrowed(probe),
                project_root: project_root.to_path_buf(),
                activated: Vec::new(),
                search_path: None,
            },
            cache: HashMap::new(),
            command_checks_run: 0,
            lookup_time_limit: lookup::TIME_LIMIT,
            answers: Mutex::default(),
        }
    }

    /// Set the PATH the steps get. Without it, they get Bivvy's own.
    pub fn with_search_path(mut self, search_path: Option<&str>) -> Self {
        self.evaluator.search_path = search_path.map(str::to_string);
        self
    }

    /// Check all requirements for a step, returning only non-satisfied gaps.
    ///
    /// `provided_requirements` is authoritative — if the environment says
    /// a requirement is provided, skip the check regardless of what the
    /// step's requires list says. Until environments exist, callers pass `None`.
    pub fn check_step(
        &mut self,
        step: &ResolvedStep,
        provided: Option<&HashSet<String>>,
    ) -> Vec<GapResult> {
        let mut gaps = Vec::new();
        for req_name in &step.requires {
            if let Some(provided_set) = provided {
                if provided_set.contains(req_name) {
                    continue;
                }
            }

            let status = self.check_one(req_name);
            if !status.is_satisfied() {
                gaps.push(GapResult {
                    requirement: req_name.clone(),
                    status,
                });
            }
        }
        gaps
    }

    /// Check a single requirement, using cache when available.
    pub fn check_one(&mut self, requirement: &str) -> RequirementStatus {
        if let Some(cached) = self.cache.get(requirement) {
            return cached.clone();
        }

        let status = self.evaluator.evaluate(requirement);
        if self.evaluator.runs_commands(requirement) {
            self.command_checks_run += 1;
        }
        self.cache.insert(requirement.to_string(), status.clone());
        status
    }

    /// Return how often a requirement was checked by running a command.
    pub fn command_checks_run(&self) -> usize {
        self.command_checks_run
    }

    /// Invalidate a cached result for a specific requirement.
    pub fn invalidate(&mut self, requirement: &str) {
        self.cache.remove(requirement);
    }

    /// Treat the tools in `folder` as active from now on, and check `requirement` again
    /// when it is needed.
    pub fn activate(&mut self, requirement: &str, folder: &Path) {
        let activated = &mut self.evaluator.activated;
        if activated.iter().any(|known| known == folder) {
            self.forget_given_answers();
        } else {
            activated.push(folder.to_path_buf());
            self.forget_all_answers();
        }
        self.invalidate(requirement);
    }

    /// Return the folders whose tools were activated, in the order they were added.
    pub fn activated_folders(&self) -> &[PathBuf] {
        &self.evaluator.activated
    }

    /// Look for version managers and program folders again, because an install may have
    /// added some. Commands that did not answer before are asked again too.
    pub fn look_again(&mut self) {
        self.evaluator.probe.to_mut().refresh();
        self.forget_all_answers();
    }

    fn answers_mut(&mut self) -> &mut HashMap<String, Answer> {
        self.answers
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn forget_all_answers(&mut self) {
        self.answers_mut().clear();
    }

    fn forget_given_answers(&mut self) {
        self.answers_mut()
            .retain(|_, answer| *answer == Answer::None);
    }

    /// Look again for the tools that were not usable, because a step may have installed
    /// them. Commands that did not answer before are not asked again.
    pub fn forget_unusable_tools(&mut self) {
        self.evaluator.probe.to_mut().refresh();
        self.forget_given_answers();
        self.cache.retain(|_, status| status.can_proceed());
    }

    /// Return the folders with programs that are known but may not be on the PATH.
    pub fn known_folders(&self) -> &[PathBuf] {
        self.evaluator.probe.augmented_path()
    }

    /// Return whether the steps already use `program` when they run a program of its name.
    pub fn is_in_use(&self, program: &Path) -> bool {
        self.evaluator.is_in_use(program)
    }

    /// Return whether a program is on the PATH or in a known folder.
    pub fn knows_program(&self, name: &str) -> bool {
        self.evaluator.knows_program(name)
    }

    /// Run a command in the project and return what it printed, or `None` if it failed
    /// or took too long. The answer is remembered until a step has run or something is
    /// installed or activated, and only until the latter if there was none.
    pub fn query(&self, command: &str) -> Option<String> {
        let mut answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        let answer = answers
            .entry(command.to_string())
            .or_insert_with(|| self.evaluator.query(command, self.lookup_time_limit));
        match answer {
            Answer::Printed(printed) => Some(printed.clone()),
            Answer::Failed | Answer::None => None,
        }
    }

    /// Return the folder of the project.
    pub fn project_root(&self) -> &Path {
        &self.evaluator.project_root
    }

    /// Return the known requirements.
    pub fn registry(&self) -> &'a RequirementRegistry {
        self.evaluator.registry
    }

    /// Invalidate all cached results.
    pub fn invalidate_all(&mut self) {
        self.cache.clear();
    }

    /// Resolve the install dependency chain for a requirement.
    ///
    /// Returns the ordered list of requirements that need to be installed,
    /// with dependencies before dependents. Max depth 5, detects circular deps.
    pub fn resolve_install_deps(&self, requirement: &str) -> Result<Vec<String>, String> {
        DependencyResolver {
            registry: self.evaluator.registry,
            probe: &self.evaluator.probe,
            project_root: &self.evaluator.project_root,
        }
        .resolve(requirement)
    }

    /// Check whether the network is reachable.
    ///
    /// Attempts a TCP connection to a well-known host with a 2-second timeout.
    /// Returns `true` if the connection succeeds, `false` otherwise.
    pub fn check_network(&self) -> bool {
        network::check_network()
    }

    /// Limit how long version managers may take to answer in a test.
    #[cfg(test)]
    pub(crate) fn limit_lookups(&mut self, limit: Duration) {
        self.lookup_time_limit = limit;
    }

    /// Pre-populate the cache with a known status for testing.
    #[cfg(test)]
    pub(crate) fn seed_cache(&mut self, requirement: &str, status: RequirementStatus) {
        self.cache.insert(requirement.to_string(), status);
    }

    /// Check whether a requirement is present in the cache.
    #[cfg(test)]
    pub(crate) fn cache_contains(&self, requirement: &str) -> bool {
        self.cache.contains_key(requirement)
    }

    /// Return the number of cached entries.
    #[cfg(test)]
    pub(crate) fn cache_len(&self) -> usize {
        self.cache.len()
    }

    /// Check whether the cache is empty.
    #[cfg(test)]
    pub(crate) fn cache_is_empty(&self) -> bool {
        self.cache.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ExecutionConfig, StepConfig};
    use crate::requirements::registry::RequirementRegistry;
    use tempfile::TempDir;

    fn make_probe() -> EnvironmentProbe {
        EnvironmentProbe::run_with_env(|_| Err(std::env::VarError::NotPresent))
    }

    fn make_resolved_step(requires: Vec<String>) -> ResolvedStep {
        let config = StepConfig {
            execution: ExecutionConfig {
                command: Some("echo test".to_string()),
                ..Default::default()
            },
            requires,
            ..Default::default()
        };
        ResolvedStep::from_config("test", &config, None)
    }

    #[test]
    fn unknown_requirement_returns_unknown() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = GapChecker::new(&registry, &probe, temp.path());

        let status = checker.check_one("nonexistent-tool-xyz");
        assert!(matches!(status, RequirementStatus::Unknown));
    }

    #[test]
    fn answers_are_remembered_until_something_is_installed_or_activated() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = GapChecker::new(&registry, &probe, temp.path());
        let ask = "echo asked >> asked.txt; exit 1";
        let times_asked = || {
            let asked = std::fs::read_to_string(temp.path().join("asked.txt")).unwrap();
            asked.lines().count()
        };

        assert_eq!(checker.query(ask), None);
        assert_eq!(checker.query(ask), None);
        assert_eq!(times_asked(), 1);

        checker.activate("ruby", temp.path());
        assert_eq!(checker.query(ask), None);
        assert_eq!(times_asked(), 2);

        checker.look_again();
        assert_eq!(checker.query(ask), None);
        assert_eq!(times_asked(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn command_that_does_not_answer_is_asked_again_only_after_an_install_or_activation() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = GapChecker::new(&registry, &probe, temp.path());
        checker.limit_lookups(Duration::from_secs(2));
        let ask = "echo asked >> asked.txt; sleep 600";

        let times_asked = || {
            let asked = std::fs::read_to_string(temp.path().join("asked.txt")).unwrap();
            asked.lines().count()
        };

        assert_eq!(checker.query(ask), None);
        checker.forget_unusable_tools();
        assert_eq!(checker.query(ask), None);
        assert_eq!(times_asked(), 1);

        checker.look_again();
        assert_eq!(checker.query(ask), None);
        assert_eq!(times_asked(), 2);

        for _ in 0..2 {
            checker.activate("ruby", temp.path());
            assert_eq!(checker.query(ask), None);
            assert_eq!(times_asked(), 3);
        }
    }

    #[test]
    fn gap_checker_caches_results() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = GapChecker::new(&registry, &probe, temp.path());

        let status1 = checker.check_one("nonexistent-tool-xyz");
        assert!(matches!(status1, RequirementStatus::Unknown));

        let status2 = checker.check_one("nonexistent-tool-xyz");
        assert!(matches!(status2, RequirementStatus::Unknown));

        assert!(checker.cache_contains("nonexistent-tool-xyz"));
    }

    #[test]
    fn only_requirements_checked_by_a_command_are_counted() {
        let config = |check: &str| {
            let yaml = format!("check: {check}");
            serde_yaml::from_str::<crate::config::schema::CustomRequirement>(&yaml).unwrap()
        };
        let custom = HashMap::from([
            (
                "by-command".to_string(),
                config("{type: command_succeeds, command: git --version}"),
            ),
            (
                "by-file".to_string(),
                config("{type: file_exists, path: Cargo.toml}"),
            ),
        ]);
        let registry = RequirementRegistry::new().with_custom(&custom);
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = GapChecker::new(&registry, &probe, temp.path());

        checker.check_one("by-file");
        assert_eq!(checker.command_checks_run(), 0);
        checker.check_one("by-command");
        checker.check_one("by-command");
        assert_eq!(checker.command_checks_run(), 1);
        checker.invalidate_all();
        checker.check_one("by-command");
        assert_eq!(checker.command_checks_run(), 2);
    }

    #[test]
    fn gap_checker_invalidate_clears_cache() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = GapChecker::new(&registry, &probe, temp.path());

        checker.check_one("nonexistent-tool-xyz");
        assert!(checker.cache_contains("nonexistent-tool-xyz"));

        checker.invalidate("nonexistent-tool-xyz");
        assert!(!checker.cache_contains("nonexistent-tool-xyz"));
    }

    #[test]
    fn gap_checker_invalidate_all_clears_all() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = GapChecker::new(&registry, &probe, temp.path());

        checker.check_one("nonexistent-tool-xyz");
        checker.check_one("another-fake-tool");
        assert_eq!(checker.cache_len(), 2);

        checker.invalidate_all();
        assert!(checker.cache_is_empty());
    }

    #[test]
    fn check_step_with_provided_skips_requirements() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = GapChecker::new(&registry, &probe, temp.path());

        let step = make_resolved_step(vec!["ruby".to_string(), "postgres-server".to_string()]);

        let mut provided = HashSet::new();
        provided.insert("postgres-server".to_string());

        let gaps = checker.check_step(&step, Some(&provided));

        assert!(!gaps.iter().any(|g| g.requirement == "postgres-server"));
    }

    #[test]
    fn check_step_with_none_provided_checks_all() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = GapChecker::new(&registry, &probe, temp.path());

        let step = make_resolved_step(vec!["nonexistent-tool-xyz".to_string()]);

        let gaps = checker.check_step(&step, None);

        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].requirement, "nonexistent-tool-xyz");
        assert!(matches!(gaps[0].status, RequirementStatus::Unknown));
    }

    #[test]
    fn check_step_filters_out_satisfied() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = GapChecker::new(&registry, &probe, temp.path());

        checker.seed_cache("fake-tool", RequirementStatus::Satisfied);

        let step = make_resolved_step(vec!["fake-tool".to_string()]);
        let gaps = checker.check_step(&step, None);

        assert!(gaps.is_empty());
    }

    #[test]
    fn check_step_empty_requires_returns_no_gaps() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = GapChecker::new(&registry, &probe, temp.path());

        let step = make_resolved_step(vec![]);
        let gaps = checker.check_step(&step, None);

        assert!(gaps.is_empty());
    }

    #[test]
    fn provided_and_override_compose() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = GapChecker::new(&registry, &probe, temp.path());

        let step = make_resolved_step(vec!["ruby".to_string(), "postgres-server".to_string()]);

        let mut provided = HashSet::new();
        provided.insert("postgres-server".to_string());

        let gaps = checker.check_step(&step, Some(&provided));

        assert!(
            !gaps.iter().any(|g| g.requirement == "postgres-server"),
            "provided requirement should be skipped"
        );
    }

    #[test]
    fn provided_wins_over_step_requires() {
        let registry = RequirementRegistry::new();
        let probe = make_probe();
        let temp = TempDir::new().unwrap();
        let mut checker = GapChecker::new(&registry, &probe, temp.path());

        let step = make_resolved_step(vec!["nonexistent-tool-xyz".to_string()]);

        let mut provided = HashSet::new();
        provided.insert("nonexistent-tool-xyz".to_string());

        let gaps = checker.check_step(&step, Some(&provided));

        assert!(gaps.is_empty(), "provided requirement should suppress gap");
    }
}
