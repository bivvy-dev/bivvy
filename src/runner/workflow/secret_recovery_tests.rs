use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tempfile::TempDir;

use crate::config::interpolation::InterpolationContext;
use crate::config::BivvyConfig;
use crate::logging::{EventBus, EventLogger, RetentionPolicy};
use crate::runner::display::MockWorkflowDisplay;
use crate::runner::{RunChannels, RunContext, RunInputs, RunOptions, WorkflowRunner};
use crate::state::SatisfactionCache;
use crate::steps::ResolvedStep;
use crate::ui::MockUI;

const DATABASE: &str = "orders_dev";

struct Recovery {
    folder: TempDir,
    warnings: Vec<String>,
}

fn write_script(folder: &Path, name: &str, body: &str) {
    let script = folder.join(name);
    fs::write(
        &script,
        format!("#!/bin/sh\ncd '{}'\n{body}", folder.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Run a step that needs a database. Accept the suggested fix, which works only the
/// second time, and then type the same command.
fn recover(password: &str, parallel: bool, diagnostic_funnel: bool) -> Recovery {
    let folder = TempDir::new().unwrap();
    let root = folder.path();
    write_script(
        root,
        "migrate",
        &format!(
            "[ -f ready ] || {{ echo 'FATAL: database \"{DATABASE}\" does not exist' >&2; exit 1; }}\n"
        ),
    );
    write_script(
        root,
        "createdb",
        "[ -f fixes ] && touch ready\necho \"$1\" >> fixes\n",
    );
    let config: BivvyConfig = serde_yaml::from_str(&format!(
        "
settings: {{parallel: {parallel}}}
steps:
  database:
    command: '{}/migrate'
    requires: [postgres-server]
    env: {{DB_PASSWORD: {password}}}
workflows:
  default: {{steps: [database]}}
",
        root.display()
    ))
    .unwrap();
    let steps = config
        .steps
        .iter()
        .map(|(name, step)| (name.clone(), ResolvedStep::from_config(name, step, None)))
        .collect();
    let path = format!("{}:/usr/bin:/bin", root.display());

    let mut ui = MockUI::new();
    ui.set_interactive(true);
    ui.set_default_prompt_response("yes");
    let suggested = if diagnostic_funnel { "fix_0" } else { "fix" };
    ui.queue_prompt_responses("recovery_database", vec![suggested, "custom_fix", "abort"]);
    ui.set_prompt_response("custom_fix_database", &format!("createdb {DATABASE}"));
    let mut event_bus = EventBus::new();
    event_bus.add_consumer(Box::new(
        EventLogger::new(root.join("logs"), "session", RetentionPolicy::default()).unwrap(),
    ));

    let result = WorkflowRunner::new(&config, steps)
        .run_with_ui(
            &RunContext {
                options: &RunOptions {
                    diagnostic_funnel,
                    ..Default::default()
                },
                interpolation: &InterpolationContext::new(),
                project_root: root,
                base_env: &HashMap::new(),
                process_env: &HashMap::from([("PATH".to_string(), path)]),
            },
            RunInputs {
                gap_checker: None,
                state: None,
                satisfaction_cache: &mut SatisfactionCache::empty(root.join("satisfaction.json")),
            },
            RunChannels {
                ui: &mut ui,
                workflow_display: &mut MockWorkflowDisplay::new(),
                event_bus: &mut event_bus,
            },
            false,
            &HashMap::new(),
        )
        .unwrap();
    drop(event_bus);

    let fixes = fs::read_to_string(root.join("fixes")).unwrap_or_default();
    assert_eq!(fixes, format!("{DATABASE}\n{DATABASE}\n"));
    assert!(result.success);
    Recovery {
        warnings: ui.warnings().to_vec(),
        folder,
    }
}

impl Recovery {
    fn log(&self) -> String {
        fs::read_dir(self.folder.path().join("logs"))
            .unwrap()
            .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect()
    }
}

#[test]
fn fix_command_that_contains_a_secret_runs_and_is_masked_where_it_is_shown_or_logged() {
    for (password, masked) in [(DATABASE, "***"), ("o", "***rders_dev")] {
        for (parallel, funnel) in [(false, false), (false, true), (true, false), (true, true)] {
            let case = format!("password={password} parallel={parallel} funnel={funnel}");
            let recovery = recover(password, parallel, funnel);

            let log = recovery.log();
            assert!(!log.contains(DATABASE), "{case}");
            let logged_fix = format!(r#""command":"createdb {masked}""#);
            assert_eq!(log.matches(&logged_fix).count(), 2, "{case}");
            assert_eq!(recovery.warnings.len(), 1, "{case}");
            assert!(
                recovery.warnings[0].contains(&format!("`createdb {masked}`")),
                "{case}: {}",
                recovery.warnings[0]
            );
        }
    }
}
