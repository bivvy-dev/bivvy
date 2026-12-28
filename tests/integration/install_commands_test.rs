//! Tests that bivvy runs the right install command and reacts to its result.
//!
//! The install programs are stand-ins, so these tests don't show that the real
//! installers work.

use bivvy::registry::Registry;
use bivvy::requirements::install_command::template_command;
use bivvy::requirements::installer::GapsOutcome;
use bivvy::requirements::prerequisite::PrerequisiteFailure;
use bivvy::requirements::registry::Platform;

use crate::reuse_project::{one_step, Case, ReuseProject, ALL_CASES, FOLDER_CASES};
use crate::stand_in_tools::{Install, Installed, Machine};

const READY: GapsOutcome = GapsOutcome::Ready { changed: true };

/// A built-in installer, and the stand-ins for the programs it uses.
struct Installer {
    template: &'static str,
    tool: &'static str,
    /// The command that shows whether a tool without a built-in template is installed.
    custom_check: Option<&'static str>,
    platform: Platform,
    /// Where the stand-in installs the program.
    program: &'static str,
    prepare: fn(&Machine, &Installer),
    /// Files in the project, with their content.
    project: &'static [(&'static str, &'static str)],
    calls: &'static [&'static str],
}

fn curl(machine: &Machine, installer: &Installer) {
    machine.curl_that_installs(installer.program);
}

fn brew(machine: &Machine, installer: &Installer) {
    machine.script(
        "homebrew/bin/brew",
        &format!(
            "case \"$1\" in install) @LOG@; {} ;; services) @LOG@ ;; esac",
            machine.installs(installer.program)
        ),
    );
}

fn apt(machine: &Machine, installer: &Installer) {
    machine.script("bin/sudo", "\"$@\"");
    machine.script("bin/systemctl", "@LOG@");
    machine.script(
        "bin/apt-get",
        &format!(
            "@LOG@\ncase \"$1\" in install) {} ;; esac",
            machine.installs(installer.program)
        ),
    );
}

const fn managed(
    template: &'static str,
    tool: &'static str,
    program: &'static str,
    prepare: fn(&Machine, &Installer),
    calls: &'static [&'static str],
) -> Installer {
    Installer {
        template,
        tool,
        custom_check: None,
        platform: Platform::Linux,
        program,
        prepare,
        project: &[],
        calls,
    }
}

const fn custom(
    template: &'static str,
    tool: &'static str,
    check: &'static str,
    program: &'static str,
    prepare: fn(&Machine, &Installer),
    calls: &'static [&'static str],
) -> Installer {
    Installer {
        custom_check: Some(check),
        ..managed(template, tool, program, prepare, calls)
    }
}

/// A language that a version manager installs in the version the project asks for.
const fn language(
    template: &'static str,
    tool: &'static str,
    project: &'static [(&'static str, &'static str)],
    program: &'static str,
    calls: &'static [&'static str],
) -> Installer {
    Installer {
        project,
        ..managed(template, tool, program, version_manager, calls)
    }
}

const fn custom_language(
    template: &'static str,
    tool: &'static str,
    check: &'static str,
    project: &'static [(&'static str, &'static str)],
    program: &'static str,
    calls: &'static [&'static str],
) -> Installer {
    Installer {
        custom_check: Some(check),
        ..language(template, tool, project, program, calls)
    }
}

fn version_manager(machine: &Machine, installer: &Installer) {
    let (manager, _) = installer.template.split_once('-').unwrap();
    machine.version_manager(manager);
}

fn installers() -> Vec<Installer> {
    let mut installers = version_managers();
    installers.extend(other_installers());
    installers
}

