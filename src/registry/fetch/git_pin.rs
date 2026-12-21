//! Configures git commands so pinned sources connect only to checked addresses.

use anyhow::{bail, Result};
use std::net::{IpAddr, SocketAddr};
use std::process::{Command, Output};

use super::git_proxy::{PinnedGitProxy, ProxyMode};
use crate::config::connect_guard::{parse_git_url, PinnedGitAddress, PinnedGitTransport};

const HTTPS_PROXY_VARIABLES: &[&str] = &["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"];
const NO_PROXY_VARIABLES: &[&str] = &["NO_PROXY", "no_proxy"];

/// The base SSH command before OpenSSH address-pinning options are appended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SshBaseCommand {
    /// A shell command string (such as `GIT_SSH_COMMAND` or `core.sshCommand`),
    /// kept unquoted so its existing flags remain intact.
    ShellCommand(String),
    /// A single executable path (such as `GIT_SSH` or default `ssh`),
    /// shell-quoted before appending options.
    Program(String),
}

impl SshBaseCommand {
    /// Resolve the SSH command following Git's precedence:
    /// `GIT_SSH_COMMAND`, `core.sshCommand`, `GIT_SSH`, then `ssh`.
    pub(crate) fn resolve() -> Self {
        let git_ssh_command = std::env::var("GIT_SSH_COMMAND").ok();
        let git_ssh = std::env::var("GIT_SSH").ok();
        let core_ssh_command = read_git_core_ssh_command();
        Self::resolve_from(
            git_ssh_command.as_deref(),
            core_ssh_command.as_deref(),
            git_ssh.as_deref(),
        )
    }

    fn resolve_from(
        git_ssh_command: Option<&str>,
        core_ssh_command: Option<&str>,
        git_ssh: Option<&str>,
    ) -> Self {
        if let Some(command) = non_empty_trimmed(git_ssh_command) {
            return Self::ShellCommand(command.to_string());
        }
        if let Some(command) = non_empty_trimmed(core_ssh_command) {
            return Self::ShellCommand(command.to_string());
        }
        if let Some(program) = non_empty_trimmed(git_ssh) {
            return Self::Program(program.to_string());
        }
        Self::Program("ssh".to_string())
    }

    /// Append OpenSSH pinning options for `address` and `host_key_alias`.
    pub(crate) fn with_pinned_options(&self, address: IpAddr, host_key_alias: &str) -> String {
        let base = match self {
            Self::ShellCommand(command) => command.trim().to_string(),
            Self::Program(program) => shell_quote(program),
        };
        format!(
            "{base} -o {} -o {} -o CanonicalizeHostname=no",
            shell_quote(&format!("Hostname={address}")),
            shell_quote(&format!("HostKeyAlias={host_key_alias}")),
        )
    }
}

/// The transport-specific configuration applied to a git network command.
pub(crate) enum PinnedCommandPlan {
    Unpinned,
    CurlResolve {
        entries: Vec<String>,
    },
    Ssh {
        ssh_base: SshBaseCommand,
        host_key_alias: String,
        addresses: Vec<IpAddr>,
    },
    LocalProxy {
        _proxy: PinnedGitProxy,
        config: ProxyGitConfig,
    },
}

/// The git configuration paired with an active [`PinnedGitProxy`].
pub(crate) enum ProxyGitConfig {
    GitProtocol {
        original_prefix: String,
        proxy_prefix: String,
    },
    HttpConnect {
        url: String,
        proxy_url: String,
    },
}

