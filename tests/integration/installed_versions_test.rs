//! Tests that bivvy installs the version that the project asks for.
//!
//! The version managers are stand-ins that read the same version files as the real ones.

use bivvy::requirements::installer::GapsOutcome;
use bivvy::requirements::prerequisite::PrerequisiteFailure;
use bivvy::requirements::registry::Platform;

use crate::stand_in_tools::{Install, Installed, Machine};

const MISE_SETTING: &str = "MISE_IDIOMATIC_VERSION_FILE_ENABLE_TOOLS";
const MISE_RUBY: &str = "home/.local/share/mise/installs/ruby";
const MISE_NODE: &str = "home/.local/share/mise/installs/node";
const VOLTA_NODE: &str = "home/.volta/tools/image/node";
const NVM_NODE: &str = "home/.nvm/versions/node";

fn machine_with(manager: &str, files: &[(&str, &str)]) -> Machine {
    let machine = Machine::new(Install::Works);
    machine.version_manager(manager);
    for (file, content) in files {
        machine.write(&format!("project/{file}"), content);
    }
    machine
}

fn install_question(tool: &str, manager: &str, command: &str) -> String {
    let effect = match manager {
        "volta" => "This also changes Volta's default Node version. ",
        _ => "",
    };
    format!("Install {tool}? {effect}({command})")
}

fn assert_installed(machine: &Machine, installed: &Installed, program: &str, question: &str) {
    assert_eq!(installed.questions, [question]);
    assert_eq!(
        installed.outcome,
        GapsOutcome::Ready { changed: true },
        "{question}"
    );
    assert!(installed.available, "{question}");
    assert_eq!(installed.found, Some(machine.path(program)), "{question}");
}

#[test]
fn stand_in_managers_behave_like_the_real_ones() {
    let mise = format!("{MISE_SETTING}=ruby mise");
    let nvm = ". \"$HOME/.nvm/nvm.sh\" --no-use; nvm";
    for (manager, files, commands) in [
        (
            "mise",
            vec![(".ruby-version", "3.2.2\n")],
            vec![
                (format!("{mise} which ruby"), false),
                (format!("{mise} install ruby"), true),
                (format!("{mise} which ruby"), true),
                ("mise which ruby".to_string(), false),
                ("mise which ruby --tool=ruby@3.2.2".to_string(), true),
                ("mise which ruby --tool=ruby@latest".to_string(), false),
                ("mise install ruby".to_string(), true),
                ("mise which ruby --tool=ruby@latest".to_string(), true),
                ("mise where ruby".to_string(), true),
                ("mise which ruby".to_string(), false),
            ],
        ),
        (
            "rbenv",
            vec![],
            vec![("rbenv install --skip-existing".to_string(), false)],
        ),
        (
            "pyenv",
            vec![(".python-version", "3.12.1\n")],
            vec![
                ("pyenv which python3".to_string(), false),
                ("pyenv install --skip-existing".to_string(), true),
                ("pyenv which python3".to_string(), true),
            ],
        ),
        (
            "fnm",
            vec![(".node-version", "20.11.1\n")],
            vec![
                ("fnm install".to_string(), true),
                ("fnm which node".to_string(), false),
                ("fnm exec -- node".to_string(), true),
                ("fnm exec --using=22.1.0 -- node".to_string(), false),
            ],
        ),
        ("fnm", vec![], vec![("fnm install".to_string(), false)]),
        (
            "nvm",
            vec![(".node-version", "20.11.1\n")],
            vec![
                ("nvm install node".to_string(), false),
                (format!("{nvm} install"), false),
                (format!("{nvm} install 20.11.1"), true),
                (format!("{nvm} which 20.11.1"), true),
                (format!("{nvm} which"), false),
            ],
        ),
        (
            "volta",
            vec![],
            vec![
                ("volta which node".to_string(), false),
                ("volta install node@20.11.1".to_string(), true),
                ("volta which node".to_string(), true),
            ],
        ),
        (
            "asdf",
            vec![(".tool-versions", "erlang 27.1\nelixir 1.18.0\n")],
            vec![
                ("asdf install ruby".to_string(), false),
                ("asdf install elixir".to_string(), true),
                ("asdf which elixir".to_string(), true),
                ("\"$(asdf which elixir)\"".to_string(), false),
            ],
        ),
    ] {
        let machine = machine_with(manager, &files);
        for (command, works) in commands {
            assert_eq!(machine.runs(&command), works, "{command}");
        }
    }
}

