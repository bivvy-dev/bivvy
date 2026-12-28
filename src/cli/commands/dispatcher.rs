//! Command dispatching.
//!
//! This module provides the core command infrastructure:
//! - [`Command`] trait for implementing commands
//! - [`CommandResult`] for uniform result reporting
//! - [`CommandDispatcher`] for routing CLI subcommands

use std::path::{Path, PathBuf};

use crate::cli::args::{Cli, Commands, InitArgs, RunArgs};
use crate::config::{RemoteTrust, TrustPolicy};
use crate::error::Result;
use crate::ui::UserInterface;

use super::init::InitCommand;
use super::run::RunCommand;

/// Trait for command implementations.
///
/// Each CLI subcommand implements this trait to provide its execution logic.
pub trait Command {
    /// Execute the command.
    ///
    /// # Arguments
    ///
    /// * `ui` - User interface for displaying output and prompts
    ///
    /// # Returns
    ///
    /// A [`CommandResult`] indicating success/failure and exit code.
    fn execute(&self, ui: &mut dyn UserInterface) -> Result<CommandResult>;
}

/// Result of command execution.
#[derive(Debug)]
pub struct CommandResult {
    /// Whether the command succeeded.
    pub success: bool,

    /// Exit code to use (0 for success, non-zero for failure).
    pub exit_code: i32,
}

impl CommandResult {
    /// Create a successful result.
    pub fn success() -> Self {
        Self {
            success: true,
            exit_code: 0,
        }
    }

    /// Create a failure result.
    pub fn failure(exit_code: i32) -> Self {
        Self {
            success: false,
            exit_code,
        }
    }
}

/// Dispatches CLI commands to their implementations.
pub struct CommandDispatcher {
    project_root: PathBuf,
    config_override: Option<PathBuf>,
}

impl CommandDispatcher {
    /// Create a new dispatcher for the given project root.
    pub fn new(project_root: PathBuf) -> Self {
        Self {
            project_root,
            config_override: None,
        }
    }

    /// Set an override config path (from `--config` flag).
    pub fn with_config_override(mut self, config_override: Option<PathBuf>) -> Self {
        self.config_override = config_override;
        self
    }

    /// Get the project root path.
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// Dispatch and execute a command.
    ///
    /// Routes the CLI subcommand to the appropriate command implementation
    /// and executes it.
    pub fn dispatch(&self, cli: &Cli, ui: &mut dyn UserInterface) -> Result<CommandResult> {
        let remote_trust =
            RemoteTrust::from_policy(trust_policy_for(cli.trust, ui.is_interactive()));

        let config_override = self.config_override_for(cli);

        match &cli.command {
            Some(Commands::Run(args)) => {
                let cmd = self.run_command(cli, &remote_trust, args.clone());
                cmd.execute(ui)
            }
            Some(Commands::Cancel(args)) => {
                let cmd = super::cancel::CancelCommand::new(&self.project_root, args.clone());
                cmd.execute(ui)
            }
            Some(Commands::Init(args)) => {
                let cmd = self.init_command(cli, &remote_trust, args.clone());
                cmd.execute(ui)
            }
            Some(Commands::Add(args)) => {
                let cmd = super::add::AddCommand::new(&self.project_root, args.clone())
                    .with_remote_trust(remote_trust.clone())
                    .with_config_override(config_override);
                cmd.execute(ui)
            }
            Some(Commands::Templates(args)) => {
                let cmd = super::templates::TemplatesCommand::new(&self.project_root, args.clone())
                    .with_remote_trust(remote_trust.clone());
                cmd.execute(ui)
            }
            Some(Commands::Status(args)) => {
                let cmd = super::status::StatusCommand::new(&self.project_root, args.clone())
                    .with_remote_trust(remote_trust.clone())
                    .with_config_override(config_override);
                cmd.execute(ui)
            }
            Some(Commands::List(args)) => {
                let cmd = super::list::ListCommand::new(&self.project_root, args.clone())
                    .with_remote_trust(remote_trust.clone())
                    .with_config_override(config_override);
                cmd.execute(ui)
            }
            Some(Commands::Last(args)) => {
                let cmd = super::last::LastCommand::new(&self.project_root, args.clone());
                cmd.execute(ui)
            }
            Some(Commands::History(args)) => {
                let cmd = super::history::HistoryCommand::new(&self.project_root, args.clone());
                cmd.execute(ui)
            }
            Some(Commands::Lint(args)) => {
                let cmd = super::lint::LintCommand::new(&self.project_root, args.clone())
                    .with_remote_trust(remote_trust.clone())
                    .with_config_override(config_override);
                cmd.execute(ui)
            }
            Some(Commands::Config(args)) => {
                let cmd = super::config::ConfigCommand::new(&self.project_root, args.clone())
                    .with_remote_trust(remote_trust.clone())
                    .with_config_override(config_override);
                cmd.execute(ui)
            }
            Some(Commands::Cache(args)) => {
                let cmd = super::cache::CacheCommand::new(args.clone());
                cmd.execute(ui)
            }
            Some(Commands::Feedback(args)) => {
                let cmd = super::feedback::FeedbackCommand::new(args.clone());
                cmd.execute(ui)
            }
            Some(Commands::Update(args)) => {
                let cmd = super::update::UpdateCommand::new(args.clone());
                cmd.execute(ui)
            }
            Some(Commands::Snapshot(args)) => {
                let cmd = super::snapshot::SnapshotCommand::new(&self.project_root, args.clone())
                    .with_remote_trust(remote_trust.clone())
                    .with_config_override(config_override);
                cmd.execute(ui)
            }
            Some(Commands::Completions(args)) => {
                let cmd = super::completions::CompletionsCommand::new(args.clone());
                cmd.execute(ui)
            }
            Some(Commands::Schema(args)) => {
                let cmd = super::schema::SchemaCommand::new(args.clone());
                cmd.execute(ui)
            }
            None => {
                let cmd = self.run_command(cli, &remote_trust, RunArgs::default());
                cmd.execute(ui)
            }
        }
    }
}

