//! Contextual hint generation for Bivvy commands.
//!
//! Provides smart hint text that suggests the logical next action
//! based on the current state of the project and command results.

/// Generate a hint after a successful run.
pub fn after_successful_run() -> &'static str {
    "Run `bivvy status` to verify setup health."
}

/// Generate a hint after a failed run, scoping to a named workflow when non-default.
pub fn after_failed_run_for_workflow(workflow: Option<&str>, failed_steps: &[String]) -> String {
    let wf_flag = format_workflow_flag(workflow);
    if failed_steps.is_empty() {
        return format!("Run `bivvy run{wf_flag}` to retry.");
    }
    format!(
        "Fix and re-run: `bivvy run{wf_flag} --only={}`",
        failed_steps.join(",")
    )
}

/// Generate a hint after a failed direct `--step` run.
pub fn after_failed_run_for_steps(failed_steps: &[String]) -> String {
    if failed_steps.is_empty() {
        return "Run `bivvy run` to retry.".to_string();
    }
    format!(
        "Fix and re-run: `bivvy run --step {}`",
        failed_steps.join(",")
    )
}

/// Generate a hint when all steps in a workflow are pending (never run).
pub fn all_steps_pending_for_workflow(workflow: Option<&str>) -> String {
    let wf_flag = format_workflow_flag(workflow);
    format!("Run `bivvy run{wf_flag}` to start setup.")
}

/// Generate a hint when some steps in a workflow are pending.
pub fn some_steps_pending_for_workflow(workflow: Option<&str>, pending: &[String]) -> String {
    let wf_flag = format_workflow_flag(workflow);
    format!(
        "Run `bivvy run{wf_flag} --only={}` to run remaining steps.",
        pending.join(",")
    )
}

fn format_workflow_flag(workflow: Option<&str>) -> String {
    match workflow {
        Some(name) => format!(" -w {name}"),
        None => String::new(),
    }
}

/// Generate a hint after init when the user declines to run.
pub fn after_init() -> &'static str {
    "Run `bivvy run` when you're ready, or `bivvy templates` to see all available templates."
}

/// Generate a hint after adding a template step.
pub fn after_add(step_name: &str) -> String {
    format!(
        "Run `bivvy run --only={}` to run it, or `bivvy list` to see all steps.",
        step_name
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn after_successful_run_hint() {
        let hint = after_successful_run();
        assert!(hint.contains("bivvy status"));
    }

    #[test]
    fn after_failed_run_with_steps() {
        let hint =
            after_failed_run_for_workflow(None, &["build".to_string(), "deploy".to_string()]);
        assert_eq!(hint, "Fix and re-run: `bivvy run --only=build,deploy`");
    }

    #[test]
    fn after_failed_run_no_steps() {
        let hint = after_failed_run_for_workflow(None, &[]);
        assert_eq!(hint, "Run `bivvy run` to retry.");
    }

    #[test]
    fn all_pending_hint() {
        let hint = all_steps_pending_for_workflow(None);
        assert_eq!(hint, "Run `bivvy run` to start setup.");
    }

    #[test]
    fn some_pending_hint() {
        let hint = some_steps_pending_for_workflow(None, &["setup_db".to_string()]);
        assert_eq!(
            hint,
            "Run `bivvy run --only=setup_db` to run remaining steps."
        );
    }

    #[test]
    fn after_init_hint() {
        let hint = after_init();
        assert!(hint.contains("bivvy run"));
        assert!(hint.contains("bivvy templates"));
    }

    #[test]
    fn after_add_hint() {
        let hint = after_add("bundler");
        assert!(hint.contains("bivvy run --only=bundler"));
        assert!(hint.contains("bivvy list"));
    }

    #[test]
    fn workflow_scoped_hints_include_workflow_flag_when_provided() {
        let failed_steps = vec!["lint-check".to_string(), "build-check".to_string()];
        assert_eq!(
            after_failed_run_for_workflow(Some("commit"), &failed_steps),
            "Fix and re-run: `bivvy run -w commit --only=lint-check,build-check`"
        );
        assert_eq!(
            after_failed_run_for_workflow(None, &failed_steps),
            "Fix and re-run: `bivvy run --only=lint-check,build-check`"
        );
        assert_eq!(
            after_failed_run_for_workflow(Some("commit"), &[]),
            "Run `bivvy run -w commit` to retry."
        );
        assert_eq!(
            all_steps_pending_for_workflow(Some("commit")),
            "Run `bivvy run -w commit` to start setup."
        );
        assert_eq!(
            all_steps_pending_for_workflow(None),
            "Run `bivvy run` to start setup."
        );
        assert_eq!(
            some_steps_pending_for_workflow(Some("commit"), &["doc-tests".to_string()]),
            "Run `bivvy run -w commit --only=doc-tests` to run remaining steps."
        );
    }

    #[test]
    fn after_failed_run_for_steps_formats_step_flag() {
        assert_eq!(after_failed_run_for_steps(&[]), "Run `bivvy run` to retry.");
        assert_eq!(
            after_failed_run_for_steps(&["install_deps".to_string()]),
            "Fix and re-run: `bivvy run --step install_deps`"
        );
        assert_eq!(
            after_failed_run_for_steps(&["install_deps".to_string(), "migrate_db".to_string()]),
            "Fix and re-run: `bivvy run --step install_deps,migrate_db`"
        );
    }
}