#[test]
fn installed_version_is_the_one_the_project_asks_for() {
    for (tool, manager, file, content, program, command) in [
        (
            "ruby",
            "mise",
            ".ruby-version",
            "3.2.2\n",
            format!("{MISE_RUBY}/3.2.2/bin/ruby"),
            format!("{MISE_SETTING}=ruby mise install ruby"),
        ),
        (
            "node",
            "mise",
            ".node-version",
            "20.11.1\n",
            format!("{MISE_NODE}/20.11.1/bin/node"),
            format!("{MISE_SETTING}=node mise install node"),
        ),
        (
            "node",
            "mise",
            ".nvmrc",
            "20.11.1\n",
            format!("{MISE_NODE}/20.11.1/bin/node"),
            format!("{MISE_SETTING}=node mise install node"),
        ),
        (
            "python",
            "mise",
            ".python-version",
            "3.12.1\n",
            "home/.local/share/mise/installs/python/3.12.1/bin/python3".to_string(),
            format!("{MISE_SETTING}=python mise install python"),
        ),
        (
            "ruby",
            "mise",
            ".tool-versions",
            "ruby 3.2.2\n",
            format!("{MISE_RUBY}/3.2.2/bin/ruby"),
            "mise install ruby".to_string(),
        ),
        (
            "node",
            "volta",
            ".node-version",
            "20.11.1\n",
            format!("{VOLTA_NODE}/20.11.1/bin/node"),
            "volta install node@20.11.1".to_string(),
        ),
        (
            "node",
            "volta",
            ".nvmrc",
            "v20.11.1\n",
            format!("{VOLTA_NODE}/20.11.1/bin/node"),
            "volta install node@20.11.1".to_string(),
        ),
        (
            "node",
            "volta",
            "package.json",
            "{\"volta\": {\"node\": \"20.11.1\"}}\n",
            format!("{VOLTA_NODE}/20.11.1/bin/node"),
            "volta install node@20.11.1".to_string(),
        ),
        (
            "node",
            "nvm",
            ".node-version",
            "20.11.1\n",
            format!("{NVM_NODE}/v20.11.1/bin/node"),
            ". \"${NVM_DIR:-$HOME/.nvm}/nvm.sh\" --no-use; nvm install 20.11.1".to_string(),
        ),
    ] {
        let machine = machine_with(manager, &[(file, content)]);

        let installed = machine.install(tool, "{}", Platform::Linux);

        let question = install_question(tool, manager, &command);
        assert_installed(&machine, &installed, &program, &question);
    }
}

#[test]
fn mise_that_already_reads_the_version_file_keeps_its_settings() {
    let program = format!("{MISE_RUBY}/3.2.2/bin/ruby");
    let files = [(".ruby-version", "3.2.2\n")];

    let mut in_the_environment = machine_with("mise", &files);
    in_the_environment.set_var(MISE_SETTING, "ruby");
    let in_the_config = machine_with("mise", &files);
    in_the_config.write("home/.config/mise-enabled", "[\"node\", \"ruby\"]\n");

    for machine in [in_the_environment, in_the_config] {
        let installed = machine.install("ruby", "{}", Platform::Linux);

        let question = "Install ruby? (mise install ruby)";
        assert_installed(&machine, &installed, &program, question);
    }
}

#[test]
fn mise_reads_the_version_file_of_a_tool_missing_from_its_settings() {
    let machine = machine_with("mise", &[(".ruby-version", "3.2.2\n")]);
    machine.write("home/.config/mise-enabled", "[\"node\"]\n");

    let installed = machine.install("ruby", "{}", Platform::Linux);

    assert_installed(
        &machine,
        &installed,
        &format!("{MISE_RUBY}/3.2.2/bin/ruby"),
        &format!("Install ruby? ({MISE_SETTING}=ruby mise install ruby)"),
    );
}

