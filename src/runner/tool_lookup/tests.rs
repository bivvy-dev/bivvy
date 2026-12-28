use super::*;

use std::path::PathBuf;

use tempfile::TempDir;

use crate::requirements::probe::EnvironmentProbe;
use crate::requirements::registry::RequirementRegistry;

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(ToString::to_string).collect()
}

fn tools_with(
    statuses: Vec<(&str, RequirementStatus)>,
    requires: &[&str],
    provided: &[&str],
) -> BTreeMap<String, ToolPresence> {
    let registry = RequirementRegistry::new();
    let probe = EnvironmentProbe::run_with_env(|_| Err(std::env::VarError::NotPresent));
    let folder = TempDir::new().unwrap();
    let mut checker = GapChecker::new(&registry, &probe, folder.path());
    for (name, status) in statuses {
        checker.seed_cache(name, status);
    }
    let provided = names(provided).into_iter().collect();
    tools_present(&names(requires), Some(&mut checker), &provided)
}

fn missing() -> RequirementStatus {
    RequirementStatus::Missing {
        install_template: None,
        install_hint: None,
    }
}

fn service_down(binary_present: bool) -> RequirementStatus {
    RequirementStatus::ServiceDown {
        binary_present,
        install_template: None,
        start_command: None,
        start_hint: String::new(),
    }
}

#[test]
fn every_required_tool_gets_one_entry() {
    let system_only = RequirementStatus::SystemOnly {
        path: PathBuf::from("/usr/bin/ruby"),
        install_template: None,
        warning: String::new(),
    };
    let inactive = RequirementStatus::Inactive {
        manager: "nvm".to_string(),
        binary_path: PathBuf::from("/nvm/node"),
        activation_hint: String::new(),
    };

    let tools = tools_with(
        vec![
            ("cargo", RequirementStatus::Satisfied),
            ("ruby", system_only),
            ("node", inactive),
            ("redis", service_down(true)),
            ("postgres", service_down(false)),
            ("go", missing()),
        ],
        &["cargo", "ruby", "node", "redis", "postgres", "go"],
        &[],
    );

    let expected = [
        ("cargo", ToolPresence::Installed),
        ("go", ToolPresence::Missing),
        ("node", ToolPresence::Installed),
        ("postgres", ToolPresence::Missing),
        ("redis", ToolPresence::Installed),
        ("ruby", ToolPresence::Installed),
    ];
    assert_eq!(
        tools,
        expected
            .into_iter()
            .map(|(name, presence)| (name.to_string(), presence))
            .collect()
    );
}

#[test]
fn provided_tool_is_not_missing() {
    let tools = tools_with(vec![("go", missing())], &["go"], &["go"]);

    assert_eq!(tools.get("go"), Some(&ToolPresence::Installed));
}

#[test]
fn tools_are_not_missing_when_requirements_are_not_checked() {
    let tools = tools_present(&names(&["go"]), None, &HashSet::new());

    assert_eq!(tools.get("go"), Some(&ToolPresence::Installed));
}