impl PinnedCommandPlan {
    /// Build a pinning plan for one git network command against `url`.
    pub(crate) fn prepare(
        url: &str,
        pinned: Option<&PinnedGitAddress>,
        supports_curlopt_resolve: bool,
        http_proxy_configured: bool,
        ssh_base: SshBaseCommand,
    ) -> Result<Self> {
        let Some(pin) = pinned else {
            return Ok(Self::Unpinned);
        };

        match pin.transport() {
            PinnedGitTransport::Https => {
                if supports_curlopt_resolve {
                    Ok(Self::CurlResolve {
                        entries: pin.curl_resolve_entries(),
                    })
                } else if http_proxy_configured {
                    tracing::debug!(
                        "An HTTP proxy is configured on git older than 2.37; leaving proxy configuration untouched"
                    );
                    Ok(Self::Unpinned)
                } else {
                    let targets = target_socket_addrs(pin);
                    let proxy = PinnedGitProxy::start(
                        targets,
                        ProxyMode::HttpConnect {
                            expected_authority: pin.http_connect_authority(),
                        },
                    )?;
                    let proxy_url = format!("http://127.0.0.1:{}", proxy.port());
                    Ok(Self::LocalProxy {
                        _proxy: proxy,
                        config: ProxyGitConfig::HttpConnect {
                            url: url.to_string(),
                            proxy_url,
                        },
                    })
                }
            }
            PinnedGitTransport::Ssh => {
                if pin.addresses().is_empty() {
                    bail!("Pinned SSH source has no checked addresses");
                }
                let details = probe_ssh_config(&ssh_base, url);
                if details.remaps_hostname(pin.host()) {
                    tracing::debug!(
                        "SSH config maps {} to a different Hostname; leaving SSH configuration untouched",
                        pin.host()
                    );
                    return Ok(Self::Unpinned);
                }
                let effective_port = if details.url_has_explicit_port {
                    pin.port()
                } else {
                    details.port.unwrap_or(pin.port())
                };
                let host_key_alias = details
                    .host_key_alias
                    .unwrap_or_else(|| pin.ssh_host_key_alias_for_port(effective_port));
                Ok(Self::Ssh {
                    ssh_base,
                    host_key_alias,
                    addresses: pin.addresses().to_vec(),
                })
            }
            PinnedGitTransport::Git => {
                let Some(original_prefix) = git_url_authority_prefix(url) else {
                    bail!("Pinned git:// source URL is malformed: {url}");
                };
                let targets = target_socket_addrs(pin);
                let proxy = PinnedGitProxy::start(
                    targets,
                    ProxyMode::GitProtocol {
                        host_header: pin.git_host_header(),
                    },
                )?;
                let proxy_prefix = if original_prefix.ends_with('/') {
                    format!("git://127.0.0.1:{}/", proxy.port())
                } else {
                    format!("git://127.0.0.1:{}", proxy.port())
                };
                Ok(Self::LocalProxy {
                    _proxy: proxy,
                    config: ProxyGitConfig::GitProtocol {
                        original_prefix,
                        proxy_prefix,
                    },
                })
            }
        }
    }

    /// Build a configured git [`Command`] for a single address index (0 for non-SSH plans).
    pub(crate) fn build_command(&self, address_index: usize) -> Command {
        let mut command = base_git_command();
        match self {
            Self::Unpinned => {}
            Self::CurlResolve { entries } => {
                for entry in entries {
                    command
                        .arg("-c")
                        .arg(format!("http.curloptResolve={entry}"));
                }
            }
            Self::Ssh {
                ssh_base,
                host_key_alias,
                addresses,
            } => {
                let address = addresses[address_index];
                let ssh_command = ssh_base.with_pinned_options(address, host_key_alias);
                command
                    .args(["-c", "ssh.variant=ssh"])
                    .env_remove("GIT_SSH")
                    .env_remove("GIT_SSH_VARIANT")
                    .env("GIT_SSH_COMMAND", ssh_command);
            }
            Self::LocalProxy { config, .. } => match config {
                ProxyGitConfig::GitProtocol {
                    original_prefix,
                    proxy_prefix,
                } => {
                    command
                        .arg("-c")
                        .arg(format!("url.{proxy_prefix}.insteadOf={original_prefix}"))
                        .args(["-c", "core.gitProxy=none"])
                        .env_remove("GIT_PROXY_COMMAND");
                }
                ProxyGitConfig::HttpConnect { url, proxy_url } => {
                    command
                        .arg("-c")
                        .arg(format!("http.proxy={proxy_url}"))
                        .arg("-c")
                        .arg(format!("http.{url}.proxy={proxy_url}"));
                    for variable in HTTPS_PROXY_VARIABLES.iter().chain(NO_PROXY_VARIABLES) {
                        command.env_remove(variable);
                    }
                }
            },
        }
        command
    }

