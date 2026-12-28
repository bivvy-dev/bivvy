//! Error types for Bivvy operations.
//!
//! This module defines [`BivvyError`], the primary error type used throughout
//! the application, and a [`Result`] type alias for convenience.
//!
//! # Error Handling Strategy
//!
//! - Use `BivvyError` for domain-specific errors that need distinct handling
//! - Use `anyhow::Error` (via `BivvyError::Other`) for unexpected errors
//! - All errors should provide actionable messages for users

use std::path::PathBuf;
use thiserror::Error;

use crate::config::AddressRefusal;
use crate::runner::required_steps::StartRefusal;

/// Core error type for Bivvy operations.
#[derive(Debug, Error)]
pub enum BivvyError {
    /// Configuration file not found at expected location.
    #[error("Configuration not found: {path}")]
    ConfigNotFound { path: PathBuf },

    /// Failed to parse configuration file.
    #[error("Failed to parse config at {path}: {message}")]
    ConfigParseError { path: PathBuf, message: String },

    /// Invalid configuration structure or values.
    #[error("Invalid configuration: {message}")]
    ConfigValidationError { message: String },

    /// Referenced template does not exist.
    #[error("Unknown template: {name}")]
    UnknownTemplate { name: String },

    /// Step dependency cycle detected.
    #[error("Circular dependency detected: {cycle}")]
    CircularDependency { cycle: String },

    /// Step execution failed.
    #[error("Step '{step}' failed: {message}")]
    StepExecutionError { step: String, message: String },

    /// Shell command failed.
    #[error("Command failed with exit code {code:?}: {command}{}", source.as_ref().map(|e| format!(" ({}: {})", e.kind(), e)).unwrap_or_default())]
    CommandFailed {
        command: String,
        code: Option<i32>,
        #[source]
        source: Option<std::io::Error>,
    },

    /// A required tool or service is missing and cannot be auto-installed.
    #[error("Missing requirement '{requirement}': {message}")]
    RequirementMissing {
        requirement: String,
        message: String,
    },

    /// A requirement check failed unexpectedly (e.g., network error during install).
    #[error("Requirement check failed for '{requirement}': {message}")]
    RequirementCheckFailed {
        requirement: String,
        message: String,
    },

    /// An untrusted remote URL was encountered in non-interactive mode.
    #[error("Untrusted remote {kind} URL: {url}. Use --trust to auto-approve or run interactively to confirm.")]
    UntrustedUrl { kind: String, url: String },

    /// An `extends:` URL points at an address Bivvy refuses to download from.
    #[error("Invalid configuration: {message}")]
    RefusedExtendsUrl { message: String },