fn version_managers() -> Vec<Installer> {
    vec![
        language(
            "mise-ruby",
            "ruby",
            &[("mise.toml", "ruby = \"3.2.2\"\n")],
            "home/.local/share/mise/installs/ruby/3.2.2/bin/ruby",
            &["mise install ruby"],
        ),
        language(
            "mise-node",
            "node",
            &[("mise.toml", "node = \"20.11.1\"\n")],
            "home/.local/share/mise/installs/node/20.11.1/bin/node",
            &["mise install node"],
        ),
        language(
            "mise-python",
            "python",
            &[("mise.toml", "python = \"3.12.1\"\n")],
            "home/.local/share/mise/installs/python/3.12.1/bin/python3",
            &["mise install python"],
        ),
        custom_language(
            "mise-elixir",
            "elixir",
            "elixir --version",
            &[("mise.toml", "erlang = \"27.1\"\nelixir = \"1.18.0\"\n")],
            "home/.local/share/mise/installs/elixir/1.18.0/bin/elixir",
            &["mise install erlang elixir"],
        ),
        custom_language(
            "mise-php",
            "php",
            "php --version",
            &[("mise.toml", "php = \"8.4.1\"\n")],
            "home/.local/share/mise/installs/php/8.4.1/bin/php",
            &["mise install php"],
        ),
        language(
            "rbenv-ruby",
            "ruby",
            &[(".ruby-version", "3.2.2\n")],
            "home/.rbenv/versions/3.2.2/bin/ruby",
            &["rbenv install --skip-existing"],
        ),
        language(
            "pyenv-python",
            "python",
            &[(".python-version", "3.12.1\n")],
            "home/.pyenv/versions/3.12.1/bin/python3",
            &["pyenv install --skip-existing"],
        ),
        language(
            "volta-node",
            "node",
            &[],
            "home/.volta/tools/image/node/8.8.8/bin/node",
            &["volta install node@lts"],
        ),
        language(
            "fnm-node",
            "node",
            &[(".node-version", "20.11.1\n")],
            "home/.local/share/fnm/node-versions/v20.11.1/installation/bin/node",
            &["fnm install"],
        ),
        language(
            "nvm-node",
            "node",
            &[(".nvmrc", "20.11.1\n")],
            "home/.nvm/versions/node/v20.11.1/bin/node",
            &["nvm install"],
        ),
        language(
            "asdf-ruby",
            "ruby",
            &[(".tool-versions", "ruby 3.2.2\n")],
            "home/.asdf/installs/ruby/3.2.2/bin/ruby",
            &["asdf plugin add ruby", "asdf install ruby"],
        ),
        language(
            "asdf-node",
            "node",
            &[(".tool-versions", "nodejs 20.11.1\n")],
            "home/.asdf/installs/nodejs/20.11.1/bin/node",
            &["asdf plugin add nodejs", "asdf install nodejs"],
        ),
        language(
            "asdf-python",
            "python",
            &[(".tool-versions", "python 3.12.1\n")],
            "home/.asdf/installs/python/3.12.1/bin/python3",
            &["asdf plugin add python", "asdf install python"],
        ),
        custom_language(
            "asdf-elixir",
            "elixir",
            "elixir --version",
            &[(".tool-versions", "erlang 27.1\nelixir 1.18.0\n")],
            "home/.asdf/installs/elixir/1.18.0/bin/elixir",
            &[
                "asdf plugin add erlang",
                "asdf plugin add elixir",
                "asdf install erlang",
                "asdf install elixir",
            ],
        ),
        custom_language(
            "asdf-php",
            "php",
            "php --version",
            &[(".tool-versions", "php 8.4.1\n")],
            "home/.asdf/installs/php/8.4.1/bin/php",
            &["asdf plugin add php", "asdf install php"],
        ),
    ]
}