#[test]
fn question_names_the_version_when_the_project_sets_none() {
    for (tool, manager, program, command) in [
        (
            "ruby",
            "mise",
            format!("{MISE_RUBY}/9.9.9/bin/ruby"),
            "mise install ruby@latest",
        ),
        (
            "node",
            "volta",
            format!("{VOLTA_NODE}/8.8.8/bin/node"),
            "volta install node@lts",
        ),
        (
            "node",
            "nvm",
            format!("{NVM_NODE}/v9.9.9/bin/node"),
            ". \"${NVM_DIR:-$HOME/.nvm}/nvm.sh\" --no-use; nvm install node",
        ),
    ] {
        let machine = machine_with(manager, &[]);

        let installed = machine.install(tool, "{}", Platform::Linux);

        let question = install_question(tool, manager, command);
        assert_installed(&machine, &installed, &program, &question);
        assert_eq!(machine.project_files(), [""; 0], "{command}");
        assert!(!machine.path("home/.config").exists(), "{command}");
    }
}

#[test]
fn elixir_without_a_version_installs_the_latest_erlang_too() {
    let machine = machine_with("mise", &[]);

    let installed = machine.install(
        "elixir",
        "elixir: {check: {type: command_succeeds, command: elixir --version}, install_template: mise-elixir}",
        Platform::Linux,
    );

    assert_installed(
        &machine,
        &installed,
        "home/.local/share/mise/installs/elixir/9.9.9/bin/elixir",
        "Install elixir? (mise install erlang@latest elixir@latest)",
    );
}

#[test]
fn manager_without_a_version_to_install_makes_no_offer() {
    for (tool, manager, version_file) in [
        ("ruby", "rbenv", ".ruby-version"),
        ("python", "pyenv", ".python-version"),
        ("node", "fnm", ".node-version"),
        ("ruby", "asdf", ".tool-versions"),
    ] {
        let machine = machine_with(manager, &[]);

        let installed = machine.install(tool, "{}", Platform::Linux);

        let GapsOutcome::Unmet(unmet) = &installed.outcome else {
            panic!("expected {tool} to be missing with {manager}");
        };
        assert_eq!(
            unmet[0].failure,
            PrerequisiteFailure::NoInstaller,
            "{manager}"
        );
        assert_eq!(
            unmet[0].hint.as_deref(),
            Some(format!("set the {tool} version for {manager} in {version_file}").as_str())
        );
        assert!(installed.questions.is_empty(), "{manager}");
        assert!(installed.calls.is_empty(), "{manager}");
    }
}

#[test]
fn rbenv_without_a_version_file_leaves_the_install_to_mise() {
    let machine = machine_with("mise", &[("mise.toml", "ruby = \"3.2.2\"\n")]);
    machine.version_manager("rbenv");

    let installed = machine.install("ruby", "{}", Platform::Linux);

    assert_eq!(installed.calls, ["mise install ruby"]);
    assert_installed(
        &machine,
        &installed,
        &format!("{MISE_RUBY}/3.2.2/bin/ruby"),
        "Install ruby? (mise install ruby)",
    );
}

fn machine_with_a_system_ruby(install: Install) -> Machine {
    let machine = Machine::new(install);
    machine.version_manager("mise");
    machine.write("project/mise.toml", "ruby = \"3.2.2\"\n");
    machine.script("usr/bin/ruby", "exit 0");
    machine
}

#[test]
fn managed_version_replaces_the_system_version() {
    let machine = machine_with_a_system_ruby(Install::Works);

    let installed = machine.install("ruby", "{}", Platform::Linux);

    assert_installed(
        &machine,
        &installed,
        &format!("{MISE_RUBY}/3.2.2/bin/ruby"),
        "Install a managed version of ruby? (mise install ruby)",
    );
}

