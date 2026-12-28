//! Finds the command that installs a tool.

use std::collections::HashMap;
use std::sync::LazyLock;

use crate::config::interpolation::{parse_interpolation, Segment};
use crate::registry::template::{Platform as TemplatePlatform, Template};
use crate::registry::{builtin, Registry};
use crate::requirements::registry::{Platform, Requirement, RequirementCheck};

/// Built-in install templates, with the requirements and programs they provide.
const PROVIDED: [(&str, &[&str], &[&str]); 9] = [
    ("mise-install", &["mise"], &["mise"]),
    ("brew-install", &["brew"], &["brew"]),
    ("rust-install", &["rust"], &["rustc", "cargo", "rustup"]),
    ("docker-install", &["docker"], &["docker"]),
    (
        "postgres-install",
        &["postgres", "postgres-server"],
        &["psql", "pg_isready", "postgres"],
    ),
    (
        "redis-install",
        &["redis", "redis-server"],
        &["redis-cli", "redis-server"],
    ),
    ("brew-go", &["go"], &["go"]),
    ("brew-elixir", &["elixir"], &["elixir", "mix", "iex"]),
    ("brew-php", &["php"], &["php"]),
];

const LANGUAGES: [(&str, &[&str]); 5] = [
    ("ruby", &["ruby", "gem"]),
    ("node", &["node", "npm", "npx"]),
    ("python", &["python3", "python"]),
    ("elixir", &["elixir", "mix", "iex"]),
    ("php", &["php"]),
];

const LANGUAGE_INSTALLERS: [&str; 8] = [
    "mise", "asdf", "brew", "rbenv", "pyenv", "volta", "fnm", "nvm",
];

/// Arguments with which a program reports about itself.
const SELF_TEST_WORDS: [&str; 13] = [
    "--version",
    "-version",
    "-v",
    "-V",
    "version",
    "--help",
    "help",
    "info",
    "ping",
    "-q",
    "--quiet",
    ">/dev/null",
    "2>&1",
];

/// Arguments that say which server a program asks, each followed by a value.
const CONNECTION_FLAGS: [&str; 4] = ["-h", "-p", "-U", "-d"];

/// The built-in templates, or `None` if they can't be loaded.
pub(super) static BUILTIN_TEMPLATES: LazyLock<Option<Registry>> = LazyLock::new(|| {
    Registry::new(None)
        .inspect_err(|error| tracing::warn!("Could not load the install templates: {error}"))
        .ok()
});

/// Return the package managers of which a built-in install template needs one, or
/// nothing when its command works without.
pub(super) fn package_managers(template: &str, command: &str) -> &'static [&'static str] {
    let name = template.rsplit('/').next().unwrap_or(template);
    let is_builtin = BUILTIN_TEMPLATES
        .as_ref()
        .and_then(|templates| template_command(templates, name, Platform::Linux))
        .is_some_and(|builtin| builtin == command);
    if is_builtin && matches!(name, "postgres-install" | "redis-install") {
        &["brew", "apt-get"]
    } else {
        &[]
    }
}

/// Return the shell command of an install template, if it supports the platform.
///
/// The command is filled in as for a step that sets no inputs. Other variables are left
/// for the shell. A template with an input that has no value has no command.
pub fn template_command(
    templates: &Registry,
    template: &str,
    platform: Platform,
) -> Option<String> {
    let template = templates.get(template)?;
    let platform = match platform {
        Platform::MacOS => TemplatePlatform::MacOS,
        Platform::Linux => TemplatePlatform::Linux,
        Platform::Windows => TemplatePlatform::Windows,
    };
    template
        .platforms
        .contains(&platform)
        .then(|| filled_in_command(template))
        .flatten()
        .filter(|command| !command.trim().is_empty())
}

fn filled_in_command(template: &Template) -> Option<String> {
    let inputs = template.input_values(&HashMap::new());
    parse_interpolation(template.step.command.as_deref()?)
        .into_iter()
        .map(|segment| match segment {
            Segment::Literal(text) => Some(text),
            Segment::Variable(name) if template.inputs.contains_key(&name) => {
                inputs.get(&name).cloned()
            }
            Segment::Variable(name) => Some(format!("${{{name}}}")),
        })
        .collect()
}

/// Return whether an install template installs the tool that a requirement checks for.
///
/// Bivvy knows this for its own templates. It trusts the config about all others.
pub fn template_installs(template: &str, requirement: &Requirement) -> bool {
    let name = template.rsplit('/').next().unwrap_or(template);
    match provided_by(name) {
        Some((requirements, programs)) => {
            requirements.contains(&requirement.name.as_str())
                || requirement
                    .checks
                    .iter()
                    .any(|check| looks_for(check, programs))
        }
        None => !builtin::has_template(name),
    }
}

/// Return whether bivvy knows which tool a built-in template installs.
pub fn installs_known_tool(template: &str) -> bool {
    provided_by(template).is_some()
}

fn provided_by(template: &str) -> Option<(Vec<&'static str>, &'static [&'static str])> {
    if let Some((_, requirements, programs)) = PROVIDED.iter().find(|(name, ..)| *name == template)
    {
        return Some((requirements.to_vec(), programs));
    }
    let (installer, language) = template.split_once('-')?;
    if !LANGUAGE_INSTALLERS.contains(&installer) {
        return None;
    }
    LANGUAGES
        .iter()
        .find(|(name, _)| *name == language)
        .map(|(name, programs)| (vec![*name], *programs))
}

fn looks_for(check: &RequirementCheck, programs: &[&str]) -> bool {
    match check {
        RequirementCheck::CommandSucceeds(command)
        | RequirementCheck::ServiceReachable(command) => tests_only_a_program(command, programs),
        RequirementCheck::ManagedCommand { command, .. } => programs.contains(&command.as_str()),
        RequirementCheck::Any(checks) => checks.iter().any(|check| looks_for(check, programs)),
        RequirementCheck::FileExists(_) => false,
    }
}

/// Return whether a command tests one of `programs` itself, and not something that is
/// installed with it, as `brew list vips` does.
fn tests_only_a_program(command: &str, programs: &[&str]) -> bool {
    let mut words = command.split_whitespace();
    if !words
        .next()
        .is_some_and(|program| programs.contains(&program))
    {
        return false;
    }
    while let Some(word) = words.next() {
        if CONNECTION_FLAGS.contains(&word) {
            words.next();
        } else if !SELF_TEST_WORDS.contains(&word) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests;