fn other_installers() -> Vec<Installer> {
    vec![
        managed(
            "mise-install",
            "mise",
            "home/.local/bin/mise",
            curl,
            &["curl -fsSL https://mise.run"],
        ),
        managed(
            "brew-install",
            "brew",
            "homebrew/bin/brew",
            curl,
            &["curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh"],
        ),
        managed(
            "rust-install",
            "rust",
            "home/.cargo/bin/rustc",
            curl,
            &["curl --proto =https --tlsv1.2 -sSf https://sh.rustup.rs"],
        ),
        managed(
            "docker-install",
            "docker",
            "bin/docker",
            curl,
            &["curl -fsSL https://get.docker.com"],
        ),
        custom(
            "brew-ruby",
            "ruby",
            "ruby --version",
            "homebrew/bin/ruby",
            brew,
            &["brew install ruby"],
        ),
        custom(
            "brew-node",
            "node",
            "node --version",
            "homebrew/bin/node",
            brew,
            &["brew install node"],
        ),
        custom(
            "brew-python",
            "python",
            "python3 --version",
            "homebrew/bin/python3",
            brew,
            &["brew install python"],
        ),
        custom(
            "brew-elixir",
            "elixir",
            "elixir --version",
            "homebrew/bin/elixir",
            brew,
            &["brew install elixir"],
        ),
        custom(
            "brew-go",
            "go",
            "go version",
            "homebrew/bin/go",
            brew,
            &["brew install go"],
        ),
        custom(
            "brew-php",
            "php",
            "php --version",
            "homebrew/bin/php",
            brew,
            &["brew install php"],
        ),
        managed(
            "postgres-install",
            "postgres",
            "homebrew/opt/postgresql@16/bin/psql",
            brew,
            &[
                "brew install postgresql@16",
                "brew services start postgresql@16",
            ],
        ),
        managed(
            "postgres-install",
            "postgres",
            "bin/psql",
            apt,
            &[
                "apt-get update",
                "apt-get install -y postgresql postgresql-client",
                "systemctl start postgresql",
            ],
        ),
        custom(
            "redis-install",
            "redis",
            "redis-cli --version",
            "homebrew/bin/redis-cli",
            brew,
            &["brew install redis", "brew services start redis"],
        ),
        custom(
            "redis-install",
            "redis",
            "redis-cli --version",
            "bin/redis-cli",
            apt,
            &[
                "apt-get update",
                "apt-get install -y redis-server",
                "systemctl start redis-server",
            ],
        ),
    ]
}

impl Installer {
    fn machine(&self, install: Install) -> Machine {
        let machine = Machine::new(install);
        (self.prepare)(&machine, self);
        for (file, content) in self.project {
            machine.write(&format!("project/{file}"), content);
        }
        machine
    }

    fn run(&self, install: Install) -> (Machine, Installed) {
        self.run_on(self.machine(install))
    }

    fn run_on(&self, machine: Machine) -> (Machine, Installed) {
        let requirements = self.custom_check.map_or("{}".to_string(), |check| {
            format!(
                "{}: {{check: {{type: command_succeeds, command: {check}}}, install_template: {}, install_hint: Get it}}",
                self.tool, self.template
            )
        });
        let installed = machine.install(self.tool, &requirements, self.platform);
        (machine, installed)
    }
}

#[test]
fn each_builtin_install_command_works_in_a_plain_shell() {
    let templates = Registry::new(None).unwrap();
    let broken: Vec<&str> = installers()
        .iter()
        .filter(|installer| {
            let machine = installer.machine(Install::Works);
            let command =
                template_command(&templates, installer.template, installer.platform).unwrap();
            !(machine.runs(&command) && machine.path(installer.program).exists())
        })
        .map(|installer| installer.template)
        .collect();

    assert_eq!(broken, [""; 0]);
}

#[test]
fn each_builtin_installer_provides_its_tool() {
    for installer in installers() {
        let template = installer.template;

        let (machine, installed) = installer.run(Install::Works);

        assert_eq!(installed.outcome, READY, "{template}");
        assert_eq!(installed.calls, installer.calls, "{template}");
        assert_eq!(installed.questions.len(), 1, "{template}");
        assert!(installed.available, "{template}");
        assert_eq!(
            installed.found,
            Some(machine.path(installer.program)),
            "{template}"
        );
    }
}