#[test]
fn managed_version_that_is_already_there_is_activated() {
    for (tool, manager, files, install, program) in [
        (
            "ruby",
            "rbenv",
            vec![(".ruby-version", "3.2.2\n")],
            "rbenv install --skip-existing",
            "home/.rbenv/versions/3.2.2/bin/ruby".to_string(),
        ),
        (
            "ruby",
            "mise",
            vec![("mise.toml", "ruby = \"3.2.2\"\n")],
            "mise install ruby",
            format!("{MISE_RUBY}/3.2.2/bin/ruby"),
        ),
        (
            "node",
            "volta",
            vec![(".node-version", "20\n")],
            "volta install node@20.11.1",
            format!("{VOLTA_NODE}/20.11.1/bin/node"),
        ),
    ] {
        let machine = machine_with(manager, &files);
        machine.script(&format!("usr/bin/{tool}"), "exit 0");
        assert!(machine.runs(install));
        let earlier_calls = [install];

        let installed = machine.install(tool, "{}", Platform::Linux);

        let program = machine.path(&program);
        assert_eq!(
            installed.questions,
            [format!(
                "Use the managed version of {tool} that {manager} already has? ({})",
                program.parent().unwrap().display()
            )]
        );
        assert_eq!(installed.outcome, GapsOutcome::Ready { changed: true });
        assert_eq!(installed.calls, earlier_calls, "{manager}");
        assert_eq!(installed.found, Some(program));
        assert!(installed.available);
    }
}

#[test]
fn installed_version_is_activated_without_a_question_or_a_network() {
    for (tool, manager, files, install, program) in [
        (
            "ruby",
            "mise",
            vec![("mise.toml", "ruby = \"3.2.2\"\n")],
            "mise install ruby",
            format!("{MISE_RUBY}/3.2.2/bin/ruby"),
        ),
        (
            "node",
            "fnm",
            vec![(".node-version", "20.11.1\n")],
            "fnm install",
            "home/.local/share/fnm/node-versions/v20.11.1/installation/bin/node".to_string(),
        ),
        (
            "ruby",
            "asdf",
            vec![(".tool-versions", "ruby 3.2.2\n")],
            "asdf install ruby",
            "home/.asdf/installs/ruby/3.2.2/bin/ruby".to_string(),
        ),
        (
            "node",
            "nvm",
            vec![(".nvmrc", "20.11.1\n")],
            ". \"$HOME/.nvm/nvm.sh\" --no-use; nvm install",
            format!("{NVM_NODE}/v20.11.1/bin/node"),
        ),
    ] {
        let mut machine = machine_with(manager, &files);
        assert!(machine.runs(install), "{manager}");
        machine.has_network = false;

        for installed in [
            machine.install(tool, "{}", Platform::Linux),
            machine.provide_without_asking(tool),
        ] {
            assert_eq!(installed.questions, [""; 0], "{manager}");
            assert_eq!(
                installed.outcome,
                GapsOutcome::Ready { changed: true },
                "{manager}"
            );
            assert_eq!(installed.calls.len(), 1, "{manager}");
            assert_eq!(installed.found, Some(machine.path(&program)), "{manager}");
            assert!(installed.available, "{manager}");
        }
    }
}

#[test]
fn managed_version_behind_the_system_version_on_the_path_is_activated() {
    let mut machine = machine_with("rbenv", &[(".ruby-version", "3.2.2\n")]);
    machine.script("usr/bin/ruby", "exit 0");
    assert!(machine.runs("rbenv install --skip-existing"));
    let managed = machine.path("home/.rbenv/versions/3.2.2/bin/ruby");
    machine.last_on_path = vec![managed.parent().unwrap().to_path_buf()];

    let installed = machine.install("ruby", "{}", Platform::Linux);

    assert_eq!(
        installed.questions,
        [format!(
            "Use the managed version of ruby that rbenv already has? ({})",
            managed.parent().unwrap().display()
        )]
    );
    assert_eq!(installed.outcome, GapsOutcome::Ready { changed: true });
    assert_eq!(installed.found, Some(managed));
}