    /// A remote download was redirected to, or resolved to, an address Bivvy refuses to fetch.
    #[error("Invalid configuration: {0}")]
    RefusedAddress(#[from] AddressRefusal),

    /// A template source names an address Bivvy refuses to download from.
    #[error("Invalid configuration: Failed to load remote templates: {0}")]
    RefusedTemplateSource(AddressRefusal),

    /// A `template_sources:` URL is not valid, such as a URL with control
    /// characters or a Git URL Bivvy cannot use.
    #[error("Invalid configuration: {message}")]
    InvalidTemplateSourceUrl { message: String },

    /// The user answered no when asked to trust a remote URL.
    #[error("Untrusted remote {kind} URL rejected by user: {url}")]
    UntrustedUrlDeclined { kind: String, url: String },

    /// Another locked run is already active in this worktree.
    #[error("Another run is active in this worktree (step '{step}' in workflow '{workflow}', pid {pid}). Stop it with 'bivvy cancel' before starting another run.")]
    RunLocked {
        step: String,
        workflow: String,
        pid: u32,
    },

    /// A step could not obtain a machine-wide run slot or was refused by a pre-run resource check.
    #[error("{message}")]
    SlotUnavailable { message: String },

    /// A step did not start because steps in its `requires_passed` have not passed.
    #[error("{0}")]
    RequiredStepsUnmet(StartRefusal),

    /// Recorded step results could not be read or saved.
    #[error("Could not save step results to {path}: {source}. Make sure you can read and write that file and its folder, then try again.")]
    StepResultsNotSaved {
        path: PathBuf,
        source: std::io::Error,
    },

    /// The baselines of a step's last run could not be removed before it runs again.
    #[error("Could not remove what the last run of step '{step}' watched: {source}. Make sure you can write to bivvy's folder in your home folder, then try again.")]
    BaselinesNotRemoved {
        step: String,
        source: std::io::Error,
    },

    /// An environment variable that answers a yes/no question has another value.
    #[error("The environment variable {variable} answers a yes/no question. Set it to yes, no, y, n, true, false, 1 or 0, or unset it to be asked.")]
    InvalidAnswer { variable: String },

    /// Shell operation failed (e.g., spawning a debug shell).
    #[error("Shell error: {message}")]
    ShellError { message: String },

    /// IO error wrapper.
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    /// Generic wrapped error for anyhow interop.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl BivvyError {
    /// Wrap a failed remote download, keeping a refused address as
    /// [`BivvyError::RefusedAddress`] so it reports as a configuration error.
    pub fn from_remote_failure(error: anyhow::Error) -> Self {
        match error.downcast::<AddressRefusal>() {
            Ok(refusal) => Self::RefusedAddress(refusal),
            Err(other) => Self::Other(other),
        }
    }
}

/// Result type alias for Bivvy operations.
pub type Result<T> = std::result::Result<T, BivvyError>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConnectRefusal, RedirectRefusal};

    #[test]
    fn config_not_found_displays_path() {
        let err = BivvyError::ConfigNotFound {
            path: PathBuf::from("/foo/bar.yml"),
        };
        assert!(err.to_string().contains("/foo/bar.yml"));
    }

    #[test]
    fn config_parse_error_displays_path_and_message() {
        let err = BivvyError::ConfigParseError {
            path: PathBuf::from("/config.yml"),
            message: "invalid syntax".into(),
        };
        let msg = err.to_string();
        assert!(msg.contains("/config.yml"));
        assert!(msg.contains("invalid syntax"));
    }

    #[test]
    fn config_validation_error_displays_message() {
        let err = BivvyError::ConfigValidationError {
            message: "missing required field".into(),
        };
        assert!(err.to_string().contains("missing required field"));
    }

    #[test]
    fn unknown_template_displays_name() {
        let err = BivvyError::UnknownTemplate {
            name: "nonexistent".into(),
        };
        assert!(err.to_string().contains("nonexistent"));
    }

    #[test]
    fn circular_dependency_displays_cycle() {
        let err = BivvyError::CircularDependency {
            cycle: "a → b → a".into(),
        };
        assert!(err.to_string().contains("a → b → a"));
    }

    #[test]
    fn step_execution_error_displays_step_and_message() {
        let err = BivvyError::StepExecutionError {
            step: "install_deps".into(),
            message: "npm not found".into(),
        };
        let msg = err.to_string();
        assert!(msg.contains("install_deps"));
        assert!(msg.contains("npm not found"));
    }

    #[test]
    fn command_failed_displays_command_and_code() {
        let err = BivvyError::CommandFailed {
            command: "npm install".into(),
            code: Some(1),
            source: None,
        };
        let msg = err.to_string();
        assert!(msg.contains("npm install"));
        assert!(msg.contains("1"));
    }

    #[test]
    fn command_failed_displays_io_kind_when_source_present() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "binary missing");
        let err = BivvyError::CommandFailed {
            command: "missing-bin".into(),
            code: None,
            source: Some(io_err),
        };
        let msg = err.to_string();
        assert!(msg.contains("missing-bin"));
        let lower = msg.to_lowercase();
        assert!(
            lower.contains("not found"),
            "expected message to surface io kind, got: {msg}"
        );
    }

    #[test]
    fn command_failed_exposes_source_via_error_trait() {
        use std::error::Error;
        let io_err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "no exec bit");
        let err = BivvyError::CommandFailed {
            command: "blocked".into(),
            code: None,
            source: Some(io_err),
        };
        assert!(err.source().is_some());
    }

    #[test]
    fn requirement_missing_displays_requirement_and_message() {
        let err = BivvyError::RequirementMissing {
            requirement: "ruby".into(),
            message: "Not found on PATH".into(),
        };
        let msg = err.to_string();
        assert!(msg.contains("ruby"));
        assert!(msg.contains("Not found on PATH"));
    }

    #[test]
    fn requirement_check_failed_displays_requirement_and_message() {
        let err = BivvyError::RequirementCheckFailed {
            requirement: "node".into(),
            message: "Install command exited with code 1".into(),
        };
        let msg = err.to_string();
        assert!(msg.contains("node"));
        assert!(msg.contains("Install command exited with code 1"));
    }

    #[test]
    fn untrusted_url_displays_url_and_hint() {
        let config_err = BivvyError::UntrustedUrl {
            kind: "config".into(),
            url: "https://example.com/config.yml".into(),
        };
        assert_eq!(
            config_err.to_string(),
            "Untrusted remote config URL: https://example.com/config.yml. Use --trust to auto-approve or run interactively to confirm."
        );

        let script_err = BivvyError::UntrustedUrl {
            kind: "script".into(),
            url: "https://example.com/gate.sh".into(),
        };
        assert_eq!(
            script_err.to_string(),
            "Untrusted remote script URL: https://example.com/gate.sh. Use --trust to auto-approve or run interactively to confirm."
        );
    }

    #[test]
    fn refused_extends_url_displays_as_invalid_configuration() {
        let err = BivvyError::RefusedExtendsUrl {
            message:
                "Extends URL must not reference cloud metadata addresses: http://169.254.169.254/"
                    .into(),
        };
        assert_eq!(
            err.to_string(),
            "Invalid configuration: Extends URL must not reference cloud metadata addresses: http://169.254.169.254/"
        );
    }

    #[test]
    fn refused_redirect_displays_as_invalid_configuration() {
        let err = BivvyError::RefusedAddress(
            RedirectRefusal::LocalFromPublic {
                from: "https://configs.example/base.yml".into(),
                to: "http://127.0.0.1/secret.yml".into(),
            }
            .into(),
        );
        assert_eq!(
            err.to_string(),
            "Invalid configuration: Refusing to follow redirect from https://configs.example/base.yml to http://127.0.0.1/secret.yml: a public URL must not redirect to localhost or private network addresses. Ask the owner of https://configs.example/base.yml to remove the redirect, or write http://127.0.0.1/secret.yml in your own config if you trust it"
        );
    }

    #[test]
    fn remote_failure_keeps_refused_redirects_and_wraps_everything_else() {
        let refusal = AddressRefusal::from(RedirectRefusal::CloudMetadata {
            from: "https://configs.example/base.yml".into(),
            to: "http://169.254.169.254/".into(),
        });

        assert!(matches!(
            BivvyError::from_remote_failure(refusal.clone().into()),
            BivvyError::RefusedAddress(kept) if kept == refusal
        ));
        let other = BivvyError::from_remote_failure(anyhow::anyhow!("HTTP 500 fetching x"));
        assert!(matches!(other, BivvyError::Other(_)));
        assert_eq!(other.to_string(), "HTTP 500 fetching x");
    }

    #[test]
    fn remote_failure_keeps_refused_connections() {
        let refusal = AddressRefusal::from(ConnectRefusal::LocalFromDownloadedConfig {
            url: "http://internal.example/x.yml".into(),
            host: "internal.example".into(),
            address: "127.0.0.1".parse().unwrap(),
            config_url: "https://configs.example/base.yml".into(),
        });

        let err = BivvyError::from_remote_failure(refusal.clone().into());

        assert!(matches!(&err, BivvyError::RefusedAddress(kept) if *kept == refusal));
        assert_eq!(
            err.to_string(),
            "Invalid configuration: Refusing to connect to internal.example for http://internal.example/x.yml: the URL comes from remote config https://configs.example/base.yml, and internal.example resolves to the local or private network address 127.0.0.1. Write http://internal.example/x.yml in your own config if you trust it"
        );
    }

    #[test]
    fn untrusted_url_declined_displays_kind_and_url() {
        let err = BivvyError::UntrustedUrlDeclined {
            kind: "template source".into(),
            url: "https://example.com/templates.yml".into(),
        };
        assert_eq!(
            err.to_string(),
            "Untrusted remote template source URL rejected by user: https://example.com/templates.yml"
        );
    }

    #[test]
    fn io_error_converts_from_std() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "file missing");
        let err: BivvyError = io_err.into();
        assert!(matches!(err, BivvyError::Io(_)));
    }

    #[test]
    fn result_type_alias_works() {
        fn returns_error() -> Result<()> {
            Err(BivvyError::ConfigValidationError {
                message: "test".into(),
            })
        }
        assert!(returns_error().is_err());
    }
}
