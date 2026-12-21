//! Bivvy CLI entry point.

use std::process::ExitCode;

use bivvy::cli::{
    error_kind_for_error, exit_code_for_error, resolve_project_root, Cli, CommandDispatcher,
    Commands, EXIT_DETECTION_ERROR,
};
use bivvy::runner::json_report::JsonErrorReport;
use bivvy::shell::is_ci;
use bivvy::ui::{create_ui, OutputMode};
use bivvy::updates::{
    apply_staged_update, is_notification_suppressed, perform_background_update,
    should_spawn_background_update, show_update_notification, spawn_background_update,
};
use clap::Parser;
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

fn is_run_json(cli: &Cli) -> bool {
    matches!(&cli.command, Some(Commands::Run(args)) if args.json)
}

fn format_json_error(code: i32, kind: &str, message: &str) -> String {
    let report = JsonErrorReport::new(code, kind, message, None);
    serde_json::to_string_pretty(&report).unwrap_or_else(|_| format!("Error: {}", message))
}

fn emit_json_error(code: i32, kind: &str, message: &str) {
    eprintln!("{}", format_json_error(code, kind, message));
}

fn resolve_project_root_or_exit(
    explicit: Option<std::path::PathBuf>,
    cwd: std::io::Result<std::path::PathBuf>,
    run_json: bool,
) -> Result<std::path::PathBuf, (u8, String)> {
    resolve_project_root(explicit, cwd).map_err(|message| {
        let rendered = if run_json {
            format_json_error(EXIT_DETECTION_ERROR, "detect", &message)
        } else {
            format!("Error: {}", message)
        };
        (exit_code_to_u8(EXIT_DETECTION_ERROR), rendered)
    })
}

/// Initialize the tracing subscriber for logging.
///
/// Log level is controlled by:
/// 1. `--debug` flag sets level to DEBUG
/// 2. `RUST_LOG` environment variable (if set)
/// 3. Default is INFO
fn init_tracing(debug: bool, suppress_plain_logs: bool) {
    if suppress_plain_logs {
        return;
    }

    let filter = if debug {
        EnvFilter::new("bivvy=debug")
    } else {
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("bivvy=info"))
    };

    tracing_subscriber::registry()
        .with(fmt::layer().with_target(false))
        .with(filter)
        .init();
}

fn main() -> ExitCode {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        libc::signal(libc::SIGTTIN, libc::SIG_IGN);

        let tty_fd = libc::open(c"/dev/tty".as_ptr(), libc::O_RDWR);
        if tty_fd >= 0 {
            libc::tcsetpgrp(tty_fd, libc::getpgrp());
            libc::close(tty_fd);
        }
    }

    if std::env::var("BIVVY_SELF_UPDATE_BG").is_ok() {
        if let Err(e) = perform_background_update() {
            tracing::warn!("background self-update failed: {}", e);
        }
        return ExitCode::SUCCESS;
    }

    let cli = Cli::parse();
    let run_json = is_run_json(&cli);
    init_tracing(cli.debug, run_json);

    bivvy::config::ensure_global_config();

    tracing::debug!("Bivvy starting with args: {:?}", cli);

    let output_mode = if run_json {
        OutputMode::Normal
    } else if cli.quiet {
        OutputMode::Quiet
    } else if cli.verbose {
        OutputMode::Verbose
    } else {
        OutputMode::Normal
    };

    if cli.no_color {
        console::set_colors_enabled(false);
        console::set_colors_enabled_stderr(false);
    }

    let project_root = match resolve_project_root_or_exit(
        cli.project.clone(),
        std::env::current_dir(),
        run_json,
    ) {
        Ok(p) => p,
        Err((code, rendered)) => {
            eprintln!("{}", rendered);
            return ExitCode::from(code);
        }
    };

    let is_interactive = match &cli.command {
        Some(Commands::Run(args)) => !args.non_interactive && !args.json && !args.ci && !is_ci(),
        _ => !is_ci(),
    };

    let mut ui = create_ui(is_interactive, output_mode);

    match apply_staged_update() {
        Ok(Some(version)) => {
            tracing::info!("Auto-updated to v{}", version);
            if !run_json {
                ui.message(&format!("bivvy has been auto-updated to v{}", version));
            }
        }
        Ok(None) => {}
        Err(e) => {
            tracing::warn!("Failed to apply staged update: {}", e);
        }
    }

    let dispatcher = CommandDispatcher::new(project_root);

    let exit_code = match dispatcher.dispatch(&cli, ui.as_mut()) {
        Ok(result) => {
            if result.success && is_interactive && !is_notification_suppressed() {
                show_update_notification(ui.as_mut());
            }
            exit_code_to_u8(result.exit_code)
        }
        Err(e) => {
            let code = exit_code_for_error(&e);
            if run_json {
                emit_json_error(code, error_kind_for_error(&e), &e.to_string());
            } else {
                ui.error(&format!("Error: {}", e));
            }
            exit_code_to_u8(code)
        }
    };

    if !matches!(cli.command, Some(Commands::Update(_)))
        && should_spawn_background_update(is_interactive, is_ci())
    {
        if let Err(e) = spawn_background_update() {
            tracing::debug!("Failed to spawn background update: {}", e);
        }
    }

    ExitCode::from(exit_code)
}

/// Convert a dispatcher exit code (`i32`) to a process exit byte (`u8`).
///
/// Codes outside the `0..=255` range collapse to `1` (generic failure)
/// rather than wrapping silently — wrapping a 256 to 0 would falsely
/// report success.
fn exit_code_to_u8(code: i32) -> u8 {
    u8::try_from(code).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::{exit_code_to_u8, resolve_project_root_or_exit};
    use std::io;

    #[test]
    fn exit_code_to_u8_normal_range_passes_through() {
        assert_eq!(exit_code_to_u8(0), 0);
        assert_eq!(exit_code_to_u8(1), 1);
        assert_eq!(exit_code_to_u8(2), 2);
        assert_eq!(exit_code_to_u8(3), 3);
        assert_eq!(exit_code_to_u8(5), 5);
        assert_eq!(exit_code_to_u8(6), 6);
        assert_eq!(exit_code_to_u8(10), 10);
        assert_eq!(exit_code_to_u8(130), 130);
        assert_eq!(exit_code_to_u8(255), 255);
    }

    #[test]
    fn exit_code_to_u8_out_of_range_collapses_to_failure() {
        assert_eq!(exit_code_to_u8(256), 1);
        assert_eq!(exit_code_to_u8(1000), 1);
        assert_eq!(exit_code_to_u8(-1), 1);
        assert_eq!(exit_code_to_u8(i32::MAX), 1);
        assert_eq!(exit_code_to_u8(i32::MIN), 1);
    }

    #[test]
    fn resolve_project_root_or_exit_returns_exit_3_and_json_detect_error() {
        let plain =
            resolve_project_root_or_exit(None, Err(io::Error::other("cwd vanished")), false)
                .expect_err("expected detection failure");
        assert_eq!(plain.0, 3);
        assert!(plain.1.starts_with("Error: "));
        assert!(plain.1.contains("current working directory"));

        let json_err =
            resolve_project_root_or_exit(None, Err(io::Error::other("cwd vanished")), true)
                .expect_err("expected json detection failure");
        assert_eq!(json_err.0, 3);
        let parsed: serde_json::Value = serde_json::from_str(&json_err.1).unwrap();
        assert_eq!(parsed["_schema_version"], 1);
        assert_eq!(parsed["error"], true);
        assert_eq!(parsed["code"], 3);
        assert_eq!(parsed["kind"], "detect");
        assert!(parsed["details"].is_null());
    }
}