#[test]
fn system_version_is_used_with_a_hint_when_the_manager_has_no_version() {
    let machine = machine_with("rbenv", &[]);
    machine.script("usr/bin/ruby", "exit 0");

    let installed = machine.install("ruby", "{}", Platform::Linux);

    assert_eq!(installed.outcome, GapsOutcome::Ready { changed: false });
    assert_eq!(installed.questions, [""; 0]);
    assert_eq!(
        installed.warnings.last().unwrap(),
        "bivvy can't install a managed version of ruby. To change that, set the ruby version for rbenv in .ruby-version."
    );
}

#[test]
fn version_file_can_not_add_commands() {
    let machine = machine_with("nvm", &[(".node-version", "$(touch x);touch y\n")]);

    let installed = machine.install("node", "{}", Platform::Linux);

    assert_eq!(
        installed.questions,
        ["Install node? (. \"${NVM_DIR:-$HOME/.nvm}/nvm.sh\" --no-use; nvm install '$(touch x);touch y')"]
    );
    assert_eq!(installed.calls, ["nvm install $(touch x);touch y"]);
    assert_eq!(machine.project_files(), [".node-version"]);
}

#[test]
fn project_variables_do_not_change_a_built_in_installer() {
    let mut machine = machine_with("nvm", &[(".nvmrc", "20.11.1\n")]);
    let elsewhere = machine.path("elsewhere").display().to_string();
    machine.project_vars = [("NVM_DIR".to_string(), elsewhere)].into();

    let installed = machine.install("node", "{}", Platform::Linux);

    assert_eq!(installed.outcome, GapsOutcome::Ready { changed: true });
    assert_eq!(
        installed.found,
        Some(machine.path(&format!("{NVM_NODE}/v20.11.1/bin/node")))
    );
}

#[test]
fn managed_version_the_project_does_not_ask_for_is_not_offered() {
    let machine = machine_with("volta", &[(".node-version", "20.11.1\n")]);
    machine.script("usr/bin/node", "exit 0");
    assert!(machine.runs("volta install node@22.1.0"));

    let installed = machine.install("node", "{}", Platform::Linux);

    assert_installed(
        &machine,
        &installed,
        &format!("{VOLTA_NODE}/20.11.1/bin/node"),
        "Install a managed version of node? This also changes Volta's default Node version. (volta install node@20.11.1)",
    );
}

#[test]
fn system_version_found_again_is_not_a_managed_install() {
    for (install, problem) in [
        (Install::Fails, "The managed install of ruby failed."),
        (
            Install::LeavesItMissing,
            "The managed install of ruby finished, but bivvy can't find that version.",
        ),
    ] {
        let machine = machine_with_a_system_ruby(install);

        let installed = machine.install("ruby", "{}", Platform::Linux);

        let system = machine.path("usr/bin/ruby");
        assert_eq!(installed.outcome, GapsOutcome::Ready { changed: false });
        assert_eq!(installed.calls, ["mise install ruby"]);
        assert_eq!(
            installed.warnings.last().unwrap(),
            &format!(
                "{problem} Using the system version at {}.",
                system.display()
            )
        );
        assert_eq!(installed.found, Some(system));
        assert!(!installed.available, "{install:?}");
    }
}

#[test]
fn manager_that_only_answers_after_the_install_provides_the_tool() {
    let machine = Machine::new(Install::Works);
    machine.write("project/.python-version", "3.12.1\n");
    machine.version_manager_at("pyenv", "real/pyenv");
    machine.script(
        "bin/pyenv",
        &format!(
            "if [ \"$1\" = which ] && [ ! -d \"$HOME/.pyenv/versions\" ]; then exec /bin/sleep 60; fi\nexec '{}' \"$@\"",
            machine.path("real/pyenv").display()
        ),
    );

    let installed = machine.install("python", "{}", Platform::Linux);

    assert_installed(
        &machine,
        &installed,
        "home/.pyenv/versions/3.12.1/bin/python3",
        "Install python? (pyenv install --skip-existing)",
    );
}