#[test]
fn each_builtin_installer_reports_a_failed_install() {
    for installer in installers() {
        let (_machine, installed) = installer.run(Install::Fails);

        assert_unmet(&installer, &installed, PrerequisiteFailure::InstallFailed);
        assert!(!installed.calls.is_empty(), "{}", installer.template);
    }
}

#[test]
fn each_builtin_installer_reports_a_tool_that_is_still_missing() {
    for installer in installers() {
        let (_machine, installed) = installer.run(Install::LeavesItMissing);

        assert_unmet(&installer, &installed, PrerequisiteFailure::StillMissing);
        assert_eq!(installed.calls, installer.calls, "{}", installer.template);
    }
}

fn assert_unmet(installer: &Installer, installed: &Installed, failure: PrerequisiteFailure) {
    let template = installer.template;
    let GapsOutcome::Unmet(unmet) = &installed.outcome else {
        panic!(
            "{template}: expected {failure:?}, got {:?}",
            installed.outcome
        );
    };
    assert_eq!(unmet.len(), 1, "{template}");
    assert_eq!(unmet[0].requirement, installer.tool, "{template}");
    assert_eq!(unmet[0].failure, failure, "{template}");
    assert!(!installed.available, "{template}");
}

#[test]
fn question_shows_the_command_that_will_run() {
    for (template, question) in [
        ("mise-ruby", "Install ruby? (mise install ruby)"),
        (
            "rbenv-ruby",
            "Install ruby? (rbenv install --skip-existing)",
        ),
        (
            "mise-install",
            "Install mise? (script=\"$(curl -fsSL https://mise.run)\" && sh -c \"$script\")",
        ),
        (
            "mise-elixir",
            "Install elixir? (mise install erlang elixir)",
        ),
        (
            "postgres-install",
            "Install postgres? (runs the commands above)",
        ),
    ] {
        let installer = installers()
            .into_iter()
            .find(|installer| installer.template == template)
            .unwrap();

        let (_machine, installed) = installer.run(Install::Works);

        assert_eq!(installed.questions, [question]);
    }
}

#[test]
fn failed_download_is_a_failed_install() {
    for template in [
        "mise-install",
        "brew-install",
        "rust-install",
        "docker-install",
    ] {
        let installer = installers()
            .into_iter()
            .find(|installer| installer.template == template)
            .unwrap();
        let machine = Machine::new(Install::Works);
        machine.curl_without_a_connection();

        let (_machine, installed) = installer.run_on(machine);

        assert_unmet(&installer, &installed, PrerequisiteFailure::InstallFailed);
        assert_eq!(installed.calls, installer.calls, "{template}");
    }
}

#[test]
fn missing_version_manager_is_installed_before_the_language() {
    let machine = Machine::new(Install::Works);
    machine.version_manager_at("mise", "manager/mise");
    machine.write(
        "install.sh",
        &format!(
            "mkdir -p \"$HOME/.local/bin\" && cp '{}' \"$HOME/.local/bin/mise\"\n",
            machine.path("manager/mise").display()
        ),
    );
    machine.script(
        "bin/curl",
        &format!("@LOG@\ncat '{}'", machine.path("install.sh").display()),
    );
    machine.write("project/mise.toml", "ruby = \"3.2.2\"\n");

    let installed = machine.install("ruby", "{}", Platform::Linux);

    assert_eq!(installed.outcome, READY);
    assert_eq!(
        installed.calls,
        ["curl -fsSL https://mise.run", "mise install ruby"]
    );
    assert_eq!(
        installed.questions,
        [
            "Install mise, which ruby needs? (script=\"$(curl -fsSL https://mise.run)\" && sh -c \"$script\")",
            "Install ruby? (mise install ruby)"
        ]
    );
    assert!(installed.available);
}

