//! Approval of remote URLs before Bivvy downloads them.
//!
//! Every command that downloads an `extends:`, `scripts:` or
//! `template_sources:` URL first checks it against the trust store in
//! `~/.bivvy/trusted_urls.yml`. A URL that is not in the store is approved
//! automatically with `--trust`, approved by answering a prompt, or refused
//! when nobody can answer.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::config::trust::{TrustPolicy, TrustStore};
use crate::error::{BivvyError, Result};
use crate::ui::{Prompt, PromptResult, PromptType, Prompter};

/// What a remote URL points at, as named in prompts and errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteUrlKind {
    /// A shared config from `extends:`.
    Config,
    /// A shared script from `scripts:`.
    Script,
    /// A template source from `template_sources:`.
    TemplateSource,
}

impl fmt::Display for RemoteUrlKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            RemoteUrlKind::Config => "config",
            RemoteUrlKind::Script => "script",
            RemoteUrlKind::TemplateSource => "template source",
        };
        f.write_str(label)
    }
}

/// How a command treats remote URLs that are not yet in the trust store.
///
/// # Example
///
/// ```
/// use bivvy::config::{RemoteTrust, TrustPolicy};
/// use std::path::PathBuf;
///
/// let trust = RemoteTrust::new(TrustPolicy::Prompt, PathBuf::from("trusted_urls.yml"));
/// assert_eq!(trust.without_prompt_when(true).policy(), TrustPolicy::Reject);
/// assert_eq!(trust.without_prompt_when(false).policy(), TrustPolicy::Prompt);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTrust {
    policy: TrustPolicy,
    store_path: PathBuf,
}

impl RemoteTrust {
    /// Create a trust setting that reads and writes the given trust store file.
    pub fn new(policy: TrustPolicy, store_path: PathBuf) -> Self {
        Self { policy, store_path }
    }

    /// Create a trust setting that uses the default trust store in `~/.bivvy`.
    pub fn from_policy(policy: TrustPolicy) -> Self {
        Self::new(policy, TrustStore::default_path())
    }

    /// The policy for URLs that are not yet trusted.
    pub fn policy(&self) -> TrustPolicy {
        self.policy
    }

    /// The trust store file.
    pub fn store_path(&self) -> &Path {
        &self.store_path
    }

    /// Turn `Prompt` into `Reject` when nobody can answer a prompt.
    pub fn without_prompt_when(&self, cannot_prompt: bool) -> Self {
        let policy = match self.policy {
            TrustPolicy::Prompt if cannot_prompt => TrustPolicy::Reject,
            other => other,
        };
        Self::new(policy, self.store_path.clone())
    }
}

impl Default for RemoteTrust {
    fn default() -> Self {
        Self::from_policy(TrustPolicy::Prompt)
    }
}

/// One pass of trust checks against a loaded trust store.
///
/// Open a session, call [`TrustSession::verify`] for each URL before it is
/// downloaded, and call [`TrustSession::finish`] once everything has loaded
/// to save newly trusted URLs.
///
/// # Example
///
/// ```
/// use bivvy::config::{RemoteTrust, RemoteUrlKind, TrustPolicy, TrustSession, TrustStore};
/// use bivvy::ui::MockUI;
/// use tempfile::TempDir;
///
/// let temp = TempDir::new().unwrap();
/// let store_path = temp.path().join("trusted_urls.yml");
/// let trust = RemoteTrust::new(TrustPolicy::TrustAll, store_path.clone());
/// let mut ui = MockUI::new();
///
/// let mut session = TrustSession::open(&trust).unwrap();
/// session
///     .verify("https://example.com/base.yml", RemoteUrlKind::Config, &mut ui)
///     .unwrap();
/// session.finish().unwrap();
///
/// assert!(TrustStore::load(&store_path).unwrap().is_trusted("https://example.com/base.yml"));
/// ```
pub struct TrustSession {
    policy: TrustPolicy,
    store_path: PathBuf,
    store: TrustStore,
    store_modified: bool,
    error: Option<BivvyError>,
}

impl TrustSession {
    /// Load the trust store for a pass of checks.
    pub fn open(trust: &RemoteTrust) -> Result<Self> {
        let store = TrustStore::load(trust.store_path()).map_err(BivvyError::Other)?;
        Ok(Self {
            policy: trust.policy(),
            store_path: trust.store_path().to_path_buf(),
            store,
            store_modified: false,
            error: None,
        })
    }

    /// Check one URL before it is downloaded.
    ///
    /// Returns an error when the URL may not be downloaded, including a URL
    /// with control characters that could disguise the prompt. The matching
    /// [`BivvyError`] is kept so callers can recover it with
    /// [`TrustSession::take_error`] after the error passes through code that
    /// only knows `anyhow::Error`.
    pub fn verify(
        &mut self,
        url: &str,
        kind: RemoteUrlKind,
        prompter: &mut dyn Prompter,
    ) -> anyhow::Result<()> {
        if url.chars().any(char::is_control) {
            return self.refuse(url_with_control_characters(url, kind));
        }
        if self.store.is_trusted(url) {
            return Ok(());
        }

        match self.policy {
            TrustPolicy::TrustAll => {
                self.remember(url);
                Ok(())
            }
            TrustPolicy::Reject => self.refuse(BivvyError::UntrustedUrl {
                kind: kind.to_string(),
                url: url.to_string(),
            }),
            TrustPolicy::Prompt => {
                if ask_to_trust(url, kind, prompter) {
                    self.remember(url);
                    Ok(())
                } else {
                    self.refuse(BivvyError::UntrustedUrlDeclined {
                        kind: kind.to_string(),
                        url: url.to_string(),
                    })
                }
            }
        }
    }

    /// Take the error from the last refused URL, if there was one.
    pub fn take_error(&mut self) -> Option<BivvyError> {
        self.error.take()
    }

    /// Save the trust store if any URL was newly trusted.
    pub fn finish(self) -> Result<()> {
        if self.store_modified {
            self.store
                .save(&self.store_path)
                .map_err(BivvyError::Other)?;
        }
        Ok(())
    }

    fn remember(&mut self, url: &str) {
        self.store.trust(url);
        self.store_modified = true;
    }

    fn refuse(&mut self, error: BivvyError) -> anyhow::Result<()> {
        let message = error.to_string();
        self.error = Some(error);
        Err(anyhow::anyhow!(message))
    }
}

fn url_with_control_characters(url: &str, kind: RemoteUrlKind) -> BivvyError {
    let message = format!(
        "Remote {} URL contains control characters: {}. Remove them from the URL",
        kind,
        url.escape_debug()
    );
    match kind {
        RemoteUrlKind::TemplateSource => BivvyError::InvalidTemplateSourceUrl { message },
        RemoteUrlKind::Config | RemoteUrlKind::Script => {
            BivvyError::ConfigValidationError { message }
        }
    }
}

/// Ask the user to trust `url`. An environment variable can't answer for them.
fn ask_to_trust(url: &str, kind: RemoteUrlKind, prompter: &mut dyn Prompter) -> bool {
    let prompt = Prompt {
        key: format!("trust_url_{}", url),
        question: format!("Trust remote {} from {}? (y/N)", kind, url),
        prompt_type: PromptType::Confirm,
        default: Some("false".to_string()),
    };
    matches!(prompter.prompt(&prompt), Ok(PromptResult::Bool(true)))
}

#[cfg(test)]
mod tests;