    /// Run a git command with this pinning plan, trying each checked SSH address on connect failure.
    pub(crate) fn run_git<F>(&self, configure: F) -> Result<Output>
    where
        F: Fn(&mut Command),
    {
        let attempt_count = match self {
            Self::Ssh { addresses, .. } => addresses.len(),
            _ => 1,
        };

        let mut last_output = None;
        for attempt in 0..attempt_count {
            let mut command = self.build_command(attempt);
            configure(&mut command);
            let output = command.output()?;
            let can_retry = attempt + 1 < attempt_count
                && matches!(self, Self::Ssh { .. })
                && !output.status.success()
                && is_ssh_connect_failure(&output.stderr);
            if !can_retry {
                return Ok(output);
            }
            last_output = Some(output);
        }

        match last_output {
            Some(output) => Ok(output),
            None => bail!("Git command ran with no target addresses"),
        }
    }
}

/// Build the baseline git command with HTTP redirects disabled.
pub(crate) fn base_git_command() -> Command {
    let mut command = Command::new("git");
    command.args(["-c", "http.followRedirects=false"]);
    command
}

fn non_empty_trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

fn read_git_core_ssh_command() -> Option<String> {
    let output = Command::new("git")
        .args(["config", "--get", "core.sshCommand"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Check whether an HTTPS or ALL proxy is configured in the environment or git config
/// and is not bypassed by `NO_PROXY` for `url`.
pub(crate) fn has_configured_http_proxy(url: &str) -> bool {
    let git_proxy = read_git_http_proxy(url, None);
    let env_proxy = HTTPS_PROXY_VARIABLES.iter().any(|variable| {
        std::env::var(variable)
            .ok()
            .is_some_and(|value| !value.trim().is_empty())
    });
    let no_proxy: Vec<String> = NO_PROXY_VARIABLES
        .iter()
        .filter_map(|variable| std::env::var(variable).ok())
        .collect();
    proxy_applies_to_url(url, git_proxy.as_deref(), env_proxy, &no_proxy)
}

fn read_git_http_proxy(url: &str, isolated_config: Option<&std::path::Path>) -> Option<String> {
    let mut command = Command::new("git");
    if let Some(config_path) = isolated_config {
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", config_path);
        if let Some(parent) = config_path.parent() {
            command.current_dir(parent);
        }
    }
    let output = command
        .args(["config", "--get-urlmatch", "http.proxy", url])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn proxy_applies_to_url(
    url: &str,
    git_proxy: Option<&str>,
    env_proxy: bool,
    no_proxy_values: &[String],
) -> bool {
    let proxy_configured = non_empty_trimmed(git_proxy).is_some() || env_proxy;
    if !proxy_configured {
        return false;
    }

    let Some(host) = reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_string))
    else {
        return true;
    };
    let bypassed_by_no_proxy = no_proxy_values
        .iter()
        .any(|value| host_matches_no_proxy(&host, value));
    !bypassed_by_no_proxy
}

fn host_matches_no_proxy(host: &str, no_proxy: &str) -> bool {
    let normalized_host = host.trim_end_matches('.');
    no_proxy.split(',').any(|raw| {
        let entry = raw.trim();
        if entry.is_empty() {
            return false;
        }
        if entry == "*" {
            return true;
        }
        let without_port = match entry.strip_prefix('[') {
            Some(rest) => rest.split(']').next().unwrap_or(entry),
            None => entry.split(':').next().unwrap_or(entry),
        };
        let suffix = without_port.trim_start_matches('.').trim_end_matches('.');
        if suffix.is_empty() {
            return false;
        }
        normalized_host.eq_ignore_ascii_case(suffix)
            || (normalized_host.len() > suffix.len()
                && normalized_host
                    .as_bytes()
                    .get(normalized_host.len() - suffix.len() - 1)
                    == Some(&b'.')
                && normalized_host[normalized_host.len() - suffix.len()..]
                    .eq_ignore_ascii_case(suffix))
    })
}

fn target_socket_addrs(pin: &PinnedGitAddress) -> Vec<SocketAddr> {
    pin.addresses()
        .iter()
        .map(|address| SocketAddr::new(*address, pin.port()))
        .collect()
}

fn git_url_authority_prefix(url: &str) -> Option<String> {
    let rest = url.strip_prefix("git://")?;
    if rest.is_empty() {
        return None;
    }
    match rest.find('/') {
        Some(0) => None,
        Some(slash) => Some(format!("git://{}/", &rest[..slash])),
        None => Some(format!("git://{rest}")),
    }
}

fn is_ssh_connect_failure(stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stderr).contains("ssh: connect to host ")
}

fn ssh_target_from_url(url: &str) -> Option<(String, bool)> {
    let parsed = parse_git_url(url)?;
    if parsed.scheme() != "ssh" {
        return None;
    }
    let host = parsed.host_str()?;
    let user = parsed.username();
    if host.starts_with('-') || user.starts_with('-') {
        return None;
    }
    let target = if user.is_empty() {
        host.to_string()
    } else {
        format!("{user}@{host}")
    };
    Some((target, parsed.port().is_some()))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SshConfigDetails {
    url_has_explicit_port: bool,
    port: Option<u16>,
    hostname: Option<String>,
    host_key_alias: Option<String>,
}

impl SshConfigDetails {
    fn remaps_hostname(&self, url_host: &str) -> bool {
        let Some(configured) = self.hostname.as_deref() else {
            return false;
        };
        let normalized_url = url_host.trim_end_matches('.');
        let normalized_configured = configured.trim_end_matches('.');
        !normalized_configured.eq_ignore_ascii_case(normalized_url)
    }
}

fn probe_ssh_config(ssh_base: &SshBaseCommand, url: &str) -> SshConfigDetails {
    let Some((target, url_has_explicit_port)) = ssh_target_from_url(url) else {
        return SshConfigDetails::default();
    };
    let output = match ssh_base {
        SshBaseCommand::Program(program) => Command::new(program)
            .args(["-o", "CanonicalizeHostname=no", "-G", "--", &target])
            .output(),
        SshBaseCommand::ShellCommand(command) => {
            let query = format!(
                "{} -o CanonicalizeHostname=no -G -- {}",
                command.trim(),
                shell_quote(&target),
            );
            Command::new("sh").args(["-c", &query]).output()
        }
    };
    let Ok(output) = output else {
        return SshConfigDetails {
            url_has_explicit_port,
            ..SshConfigDetails::default()
        };
    };
    if !output.status.success() {
        return SshConfigDetails {
            url_has_explicit_port,
            ..SshConfigDetails::default()
        };
    }
    let mut details = parse_ssh_config_details(&String::from_utf8_lossy(&output.stdout));
    details.url_has_explicit_port = url_has_explicit_port;
    details
}

fn parse_ssh_config_details(ssh_g_output: &str) -> SshConfigDetails {
    let mut details = SshConfigDetails::default();
    for line in ssh_g_output.lines() {
        if let Some(value) = line.strip_prefix("port ") {
            details.port = value.trim().parse::<u16>().ok();
        } else if let Some(value) = line.strip_prefix("hostname ") {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                details.hostname = Some(trimmed.to_string());
            }
        } else if let Some(value) = line.strip_prefix("hostkeyalias ") {
            let trimmed = value.trim();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("none") {
                details.host_key_alias = Some(trimmed.to_string());
            }
        }
    }
    details
}

fn shell_quote(value: &str) -> String {
    let is_safe_bare = !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'_' | b'@' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-'
                )
        });
    if is_safe_bare {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
pub(crate) mod test_helpers {
    use super::SshBaseCommand;
    use std::path::Path;
    use std::process::Command;

    pub(crate) fn shell_path(path: &Path) -> String {
        path.to_string_lossy()
            .replace('\\', "/")
            .replace('\'', "'\\''")
    }

    pub(crate) fn make_executable(_path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    pub(crate) fn ssh_base_with_config(dir: &Path, config: &str) -> SshBaseCommand {
        let config_path = dir.join("ssh_config");
        std::fs::write(&config_path, config).unwrap();
        SshBaseCommand::ShellCommand(format!("ssh -F '{}'", shell_path(&config_path)))
    }

    pub(crate) fn git_ssh_command_env(command: &Command) -> String {
        command
            .get_envs()
            .find_map(|(k, v)| {
                (k == "GIT_SSH_COMMAND").then(|| v.unwrap().to_string_lossy().into_owned())
            })
            .expect("pinned SSH must set GIT_SSH_COMMAND")
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::{make_executable, shell_path};
    use super::*;

    #[test]
    fn ssh_command_pins_hostname_and_preserves_host_key_alias() {
        let command = SshBaseCommand::Program("ssh".to_string())
            .with_pinned_options(IpAddr::from([203, 0, 113, 10]), "templates.example");

        assert_eq!(
            command,
            "ssh -o Hostname=203.0.113.10 -o HostKeyAlias=templates.example -o CanonicalizeHostname=no"
        );
    }

    #[test]
    fn ssh_command_shell_quotes_bracketed_non_default_port_host_key_alias() {
        let command = SshBaseCommand::Program("ssh".to_string())
            .with_pinned_options("2001:db8::10".parse().unwrap(), "[templates.example]:2222");

        assert_eq!(
            command,
            "ssh -o Hostname=2001:db8::10 -o 'HostKeyAlias=[templates.example]:2222' -o CanonicalizeHostname=no"
        );
    }

    #[test]
    fn ssh_command_quotes_program_paths_with_spaces_and_quotes() {
        let command = SshBaseCommand::Program("/tmp/it's a dir/fake ssh".to_string())
            .with_pinned_options(IpAddr::from([203, 0, 113, 10]), "templates.example");

        assert_eq!(
            command,
            "'/tmp/it'\\''s a dir/fake ssh' -o Hostname=203.0.113.10 -o HostKeyAlias=templates.example -o CanonicalizeHostname=no"
        );
    }

    #[test]
    fn ssh_shell_command_preserves_existing_user_flags() {
        let command =
            SshBaseCommand::ShellCommand("ssh -i ~/.ssh/work_key -F ~/.ssh/alt".to_string())
                .with_pinned_options(IpAddr::from([203, 0, 113, 10]), "templates.example");

        assert_eq!(
            command,
            "ssh -i ~/.ssh/work_key -F ~/.ssh/alt -o Hostname=203.0.113.10 -o HostKeyAlias=templates.example -o CanonicalizeHostname=no"
        );
    }

    #[test]
    fn ssh_base_command_follows_git_precedence_and_skips_blank_values() {
        assert_eq!(
            SshBaseCommand::resolve_from(
                Some("ssh -i /env/key"),
                Some("ssh -i /config/key"),
                Some("/usr/bin/ssh")
            ),
            SshBaseCommand::ShellCommand("ssh -i /env/key".to_string())
        );
        assert_eq!(
            SshBaseCommand::resolve_from(
                Some("   "),
                Some("ssh -i /config/key"),
                Some("/usr/bin/ssh")
            ),
            SshBaseCommand::ShellCommand("ssh -i /config/key".to_string())
        );
        assert_eq!(
            SshBaseCommand::resolve_from(None, Some(""), Some("/opt/my ssh/ssh")),
            SshBaseCommand::Program("/opt/my ssh/ssh".to_string())
        );
        assert_eq!(
            SshBaseCommand::resolve_from(None, None, Some("  ")),
            SshBaseCommand::Program("ssh".to_string())
        );
    }

    #[test]
    fn ssh_plan_clears_git_ssh_and_git_ssh_variant() {
        let temp = tempfile::TempDir::new().unwrap();
        let empty_config = temp.path().join("ssh_config");
        std::fs::write(&empty_config, "").unwrap();
        let ssh_base = format!("ssh -F '{}' -i /custom/key", shell_path(&empty_config));
        let pin = PinnedGitAddress::new(
            PinnedGitTransport::Ssh,
            "templates.example",
            22,
            vec![IpAddr::from([203, 0, 113, 10])],
        );
        let plan = PinnedCommandPlan::prepare(
            "git@templates.example:org/repo.git",
            Some(&pin),
            true,
            false,
            SshBaseCommand::ShellCommand(ssh_base.clone()),
        )
        .unwrap();
        let command = plan.build_command(0);
        let envs: Vec<(String, Option<String>)> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect();

        let expected_ssh_command = format!(
            "{ssh_base} -o Hostname=203.0.113.10 -o HostKeyAlias=templates.example -o CanonicalizeHostname=no"
        );
        assert!(envs.iter().any(|(k, v)| k == "GIT_SSH" && v.is_none()));
        assert!(envs
            .iter()
            .any(|(k, v)| k == "GIT_SSH_VARIANT" && v.is_none()));
        assert!(envs
            .iter()
            .any(|(k, v)| k == "GIT_SSH_COMMAND" && v.as_deref() == Some(&expected_ssh_command)));
    }

    #[test]
    fn git_url_authority_prefix_preserves_exact_host_casing_and_port() {
        assert_eq!(
            git_url_authority_prefix("git://Templates.Example:19418/org/repo.git"),
            Some("git://Templates.Example:19418/".to_string())
        );
        assert_eq!(
            git_url_authority_prefix("git://templates.example/org/repo.git"),
            Some("git://templates.example/".to_string())
        );
        assert_eq!(
            git_url_authority_prefix("https://templates.example/repo.git"),
            None
        );
        assert_eq!(git_url_authority_prefix("git:///repo.git"), None);
    }

    #[test]
    fn ssh_connect_failure_matches_only_tcp_connect_errors() {
        assert!(is_ssh_connect_failure(
            b"ssh: connect to host ::1 port 2222: Connection refused\nfatal: Could not read from remote repository.\n"
        ));
        assert!(!is_ssh_connect_failure(
            b"Host key verification failed.\nfatal: Could not read from remote repository.\n"
        ));
        assert!(!is_ssh_connect_failure(
            b"git@templates.example: Permission denied (publickey).\n"
        ));
    }

    #[test]
    fn prepare_rejects_empty_ssh_addresses_and_malformed_git_urls() {
        let empty_ssh =
            PinnedGitAddress::new(PinnedGitTransport::Ssh, "templates.example", 22, Vec::new());
        let ssh_err = PinnedCommandPlan::prepare(
            "ssh://git@templates.example/org/repo.git",
            Some(&empty_ssh),
            true,
            false,
            SshBaseCommand::Program("ssh".to_string()),
        )
        .err()
        .expect("empty SSH pin must error");
        assert!(ssh_err.to_string().contains("no checked addresses"));

        let git_pin = PinnedGitAddress::new(
            PinnedGitTransport::Git,
            "templates.example",
            9418,
            vec![IpAddr::from([203, 0, 113, 10])],
        );
        let git_err = PinnedCommandPlan::prepare(
            "https://templates.example/org/repo.git",
            Some(&git_pin),
            true,
            false,
            SshBaseCommand::Program("ssh".to_string()),
        )
        .err()
        .expect("non-git:// URL with Git transport must error");
        assert!(git_err.to_string().contains("malformed"));
    }

    #[test]
    fn git_url_authority_prefix_handles_host_only_and_empty_rest() {
        assert_eq!(
            git_url_authority_prefix("git://templates.example"),
            Some("git://templates.example".to_string())
        );
        assert_eq!(git_url_authority_prefix("git://"), None);
    }

    #[test]
    fn http_connect_plan_sets_url_scoped_proxy_to_override_cleared_git_config() {
        let url = "https://templates.example/org/templates.git";
        let pin = PinnedGitAddress::new(
            PinnedGitTransport::Https,
            "templates.example",
            443,
            vec![IpAddr::from([203, 0, 113, 10])],
        );
        let plan = PinnedCommandPlan::prepare(
            url,
            Some(&pin),
            false,
            false,
            SshBaseCommand::Program("ssh".to_string()),
        )
        .unwrap();
        let args: Vec<String> = plan
            .build_command(0)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        assert!(
            args.iter()
                .any(|arg| arg.starts_with(&format!("http.{url}.proxy=http://127.0.0.1:"))),
            "expected URL-scoped http.<url>.proxy override, got: {args:?}"
        );
    }

    #[test]
    fn host_matches_no_proxy_supports_wildcard_exact_suffix_and_ports() {
        assert!(host_matches_no_proxy("templates.example", "*"));
        assert!(host_matches_no_proxy(
            "templates.example",
            "other.test, templates.example"
        ));
        assert!(host_matches_no_proxy(
            "sub.templates.example",
            ".templates.example:443"
        ));
        assert!(host_matches_no_proxy(
            "TEMPLATES.EXAMPLE.",
            "templates.example"
        ));
        assert!(!host_matches_no_proxy(
            "evil-templates.example",
            "templates.example"
        ));
        assert!(!host_matches_no_proxy(
            "templates.example",
            "other.example, , ."
        ));
    }

    #[test]
    fn git_config_http_proxy_honors_no_proxy_and_url_scoped_clearing() {
        let temp = tempfile::TempDir::new().unwrap();
        let gitconfig = temp.path().join("gitconfig");
        std::fs::write(
            &gitconfig,
            "[http]\n\tproxy = http://corp-proxy.example:8080\n[http \"https://direct.example\"]\n\tproxy =\n",
        )
        .unwrap();

        let proxied_url = "https://templates.example/org/templates.git";
        let git_proxy = read_git_http_proxy(proxied_url, Some(&gitconfig));
        assert_eq!(git_proxy.as_deref(), Some("http://corp-proxy.example:8080"));

        assert!(proxy_applies_to_url(
            proxied_url,
            git_proxy.as_deref(),
            false,
            &["other.example".to_string()]
        ));
        assert!(!proxy_applies_to_url(
            proxied_url,
            git_proxy.as_deref(),
            false,
            &["templates.example".to_string()]
        ));
        assert!(!proxy_applies_to_url(
            proxied_url,
            git_proxy.as_deref(),
            false,
            &["*".to_string()]
        ));

        let cleared_url = "https://direct.example/org/templates.git";
        let cleared_proxy = read_git_http_proxy(cleared_url, Some(&gitconfig));
        assert_eq!(cleared_proxy, None);
        assert!(!proxy_applies_to_url(
            cleared_url,
            cleared_proxy.as_deref(),
            false,
            &[]
        ));
    }

    #[test]
    fn ssh_target_parsing_distinguishes_explicit_and_implicit_ports() {
        assert_eq!(
            ssh_target_from_url("ssh://git@templates.example/org/repo.git"),
            Some(("git@templates.example".to_string(), false))
        );
        assert_eq!(
            ssh_target_from_url("ssh://git@templates.example:2222/org/repo.git"),
            Some(("git@templates.example".to_string(), true))
        );
        assert_eq!(
            ssh_target_from_url("ssh://templates.example/org/repo.git"),
            Some(("templates.example".to_string(), false))
        );
        assert_eq!(
            ssh_target_from_url("git@templates.example:org/repo.git"),
            Some(("git@templates.example".to_string(), false))
        );
        assert_eq!(
            ssh_target_from_url("git@[templates.example:2222]:org/repo.git"),
            Some(("git@templates.example".to_string(), true))
        );
        assert_eq!(
            ssh_target_from_url("ssh://git@[templates.example]/org/repo.git"),
            Some(("git@templates.example".to_string(), false))
        );
        assert_eq!(
            ssh_target_from_url("ssh://git@[templates.example]:2222/org/repo.git"),
            Some(("git@templates.example".to_string(), true))
        );
        assert_eq!(
            parse_ssh_config_details(
                "hostname ssh.templates.example\nport 2222\nhostkeyalias team-alias\n"
            ),
            SshConfigDetails {
                url_has_explicit_port: false,
                port: Some(2222),
                hostname: Some("ssh.templates.example".to_string()),
                host_key_alias: Some("team-alias".to_string()),
            }
        );
    }

    #[test]
    fn ssh_port_probe_refuses_dash_prefixed_users_and_hosts_without_running_ssh() {
        let temp = tempfile::TempDir::new().unwrap();
        let marker = temp.path().join("invoked");
        let fake_ssh = temp.path().join("fake-ssh.sh");
        std::fs::write(
            &fake_ssh,
            format!(
                "#!/bin/sh\nprintf 'called' > '{}'\nprintf 'port 2222\\n'\n",
                shell_path(&marker)
            ),
        )
        .unwrap();
        make_executable(&fake_ssh);

        let program_base = SshBaseCommand::Program(fake_ssh.to_string_lossy().into_owned());
        let shell_base = SshBaseCommand::ShellCommand(format!("'{}'", shell_path(&fake_ssh)));

        for url in [
            "ssh://-Ex@templates.example/org/repo.git",
            "ssh://-oProxyCommand=id/org/repo.git",
            "ssh://git@-templates.example/org/repo.git",
            "git@-templates.example:org/repo.git",
        ] {
            assert_eq!(ssh_target_from_url(url), None, "{url}");
            assert_eq!(
                probe_ssh_config(&program_base, url),
                SshConfigDetails::default(),
                "{url}"
            );
            assert_eq!(
                probe_ssh_config(&shell_base, url),
                SshConfigDetails::default(),
                "{url}"
            );
        }

        assert!(
            !marker.exists(),
            "ssh port probe must never invoke ssh for dash-prefixed users or hosts"
        );
    }
}
