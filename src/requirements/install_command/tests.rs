use super::*;
use std::fs;

use tempfile::TempDir;

use crate::config::interpolation::{resolve_string, InterpolationContext};
use crate::requirements::registry::RequirementRegistry;

const PLATFORMS: [Platform; 3] = [Platform::MacOS, Platform::Linux, Platform::Windows];
const UNIX: &[Platform] = &[Platform::MacOS, Platform::Linux];
const ALL: &[Platform] = &PLATFORMS;

fn builtin_templates() -> Registry {
    Registry::new(None).unwrap()
}

fn requirements(custom: &str) -> RequirementRegistry {
    RequirementRegistry::new().with_custom(&serde_yaml::from_str(custom).unwrap())
}

#[test]
fn every_builtin_install_template_exists_and_has_a_command() {
    let requirements = RequirementRegistry::new();
    let templates = builtin_templates();
    let mut checked = 0;

    for name in requirements.known_names() {
        let requirement = requirements.get(name).unwrap();
        let Some(template) = requirement.install_template.as_deref() else {
            continue;
        };
        assert!(templates.has(template), "{name}: no template '{template}'");
        let command = template_command(&templates, template, Platform::Linux);
        assert!(
            command.is_some_and(|command| !command.trim().is_empty()),
            "{name}: '{template}' has no command"
        );
        assert!(template_installs(template, requirement), "{name}");
        checked += 1;
    }
    assert!(checked >= 10, "only {checked} requirements have a template");
}

#[test]
fn each_install_template_has_its_command_only_on_its_platforms() {
    let templates = builtin_templates();

    for (template, command, platforms) in [
        (
            "mise-ruby",
            "MISE_IDIOMATIC_VERSION_FILE_ENABLE_TOOLS=ruby mise install ruby",
            UNIX,
        ),
        ("rbenv-ruby", "rbenv install --skip-existing", UNIX),
        (
            "asdf-ruby",
            "asdf plugin add ruby 2>/dev/null; asdf install ruby",
            UNIX,
        ),
        (
            "mise-node",
            "MISE_IDIOMATIC_VERSION_FILE_ENABLE_TOOLS=node mise install node",
            UNIX,
        ),
        ("volta-node", "volta install node", ALL),
        ("fnm-node", "fnm install", ALL),
        (
            "nvm-node",
            ". \"${NVM_DIR:-$HOME/.nvm}/nvm.sh\" --no-use; nvm install",
            UNIX,
        ),
        (
            "asdf-node",
            "asdf plugin add nodejs 2>/dev/null; asdf install nodejs",
            UNIX,
        ),
        (
            "mise-python",
            "MISE_IDIOMATIC_VERSION_FILE_ENABLE_TOOLS=python mise install python",
            UNIX,
        ),
        ("pyenv-python", "pyenv install --skip-existing", UNIX),
        (
            "asdf-python",
            "asdf plugin add python 2>/dev/null; asdf install python",
            UNIX,
        ),
        (
            "mise-install",
            "script=\"$(curl -fsSL https://mise.run)\" && sh -c \"$script\"",
            UNIX,
        ),
        (
            "brew-install",
            "script=\"$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)\" && /bin/bash -c \"$script\"",
            UNIX,
        ),
        ("mise-elixir", "mise install erlang elixir", UNIX),
        (
            "asdf-elixir",
            "asdf plugin add erlang 2>/dev/null; asdf plugin add elixir 2>/dev/null; asdf install erlang && asdf install elixir",
            UNIX,
        ),
        (
            "rust-install",
            "script=\"$(curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs)\" && sh -c \"$script\" sh -y",
            UNIX,
        ),
        (
            "docker-install",
            "script=\"$(curl -fsSL https://get.docker.com)\" && sh -c \"$script\"",
            &[Platform::Linux],
        ),
    ] {
        for platform in PLATFORMS {
            assert_eq!(
                template_command(&templates, template, platform).as_deref(),
                platforms.contains(&platform).then_some(command),
                "{template} on {platform:?}"
            );
        }
    }
}