const JOIN_GROUP: &str =
    "join the docker group (sudo usermod -aG docker $USER), then sign out and in again";
const DOCKER_THAT_REFUSES_THE_USER: &str = r#"case "$1" in
  --version) ;;
  *) echo "permission denied while trying to connect to the Docker daemon socket" >&2; exit 1 ;;
esac"#;

fn assert_must_join_the_docker_group(installed: &Installed) {
    let GapsOutcome::Unmet(unmet) = &installed.outcome else {
        panic!("expected docker to be unavailable");
    };
    assert_eq!(unmet.len(), 1);
    assert_eq!(unmet[0].requirement, "docker");
    assert_eq!(unmet[0].failure, PrerequisiteFailure::NotActivated);
    assert_eq!(unmet[0].hint.as_deref(), Some(JOIN_GROUP));
}

#[test]
fn user_outside_the_docker_group_is_told_to_join_it_after_the_install() {
    let machine = Machine::new(Install::Works);
    machine.curl_that_installs("bin/docker");
    machine.script("downloads/docker", DOCKER_THAT_REFUSES_THE_USER);

    let installed = machine.install("docker", "{}", Platform::Linux);

    assert_eq!(installed.calls, ["curl -fsSL https://get.docker.com"]);
    assert_must_join_the_docker_group(&installed);
}

const STOPPED_DOCKER: &str = r#"case "$1" in
  --version) ;;
  *) echo "Cannot connect to the Docker daemon. Is the docker daemon running?" >&2; exit 1 ;;
esac"#;

fn assert_docker_is_stopped(installed: &Installed) {
    let GapsOutcome::Unmet(unmet) = &installed.outcome else {
        panic!("expected docker to be unavailable");
    };
    assert_eq!(unmet.len(), 1);
    assert_eq!(
        unmet[0].message(),
        "Blocked (docker is not running). Next: start Docker Desktop or the docker service, then run bivvy again"
    );
}

#[test]
fn stopped_docker_is_not_installed_again() {
    let machine = Machine::new(Install::Works);
    machine.curl_that_installs("bin/docker");
    machine.script("bin/docker", STOPPED_DOCKER);

    let installed = machine.install("docker", "{}", Platform::Linux);

    assert_eq!(installed.questions, [""; 0]);
    assert_eq!(installed.calls, [""; 0]);
    assert_docker_is_stopped(&installed);
    assert_docker_is_stopped(&machine.provide_without_asking("docker"));
}

#[test]
fn docker_that_is_not_started_by_its_installer_is_reported() {
    let machine = Machine::new(Install::Works);
    machine.curl_that_installs("bin/docker");
    machine.script("downloads/docker", STOPPED_DOCKER);

    let installed = machine.install("docker", "{}", Platform::Linux);

    assert_eq!(installed.calls, ["curl -fsSL https://get.docker.com"]);
    assert_docker_is_stopped(&installed);
}

#[test]
fn services_are_not_offered_without_a_package_manager() {
    for (tool, requirements, hint) in [
        ("postgres", "{}", "Install PostgreSQL client tools"),
        (
            "redis",
            "redis: {check: {type: command_succeeds, command: redis-cli --version}, install_template: redis-install, install_hint: Get Redis}",
            "Get Redis",
        ),
    ] {
        let machine = Machine::new(Install::Works);

        let installed = machine.install(tool, requirements, Platform::Linux);

        let GapsOutcome::Unmet(unmet) = &installed.outcome else {
            panic!("expected {tool} to be missing");
        };
        assert_eq!(unmet[0].failure, PrerequisiteFailure::NoInstaller, "{tool}");
        assert_eq!(unmet[0].hint.as_deref(), Some(hint));
        assert_eq!(installed.questions, [""; 0], "{tool}");
    }
}

