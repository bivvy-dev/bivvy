//! The order in which a sequential run visits its steps.

use std::collections::VecDeque;

/// The steps a sequential run still has to visit.
pub(super) struct StepQueue<'p> {
    planned: &'p [String],
    waiting: VecDeque<usize>,
}

impl<'p> StepQueue<'p> {
    /// Start with every step in `planned`, in that order.
    pub(super) fn new(planned: &'p [String]) -> Self {
        Self {
            planned,
            waiting: (0..planned.len()).collect(),
        }
    }

    /// Return the next step and its place in the plan.
    pub(super) fn next(&mut self) -> Option<(usize, &'p String)> {
        let index = self.waiting.pop_front()?;
        Some((index, &self.planned[index]))
    }

    /// Visit the steps called `first`, and then the step at `index` again.
    pub(super) fn run_first(&mut self, first: &[String], index: usize) {
        let is_first = |position: &usize| first.contains(&self.planned[*position]);
        self.waiting.retain(|position| !is_first(position));
        self.waiting.push_front(index);
        for position in (0..self.planned.len()).rev().filter(is_first) {
            self.waiting.push_front(position);
        }
    }

    /// Return how many steps were visited and are not waiting again.
    pub(super) fn visited(&self) -> usize {
        self.planned.len() - self.waiting.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rest(queue: &mut StepQueue<'_>) -> Vec<String> {
        std::iter::from_fn(|| queue.next())
            .map(|(_, name)| name.clone())
            .collect()
    }

    #[test]
    fn requested_steps_come_first_in_plan_order_and_only_once() {
        let planned = ["format", "lint", "test", "audit"].map(str::to_string);
        let mut queue = StepQueue::new(&planned);
        for _ in 0..3 {
            queue.next();
        }
        assert_eq!(queue.visited(), 3);

        queue.run_first(&["lint".to_string(), "format".to_string()], 2);
        assert_eq!(queue.visited(), 0);
        assert_eq!(queue.next().map(|(index, _)| index), Some(0));
        assert_eq!(queue.next().map(|(index, _)| index), Some(1));

        queue.run_first(&["format".to_string()], 1);
        assert_eq!(rest(&mut queue), ["format", "lint", "test", "audit"]);
    }
}