#[test]
fn installer_runs_the_same_command_as_a_step_for_every_install_template() {
    let templates = builtin_templates();
    let loader = builtin::BuiltinLoader::new().unwrap();
    let mut checked = 0;

    for name in loader.template_names() {
        let template = loader.get(name).unwrap();
        if template.category != "install" {
            continue;
        }
        let context =
            InterpolationContext::new().with_inputs(template.input_values(&HashMap::new()));
        let step_command = resolve_string(template.step.command.as_deref().unwrap(), &context)
            .unwrap_or_else(|problem| panic!("{name}: {problem}"));
        let commands: Vec<String> = PLATFORMS
            .into_iter()
            .filter_map(|platform| template_command(&templates, name, platform))
            .collect();
        assert!(!commands.is_empty(), "{name}");
        assert!(
            commands.iter().all(|command| *command == step_command),
            "{name}: {commands:?}"
        );
        checked += 1;
    }
    assert!(checked >= 25, "only {checked} install templates");
}

#[test]
fn template_of_the_project_is_filled_in_as_for_a_step() {
    let temp = TempDir::new().unwrap();
    let folder = temp.path().join(".bivvy/templates/steps");
    fs::create_dir_all(&folder).unwrap();
    let inputs = "{channel: {description: Channel, type: string, default: stable}, version: {description: Version, type: string, required: true}}";

    for (command, expected) in [
        ("get tool-${channel}", Some("get tool-stable")),
        ("get $${TOOL_DIR:-tools}", Some("get ${TOOL_DIR:-tools}")),
        ("get ${HOME}/tool $HOME", Some("get ${HOME}/tool $HOME")),
        ("get tool-${version}", None),
    ] {
        let template = format!(
            "name: get-tool\ndescription: Install it\ncategory: install\ninputs: {inputs}\nstep: {{command: '{command}'}}\n"
        );
        fs::write(folder.join("get-tool.yml"), template).unwrap();
        let templates = Registry::new(Some(temp.path())).unwrap();

        assert_eq!(
            template_command(&templates, "get-tool", Platform::Linux).as_deref(),
            expected,
            "{command}"
        );
    }
}

#[test]
fn unknown_template_has_no_command() {
    let templates = builtin_templates();

    assert_eq!(
        template_command(&templates, "no-such-template", Platform::Linux),
        None
    );
    assert!(template_command(&templates, "install/mise-ruby", Platform::Linux).is_some());
}

#[test]
fn template_command_must_target_the_requested_tool_on_current_platform() {
    let requirements = requirements(
        r#"
graphviz: {check: {type: command_succeeds, command: dot -V}}
yarn: {check: {type: command_succeeds, command: yarn --version}}
project-ruby: {check: {type: command_succeeds, command: ruby --version}}
cache: {check: {type: service_reachable, command: redis-cli ping}}
runtime: {check: {type: file_exists, path: runtime}}
libvips: {check: {type: command_succeeds, command: brew list vips}}
nextest: {check: {type: command_succeeds, command: cargo nextest --version}}
compose: {check: {type: command_succeeds, command: docker compose version}}
numpy: {check: {type: command_succeeds, command: python3 -c "import numpy"}}
rails: {check: {type: command_succeeds, command: ruby --version && rails --version}}
compiler: {check: {type: command_succeeds, command: rustc -V}}
engine: {check: {type: command_succeeds, command: docker info}}
database: {check: {type: service_reachable, command: pg_isready -q -h localhost -p 5432}}
remote-cache: {check: {type: service_reachable, command: redis-cli -h localhost ping}}
"#,
    );

    for (template, requirement, installs) in [
        ("brew-install", "brew", true),
        ("mise-ruby", "ruby", true),
        ("rbenv-ruby", "ruby", true),
        ("nvm-node", "node", true),
        ("asdf-node", "node", true),
        ("pyenv-python", "python", true),
        ("postgres-install", "postgres", true),
        ("postgres-install", "postgres-server", true),
        ("redis-install", "redis-server", true),
        ("rbenv-ruby", "project-ruby", true),
        ("redis-install", "cache", true),
        ("graphviz-install", "graphviz", true),
        ("rust-install", "compiler", true),
        ("docker-install", "engine", true),
        ("postgres-install", "database", true),
        ("redis-install", "remote-cache", true),
        ("brew-install", "libvips", false),
        ("rust-install", "nextest", false),
        ("docker-install", "compose", false),
        ("mise-python", "numpy", false),
        ("mise-ruby", "rails", false),
        ("brew-install", "graphviz", false),
        ("install/brew-install", "graphviz", false),
        ("mise-ruby", "node", false),
        ("mise-node", "project-ruby", false),
        ("yarn-install", "yarn", false),
        ("mise-ruby", "runtime", false),
    ] {
        assert_eq!(
            template_installs(template, requirements.get(requirement).unwrap()),
            installs,
            "{template} for {requirement}"
        );
    }
}