#[test]
fn docker_that_refuses_the_user_is_not_installed_again() {
    let machine = Machine::new(Install::Works);
    machine.curl_that_installs("bin/docker");
    machine.script("bin/docker", DOCKER_THAT_REFUSES_THE_USER);

    let installed = machine.install("docker", "{}", Platform::Linux);

    assert!(installed.questions.is_empty());
    assert!(installed.calls.is_empty());
    assert_must_join_the_docker_group(&installed);
}

#[test]
fn docker_is_not_offered_where_bivvy_can_not_install_it() {
    for platform in [Platform::MacOS, Platform::Windows] {
        let machine = Machine::new(Install::Works);
        machine.curl_that_installs("bin/docker");

        let installed = machine.install("docker", "{}", platform);

        let GapsOutcome::Unmet(unmet) = &installed.outcome else {
            panic!("expected docker to be missing on {platform:?}");
        };
        assert_eq!(unmet[0].failure, PrerequisiteFailure::NoInstaller);
        assert!(installed.questions.is_empty());
        assert!(installed.calls.is_empty());
    }
}

const HINT: &str = "touch '{outside}hint-ran'";
const INSTALL: &str = "install_command: \"touch '{outside}installed'\"";

fn graphviz(fields: &str) -> String {
    let requirement = format!(
        "requirements:\n  graphviz:\n    check: {{type: file_exists, path: \"{{outside}}graphviz\"}}\n    install_hint: \"{HINT}\"\n    {fields}\n"
    );
    requirement + &one_step("build", "command: \"{count:build}\"\nrequires: [graphviz]")
}

fn shown_hint(project: &ReuseProject) -> String {
    HINT.replace("{outside}", project.outside("").to_str().unwrap())
}

fn assert_nothing_ran(project: &ReuseProject, case: Case) {
    assert!(!project.outside("installed").exists(), "{case:?}");
    assert!(!project.outside("hint-ran").exists(), "{case:?}");
    assert_eq!(project.count("build"), 0, "{case:?}");
}

#[test]
fn custom_install_command_blocks_when_nobody_can_be_asked() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &graphviz(INSTALL));

        let report = project.run(&[]);

        assert_eq!(report.exit_code, Some(6), "{case:?}");
        assert_eq!(
            report.reason("build"),
            format!(
                "Blocked (graphviz is missing: nobody can be asked about installing it). Next: run bivvy in a terminal without --non-interactive. Install hint: {}",
                shown_hint(&project)
            ),
            "{case:?}"
        );
        assert_nothing_ran(&project, case);
    }
}

#[test]
fn unusable_template_blocks_and_explains_the_migration() {
    for case in ALL_CASES {
        let project = ReuseProject::new(case, "", &graphviz("install_template: no-such-template"));

        let report = project.run(&[]);

        assert_eq!(report.exit_code, Some(6), "{case:?}");
        assert_eq!(
            report.reason("build"),
            format!(
                "Blocked (graphviz is missing: bivvy can't install it). Next: {} (bivvy only shows install_hint: set install_command for graphviz under requirements to have bivvy install it), then run bivvy again",
                shown_hint(&project)
            ),
            "{case:?}"
        );
        assert_nothing_ran(&project, case);
    }
}

#[test]
fn lint_explains_the_migration_of_an_install_hint() {
    let case = FOLDER_CASES[0];
    let project = ReuseProject::new(case, "", &graphviz("install_template: no-such-template"));

    let (exit_code, printed) = project.bivvy(&["lint"]);

    assert_eq!(exit_code, Some(0), "{printed}");
    assert!(printed.contains("unusable-install-template"), "{printed}");
    assert!(
        printed.contains(
            "Requirement 'graphviz' has an install template that doesn't exist: 'no-such-template'"
        ),
        "{printed}"
    );

    project.configure("", &graphviz(INSTALL));
    let (exit_code, printed) = project.bivvy(&["lint"]);
    assert_eq!(exit_code, Some(0), "{printed}");
    assert!(!printed.contains("graphviz"), "{printed}");
    assert_nothing_ran(&project, case);
}
