//! Dependency-aware ready-queue scheduler for parallel workflow execution.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use crate::config::schema::StepOverride;
use crate::steps::ResolvedStep;

use super::decision::effective_requires_passed;

/// Tracks step readiness and dependency completion during a parallel workflow run.
///
/// Steps become ready as soon as every dependency included in the active execution
/// plan has finished. Ready steps are popped in ascending plan index order so
/// scheduling preserves workflow declaration order deterministically.
pub(super) struct ParallelScheduler {
    remaining_deps: Vec<usize>,
    dependents: Vec<Vec<usize>>,
    ready: BinaryHeap<Reverse<usize>>,
    deferred: Vec<usize>,
    waiting_for_rerun: HashMap<usize, Vec<usize>>,
    done: Vec<bool>,
    done_count: usize,
    total: usize,
}

impl ParallelScheduler {
    /// Create a scheduler for the ordered steps in an execution plan.
    ///
    /// Dependencies not present in `steps_to_run` (for example, filtered out by
    /// `--only` or `--skip --skip-behavior skip_only`) do not block execution.
    #[cfg(test)]
    pub(super) fn new(steps_to_run: &[String], steps: &HashMap<String, ResolvedStep>) -> Self {
        Self::with_overrides(steps_to_run, steps, &HashMap::new())
    }

    /// Create a scheduler honoring both `depends_on` and workflow-overridden `requires_passed`
    /// edges for steps present in `steps_to_run`.
    pub(super) fn with_overrides(
        steps_to_run: &[String],
        steps: &HashMap<String, ResolvedStep>,
        step_overrides: &HashMap<String, StepOverride>,
    ) -> Self {
        let total = steps_to_run.len();
        let index_by_name: HashMap<&str, usize> = steps_to_run
            .iter()
            .enumerate()
            .map(|(idx, name)| (name.as_str(), idx))
            .collect();

        let mut remaining_deps = vec![0usize; total];
        let mut dependents = vec![Vec::new(); total];

        for (idx, step_name) in steps_to_run.iter().enumerate() {
            if let Some(step) = steps.get(step_name) {
                let mut seen_deps: HashSet<usize> = HashSet::new();
                let rp = effective_requires_passed(step, step_name, step_overrides);
                for dep in step.depends_on.iter().chain(&rp) {
                    if let Some(&dep_idx) = index_by_name.get(dep.as_str()) {
                        if dep_idx != idx && seen_deps.insert(dep_idx) {
                            remaining_deps[idx] += 1;
                            dependents[dep_idx].push(idx);
                        }
                    }
                }
            }
        }

        let mut ready = BinaryHeap::new();
        for (idx, &count) in remaining_deps.iter().enumerate() {
            if count == 0 {
                ready.push(Reverse(idx));
            }
        }

        Self {
            remaining_deps,
            dependents,
            ready,
            deferred: Vec::new(),
            waiting_for_rerun: HashMap::new(),
            done: vec![false; total],
            done_count: 0,
            total,
        }
    }

    /// Pop the next ready step index in plan order.
    pub(super) fn pop_ready(&mut self) -> Option<usize> {
        self.ready.pop().map(|Reverse(idx)| idx)
    }

    /// Push a step index back into the ready heap.
    pub(super) fn push_ready(&mut self, idx: usize) {
        self.ready.push(Reverse(idx));
    }

    /// Return whether at least one step index is currently ready to launch.
    pub(super) fn has_ready(&self) -> bool {
        !self.ready.is_empty()
    }

    /// Defer a ready step index to be retried after an in-flight step completes.
    pub(super) fn defer(&mut self, idx: usize) {
        self.deferred.push(idx);
    }

    /// Move all deferred step indices back into the ready heap.
    pub(super) fn requeue_deferred(&mut self) {
        for idx in self.deferred.drain(..) {
            self.ready.push(Reverse(idx));
        }
    }

    /// Mark a step complete and enqueue any dependents whose dependencies are now satisfied.
    pub(super) fn mark_done(&mut self, idx: usize) {
        self.done_count += 1;
        self.done[idx] = true;
        let released = self
            .waiting_for_rerun
            .remove(&idx)
            .unwrap_or_else(|| self.dependents[idx].clone());
        for dep_idx in released {
            self.remaining_deps[dep_idx] -= 1;
            if self.remaining_deps[dep_idx] == 0 {
                self.ready.push(Reverse(dep_idx));
            }
        }
    }

    /// Hold back the step at `idx`, which was just popped, until the steps at `first`
    /// have finished. Those that already finished become ready to run once more.
    pub(super) fn run_first(&mut self, first: &[usize], idx: usize) {
        for &required in first {
            if self.done[required] {
                self.done[required] = false;
                self.done_count -= 1;
                self.waiting_for_rerun.insert(required, Vec::new());
                self.ready.push(Reverse(required));
            }
            if let Some(waiting) = self.waiting_for_rerun.get_mut(&required) {
                waiting.push(idx);
                self.remaining_deps[idx] += 1;
            }
        }
        if self.remaining_deps[idx] == 0 {
            self.ready.push(Reverse(idx));
        }
    }

    /// Return whether every step in the plan has finished.
    pub(super) fn is_complete(&self) -> bool {
        self.done_count >= self.total
    }