impl CommandDispatcher {
    fn config_override_for(&self, cli: &Cli) -> Option<PathBuf> {
        self.config_override.clone().or_else(|| cli.config.clone())
    }

    fn run_command(&self, cli: &Cli, remote_trust: &RemoteTrust, args: RunArgs) -> RunCommand {
        RunCommand::new(&self.project_root, args)
            .with_remote_trust(remote_trust.clone())
            .with_config_override(self.config_override_for(cli))
            .with_project_flag(cli.project.clone())
            .with_run_reasons(cli.verbose && !cli.quiet)
    }

    /// Create the init command. Its setup run uses the config that init writes, so
    /// `--config` does not apply to it.
    fn init_command(&self, cli: &Cli, remote_trust: &RemoteTrust, args: InitArgs) -> InitCommand {
        let setup_run = self
            .run_command(cli, remote_trust, RunArgs::default())
            .with_config_override(None);
        InitCommand::new(&self.project_root, args).with_setup_run(setup_run)
    }
}

fn trust_policy_for(trust_flag: bool, interactive: bool) -> TrustPolicy {
    if trust_flag {
        TrustPolicy::TrustAll
    } else if interactive {
        TrustPolicy::Prompt
    } else {
        TrustPolicy::Reject
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BivvyConfig;
    use clap::Parser;

    #[test]
    fn command_result_success() {
        let result = CommandResult::success();
        assert!(result.success);
        assert_eq!(result.exit_code, 0);
    }

    #[test]
    fn command_result_failure() {
        let result = CommandResult::failure(1);
        assert!(!result.success);
        assert_eq!(result.exit_code, 1);
    }

    #[test]
    fn dispatcher_creation() {
        let dispatcher = CommandDispatcher::new(std::path::PathBuf::from("/test"));
        assert_eq!(dispatcher.project_root(), std::path::Path::new("/test"));
    }

    #[test]
    fn global_flags_reach_every_run() {
        let cli = Cli::parse_from([
            "bivvy",
            "--project",
            "app",
            "--config",
            "other.yml",
            "--verbose",
        ]);
        let trust = RemoteTrust::new(TrustPolicy::TrustAll, PathBuf::from("trusted_urls.yml"));
        let dispatcher = CommandDispatcher::new(PathBuf::from("app"));
        let run = dispatcher.run_command(&cli, &trust, RunArgs::default());
        let after_init = dispatcher
            .init_command(&cli, &trust, InitArgs::default())
            .setup_run(&["lint"]);

        for (command, config) in [(&run, Some("other.yml")), (&after_init, None)] {
            let options = command.build_options(&BivvyConfig::default());
            assert_eq!(options.repeated_flags.project.as_deref(), Some("app"));
            assert_eq!(options.repeated_flags.config.as_deref(), config);
            assert!(options.show_run_reasons);
            assert_eq!(command.remote_trust.policy(), TrustPolicy::TrustAll);
        }
        assert_eq!(after_init.args().force, ["lint"]);
        assert!(after_init.args().suppress_header);
    }

    #[test]
    fn trust_policy_follows_flag_then_terminal() {
        assert_eq!(trust_policy_for(true, false), TrustPolicy::TrustAll);
        assert_eq!(trust_policy_for(true, true), TrustPolicy::TrustAll);
        assert_eq!(trust_policy_for(false, true), TrustPolicy::Prompt);
        assert_eq!(trust_policy_for(false, false), TrustPolicy::Reject);
    }
}