    /// Number of steps marked done so far.
    pub(super) fn done_count(&self) -> usize {
        self.done_count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steps::{
        ResolvedBehavior, ResolvedEnvironmentVars, ResolvedExecution, ResolvedHooks,
        ResolvedOutput, ResolvedScoping,
    };

    fn make_step(name: &str, depends_on: Vec<&str>) -> ResolvedStep {
        ResolvedStep {
            name: name.to_string(),
            title: name.to_string(),
            description: None,
            depends_on: depends_on.into_iter().map(str::to_string).collect(),
            requires: vec![],
            inputs: HashMap::new(),
            satisfied_when: vec![],
            execution: ResolvedExecution::default(),
            env_vars: ResolvedEnvironmentVars::default(),
            behavior: ResolvedBehavior::default(),
            hooks: ResolvedHooks::default(),
            output: ResolvedOutput::default(),
            scoping: ResolvedScoping::default(),
        }
    }

    #[test]
    fn scheduler_empty_plan_is_complete() {
        let sched = ParallelScheduler::new(&[], &HashMap::new());
        assert!(sched.is_complete());
        assert_eq!(sched.done_count(), 0);
    }

    #[test]
    fn scheduler_independent_steps_ready_in_plan_order() {
        let plan = vec!["c".to_string(), "a".to_string(), "b".to_string()];
        let mut steps = HashMap::new();
        steps.insert("a".to_string(), make_step("a", vec![]));
        steps.insert("b".to_string(), make_step("b", vec![]));
        steps.insert("c".to_string(), make_step("c", vec![]));

        let mut sched = ParallelScheduler::new(&plan, &steps);
        assert_eq!(sched.pop_ready(), Some(0));
        assert_eq!(sched.pop_ready(), Some(1));
        assert_eq!(sched.pop_ready(), Some(2));
        assert_eq!(sched.pop_ready(), None);
        assert!(!sched.is_complete());

        sched.mark_done(1);
        sched.mark_done(0);
        sched.mark_done(2);
        assert!(sched.is_complete());
        assert_eq!(sched.done_count(), 3);
    }

    #[test]
    fn scheduler_diamond_unlocks_join_only_after_all_parents() {
        let plan = vec![
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
            "d".to_string(),
        ];
        let mut steps = HashMap::new();
        steps.insert("a".to_string(), make_step("a", vec![]));
        steps.insert("b".to_string(), make_step("b", vec!["a"]));
        steps.insert("c".to_string(), make_step("c", vec!["a"]));
        steps.insert("d".to_string(), make_step("d", vec!["b", "c"]));

        let mut sched = ParallelScheduler::new(&plan, &steps);
        assert_eq!(sched.pop_ready(), Some(0));
        assert_eq!(sched.pop_ready(), None);

        sched.mark_done(0);
        assert_eq!(sched.pop_ready(), Some(1));
        assert_eq!(sched.pop_ready(), Some(2));
        assert_eq!(sched.pop_ready(), None);

        sched.mark_done(1);
        assert_eq!(sched.pop_ready(), None);

        sched.mark_done(2);
        assert_eq!(sched.pop_ready(), Some(3));
        sched.mark_done(3);
        assert!(sched.is_complete());
    }

    #[test]
    fn scheduler_ignores_dependencies_outside_plan_and_deduplicates() {
        let plan = vec!["b".to_string(), "c".to_string()];
        let mut steps = HashMap::new();
        steps.insert("a".to_string(), make_step("a", vec![]));
        steps.insert("b".to_string(), make_step("b", vec!["a"]));
        steps.insert("c".to_string(), make_step("c", vec!["b", "b"]));

        let mut sched = ParallelScheduler::new(&plan, &steps);
        assert_eq!(sched.pop_ready(), Some(0));
        assert_eq!(sched.pop_ready(), None);

        sched.mark_done(0);
        assert_eq!(sched.pop_ready(), Some(1));
        sched.mark_done(1);
        assert!(sched.is_complete());
    }

    #[test]
    fn scheduler_reruns_a_finished_step_once_for_everything_that_waits_for_it() {
        let plan = ["lint", "slow", "test", "audit"].map(str::to_string);
        let steps = HashMap::from([
            ("lint".to_string(), make_step("lint", vec![])),
            ("slow".to_string(), make_step("slow", vec![])),
            ("test".to_string(), make_step("test", vec!["lint"])),
            (
                "audit".to_string(),
                make_step("audit", vec!["lint", "slow"]),
            ),
        ]);
        let mut sched = ParallelScheduler::new(&plan, &steps);
        assert_eq!(sched.pop_ready(), Some(0));
        assert_eq!(sched.pop_ready(), Some(1));
        sched.mark_done(0);
        assert_eq!(sched.pop_ready(), Some(2));

        sched.run_first(&[0], 2);
        assert_eq!(sched.pop_ready(), Some(0));
        assert_eq!(sched.pop_ready(), None);
        sched.mark_done(1);
        assert_eq!(sched.pop_ready(), Some(3));
        sched.run_first(&[0], 3);
        assert_eq!(sched.pop_ready(), None);

        sched.mark_done(0);
        assert_eq!(sched.pop_ready(), Some(2));
        assert_eq!(sched.pop_ready(), Some(3));
        sched.mark_done(2);
        sched.mark_done(3);
        assert!(sched.is_complete());
        assert_eq!(sched.done_count(), 4);
    }

    #[test]
    fn scheduler_defer_and_requeue_restores_plan_order() {
        let plan = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let mut steps = HashMap::new();
        steps.insert("a".to_string(), make_step("a", vec![]));
        steps.insert("b".to_string(), make_step("b", vec![]));
        steps.insert("c".to_string(), make_step("c", vec![]));

        let mut sched = ParallelScheduler::new(&plan, &steps);
        assert_eq!(sched.pop_ready(), Some(0));
        sched.defer(0);
        assert_eq!(sched.pop_ready(), Some(1));
        sched.defer(1);
        assert_eq!(sched.pop_ready(), Some(2));

        sched.requeue_deferred();
        assert_eq!(sched.pop_ready(), Some(0));
        assert_eq!(sched.pop_ready(), Some(1));
        assert_eq!(sched.pop_ready(), None);
    }
}
