use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;

use crate::registry::Registry;
use crate::requirements::checker::GapChecker;
use crate::requirements::install_command::template_command;
use crate::requirements::installer::{handle_gaps, GapsOutcome, InstallerContext};
use crate::requirements::prerequisite::{PrerequisiteFailure, UnmetRequirement};
use crate::requirements::probe::{EnvironmentProbe, ProbeEnvironment};
use crate::requirements::registry::{Platform, Requirement, RequirementCheck, RequirementRegistry};
use crate::requirements::status::{GapResult, RequirementStatus};
use crate::ui::MockUI;

const READY_AND_CHANGED: GapsOutcome = GapsOutcome::Ready { changed: true };
const READY: GapsOutcome = GapsOutcome::Ready { changed: false };

/// A project whose tools are files in its folder. The install command `add NAME`
/// creates the file NAME, `pretend` succeeds without creating one, and all others fail.
struct ToolFolder {
    temp: TempDir,
    registry: RequirementRegistry,
    commands: Arc<Mutex<Vec<String>>>,
    network: bool,
}

struct Handled {
    outcome: GapsOutcome,
    ui: MockUI,
    commands: Vec<String>,
}

impl ToolFolder {
    fn new(requirements: &str) -> Self {
        Self {
            temp: TempDir::new().unwrap(),
            registry: RequirementRegistry::new()
                .with_custom(&serde_yaml::from_str(requirements).unwrap()),
            commands: Arc::default(),
            network: true,
        }
    }

    /// Create a folder in which `tool` needs `base`, and both have an install template.
    fn with_a_tool_that_needs_a_base() -> Self {
        let mut folder = Self::new("{}");
        for (name, depends_on) in [("base", vec![]), ("tool", vec!["base".to_string()])] {
            folder.registry.insert(
                name.to_string(),
                Requirement {
                    name: name.to_string(),
                    checks: vec![RequirementCheck::FileExists(name.to_string())],
                    install_template: Some(format!("add-{name}")),
                    install_hint: Some(format!("Get {name}")),
                    depends_on,
                    install_requires: None,
                },
            );
        }
        folder
    }

    fn context(&self, resolve: fn(&str) -> Option<String>) -> InstallerContext {
        let folder = self.temp.path().to_path_buf();
        let commands = self.commands.clone();
        let network = self.network;
        let run = Arc::new(move |command: &str| {
            commands.lock().unwrap().push(command.to_string());
            match command.split_once(' ') {
                Some(("add", tool)) => fs::write(folder.join(tool), "").is_ok(),
                _ => command == "pretend",
            }
        });
        let run_project_command = Arc::clone(&run);
        InstallerContext {
            run_command: Box::new(move |command| run(command)),
            run_project_command: Box::new(move |command| run_project_command(command)),
            check_network: Box::new(move || network),
            prepend_path: Box::new(|_| {}),
            resolve_install_command: Box::new(resolve),
            mask_secrets: Box::new(|text| text.replace("fake-token-value", "***")),
        }
    }

    fn handle_with(
        &self,
        tool: &str,
        status: Option<RequirementStatus>,
        answers: &[(&str, &str)],
        resolve: fn(&str) -> Option<String>,
        interactive: bool,
    ) -> Handled {
        let probe = EnvironmentProbe::for_environment(ProbeEnvironment::default());
        let mut checker = GapChecker::new(&self.registry, &probe, self.temp.path());
        let gaps = [GapResult {
            requirement: tool.to_string(),
            status: status.unwrap_or_else(|| checker.check_one(tool)),
        }];
        let mut ui = MockUI::new();
        ui.set_interactive(interactive);
        for (key, answer) in answers {
            ui.set_prompt_response(key, answer);
        }
        let outcome = handle_gaps(
            &gaps,
            &mut checker,
            &mut ui,
            interactive,
            &self.context(resolve),
        );
        Handled {
            outcome: outcome.unwrap(),
            ui,
            commands: self.commands.lock().unwrap().clone(),
        }
    }

    /// Handle a missing tool. All questions have the default answer yes.
    fn handle(&self, tool: &str) -> Handled {
        self.handle_with(tool, None, &[], add_the_tool, true)
    }

    /// Handle a tool of which only a system version is installed, and answer yes.
    fn handle_system_version(&self, tool: &str, template: Option<&str>) -> Handled {
        let status = RequirementStatus::SystemOnly {
            path: PathBuf::from("/usr/bin").join(tool),
            install_template: template.map(str::to_string),
            warning: format!("System {tool} detected"),
        };
        let key = format!("managed_install_{tool}");
        self.handle_with(tool, Some(status), &[(&key, "yes")], add_the_tool, true)
    }
}

fn add_the_tool(template: &str) -> Option<String> {
    match template {
        "pretend" => Some("pretend".to_string()),
        "broken" => Some("fail".to_string()),
        template => template
            .strip_prefix("add-")
            .map(|tool| format!("add {tool}")),
    }
}

fn builtin_command(template: &str) -> Option<String> {
    template_command(&Registry::new(None).unwrap(), template, Platform::Linux)
}

fn unmet(requirement: &str, failure: PrerequisiteFailure, hint: &str) -> GapsOutcome {
    GapsOutcome::Unmet(vec![UnmetRequirement {
        requirement: requirement.to_string(),
        failure,
        hint: Some(hint.to_string()),
    }])
}

fn demo(fields: &str) -> ToolFolder {
    ToolFolder::new(&format!(
        "demo: {{check: {{type: file_exists, path: demo}}, install_hint: Get demo, {fields}}}"
    ))
}

impl Handled {
    fn assert_nothing_offered(&self) {
        assert_eq!(self.ui.prompts_shown(), [""; 0]);
        assert_eq!(self.commands, [""; 0]);
    }
}

#[test]
fn custom_install_command_runs() {
    let handled = demo("install_command: add demo").handle("demo");

    assert_eq!(handled.outcome, READY_AND_CHANGED);
    assert_eq!(handled.commands, ["add demo"]);
    assert_eq!(handled.ui.prompts_shown(), ["install_demo"]);
    assert_eq!(handled.ui.questions_shown(), ["Install demo? (add demo)"]);
}

#[test]
fn install_command_is_used_instead_of_the_template() {
    let handled = demo("install_command: add demo, install_template: broken").handle("demo");

    assert_eq!(handled.outcome, READY_AND_CHANGED);
    assert_eq!(handled.commands, ["add demo"]);
}

#[test]
fn template_command_runs_without_an_install_command() {
    for fields in [
        "install_template: add-demo",
        "install_template: add-demo, install_command: \" \"",
    ] {
        let handled = demo(fields).handle("demo");

        assert_eq!(handled.outcome, READY_AND_CHANGED, "{fields}");
        assert_eq!(handled.commands, ["add demo"], "{fields}");
        assert_eq!(handled.ui.questions_shown(), ["Install demo? (add demo)"]);
    }
}

#[test]
fn hint_text_is_never_run() {
    for (fields, commands) in [
        ("install_template: broken", vec!["fail"]),
        ("install_template: pretend", vec!["pretend"]),
        ("install_command: pretend", vec!["pretend"]),
        ("install_template: unknown", vec![]),
        ("", vec![]),
    ] {
        let folder = ToolFolder::new(&format!(
            "demo: {{check: {{type: file_exists, path: demo}}, install_hint: add demo, {fields}}}"
        ));

        assert_eq!(folder.handle("demo").commands, commands, "{fields}");
        assert!(!folder.temp.path().join("demo").exists(), "{fields}");
    }
}

#[test]
fn prerequisite_installer_runs_first() {
    let handled = ToolFolder::with_a_tool_that_needs_a_base().handle("tool");

    assert_eq!(handled.outcome, READY_AND_CHANGED);
    assert_eq!(handled.commands, ["add base", "add tool"]);
    assert_eq!(
        handled.ui.questions_shown(),
        [
            "Install base, which tool needs? (add base)",
            "Install tool? (add tool)"
        ]
    );
}

#[test]
fn prerequisite_that_is_available_is_not_installed_again() {
    let folder = ToolFolder::with_a_tool_that_needs_a_base();
    fs::write(folder.temp.path().join("base"), "").unwrap();

    let handled = folder.handle("tool");

    assert_eq!(handled.outcome, READY_AND_CHANGED);
    assert_eq!(handled.commands, ["add tool"]);
}

#[test]
fn prerequisite_that_can_not_be_installed_stops_the_install() {
    let hint = "Get base (tool needs base)";
    for (resolve, failure, commands) in [
        (
            (|_| Some("fail".to_string())) as fn(&str) -> Option<String>,
            PrerequisiteFailure::InstallFailed,
            vec!["fail"],
        ),
        (
            |_| Some("pretend".to_string()),
            PrerequisiteFailure::StillMissing,
            vec!["pretend"],
        ),
        (
            |template| (template == "add-tool").then(|| "add tool".to_string()),
            PrerequisiteFailure::NoInstaller,
            vec![],
        ),
    ] {
        let folder = ToolFolder::with_a_tool_that_needs_a_base();

        let handled = folder.handle_with("tool", None, &[], resolve, true);

        assert_eq!(handled.outcome, unmet("base", failure, hint));
        assert_eq!(handled.commands, commands, "{failure:?}");
        assert!(!handled
            .ui
            .prompts_shown()
            .contains(&"install_tool".to_string()));
    }
}

#[test]
fn tool_not_found_after_install_is_still_missing() {
    let handled = demo("install_command: pretend").handle("demo");

    assert_eq!(
        handled.outcome,
        unmet("demo", PrerequisiteFailure::StillMissing, "Get demo")
    );
    assert_eq!(handled.commands, ["pretend"]);
}

#[test]
fn failed_install_command_is_reported() {
    let handled = demo("install_command: fail").handle("demo");

    assert_eq!(
        handled.outcome,
        unmet("demo", PrerequisiteFailure::InstallFailed, "Get demo")
    );
}

#[test]
fn unsupported_platform_makes_no_offer() {
    let mut folder = ToolFolder::with_a_tool_that_needs_a_base();
    for network in [true, false] {
        folder.network = network;
        for interactive in [true, false] {
            let handled = folder.handle_with("base", None, &[], |_| None, interactive);

            assert_eq!(
                handled.outcome,
                unmet("base", PrerequisiteFailure::NoInstaller, "Get base")
            );
            handled.assert_nothing_offered();
        }
    }
}

#[test]
fn template_that_installs_another_tool_makes_no_offer() {
    let folder = ToolFolder::new(
        "graphviz: {check: {type: command_succeeds, command: dot -V}, install_template: brew-install, install_hint: get graphviz}",
    );

    let handled = folder.handle_with("graphviz", None, &[], builtin_command, true);

    assert_eq!(
        handled.outcome,
        unmet(
            "graphviz",
            PrerequisiteFailure::NoInstaller,
            "get graphviz (bivvy only shows install_hint: set install_command for graphviz under requirements to have bivvy install it)"
        )
    );
    handled.assert_nothing_offered();
}

#[test]
fn legacy_hint_only_custom_installer_reports_actionable_migration() {
    let migration = "set install_command for demo under requirements to have bivvy install it";
    for (install_hint, expected) in [
        (
            "install_hint: add demo, ",
            format!("add demo (bivvy only shows install_hint: {migration})"),
        ),
        ("", migration.to_string()),
    ] {
        for interactive in [true, false] {
            let folder = ToolFolder::new(&format!(
                "demo: {{check: {{type: file_exists, path: demo}}, {install_hint}install_template: unknown}}"
            ));

            let handled = folder.handle_with("demo", None, &[], add_the_tool, interactive);

            assert_eq!(
                handled.outcome,
                unmet("demo", PrerequisiteFailure::NoInstaller, &expected)
            );
            handled.assert_nothing_offered();
        }
    }
}

#[test]
fn hint_without_a_template_is_shown_as_written() {
    let handled = demo("").handle("demo");

    assert_eq!(
        handled.outcome,
        unmet("demo", PrerequisiteFailure::NoInstaller, "Get demo")
    );
    handled.assert_nothing_offered();
}

#[test]
fn install_command_is_not_offered_when_nobody_can_be_asked() {
    for network in [true, false] {
        let mut folder = demo("install_command: add demo");
        folder.network = network;

        let handled = folder.handle_with("demo", None, &[], add_the_tool, false);

        assert_eq!(
            handled.outcome,
            unmet(
                "demo",
                PrerequisiteFailure::MissingNonInteractive,
                "Get demo"
            ),
            "network: {network}"
        );
        handled.assert_nothing_offered();
    }
}

#[test]
fn install_command_is_not_offered_without_a_network() {
    let mut folder = demo("install_command: add demo");
    folder.network = false;

    let handled = folder.handle("demo");

    assert_eq!(
        handled.outcome,
        unmet("demo", PrerequisiteFailure::NoNetwork, "Get demo")
    );
    handled.assert_nothing_offered();
}

#[test]
fn question_masks_secret_values_but_the_command_gets_them() {
    let handled = demo("install_command: get --token fake-token-value").handle("demo");

    assert_eq!(
        handled.ui.questions_shown(),
        ["Install demo? (get --token ***)"]
    );
    assert_eq!(handled.commands, ["get --token fake-token-value"]);
}

#[test]
fn characters_that_can_hide_a_part_of_the_command_are_shown() {
    let hidden = "add demo; get x\u{1b}[2K\rget \u{202e}y\u{200b}\u{3164}\u{2800}\u{e0041}";
    let folder = ToolFolder::new(&format!(
        "demo: {{check: {{type: file_exists, path: demo}}, install_command: {}}}",
        serde_json::to_string(hidden).unwrap()
    ));

    let handled = folder.handle("demo");

    assert_eq!(
        handled.ui.questions_shown(),
        [
            r"Install demo? (add demo; get x\u{1b}[2K\rget \u{202e}y\u{200b}\u{3164}\u{2800}\u{e0041})"
        ]
    );
    assert_eq!(handled.commands, [hidden]);
}

#[test]
fn tabs_in_a_script_are_shown_as_spaces() {
    let folder = ToolFolder::new(
        r#"demo: {check: {type: file_exists, path: demo}, install_command: "if a\n\tget b"}"#,
    );

    let handled = folder.handle("demo");

    assert_eq!(
        handled.ui.messages(),
        ["Commands that install demo:", "  if a", "      get b"]
    );
    assert_eq!(handled.commands, ["if a\n\tget b"]);
}

#[test]
fn carriage_return_in_a_command_with_several_lines_is_shown() {
    let folder = ToolFolder::new(
        r#"demo: {check: {type: file_exists, path: demo}, install_command: "get a\r\nget b"}"#,
    );

    let handled = folder.handle("demo");

    assert_eq!(
        handled.ui.messages(),
        ["Commands that install demo:", r"  get a\r", "  get b"]
    );
}

#[test]
fn only_an_install_command_gets_the_variables_of_the_project() {
    for (fields, from_project) in [
        ("install_command: add demo", true),
        ("install_template: add-demo", false),
    ] {
        let folder = demo(fields);
        let ran = Arc::new(Mutex::new(Vec::new()));
        let note = |name: &'static str| {
            let ran = Arc::clone(&ran);
            Box::new(move |_: &str| {
                ran.lock().unwrap().push(name);
                true
            })
        };
        let probe = EnvironmentProbe::for_environment(ProbeEnvironment::default());
        let mut checker = GapChecker::new(&folder.registry, &probe, folder.temp.path());
        let gaps = [GapResult {
            requirement: "demo".to_string(),
            status: checker.check_one("demo"),
        }];
        let mut ui = MockUI::new();
        ui.set_interactive(true);
        let ctx = InstallerContext {
            run_command: note("template"),
            run_project_command: note("project"),
            ..folder.context(add_the_tool)
        };

        handle_gaps(&gaps, &mut checker, &mut ui, true, &ctx).unwrap();

        let expected = if from_project { "project" } else { "template" };
        assert_eq!(*ran.lock().unwrap(), [expected], "{fields}");
    }
}

#[test]
fn command_with_several_lines_is_shown_before_the_question() {
    let folder = ToolFolder::new(
        "demo:\n  check: {type: file_exists, path: demo}\n  install_command: |\n    get fake-token-value\n    add demo\n",
    );

    let handled = folder.handle("demo");

    assert_eq!(handled.commands, ["get fake-token-value\nadd demo\n"]);
    assert_eq!(
        handled.ui.messages(),
        ["Commands that install demo:", "  get ***", "  add demo"]
    );
    assert_eq!(
        handled.ui.questions_shown(),
        ["Install demo? (runs the commands above)"]
    );
}

#[test]
fn managed_install_runs_for_a_system_tool() {
    for (fields, template) in [
        ("install_command: add demo", None),
        ("install_template: add-demo", Some("add-demo")),
    ] {
        let handled = demo(fields).handle_system_version("demo", template);

        assert_eq!(handled.outcome, READY_AND_CHANGED, "{fields}");
        assert_eq!(handled.commands, ["add demo"], "{fields}");
        assert_eq!(
            handled.ui.questions_shown(),
            ["Install a managed version of demo? (add demo)"]
        );
        assert_eq!(handled.ui.warnings(), ["System demo detected"]);
    }
}

#[test]
fn managed_install_installs_what_the_tool_needs_first() {
    let handled =
        ToolFolder::with_a_tool_that_needs_a_base().handle_system_version("tool", Some("add-tool"));

    assert_eq!(handled.outcome, READY_AND_CHANGED);
    assert_eq!(handled.commands, ["add base", "add tool"]);
    assert_eq!(
        handled.ui.prompts_shown(),
        ["managed_install_tool", "install_base"]
    );
}

#[test]
fn managed_version_is_not_offered_without_an_installer() {
    let handled = demo("install_template: unknown").handle_system_version("demo", Some("unknown"));

    assert_eq!(handled.outcome, READY);
    handled.assert_nothing_offered();
}

#[test]
fn managed_install_failure_uses_system_version_with_honest_message() {
    for (command, network, message) in [
        (
            "fail",
            true,
            "The managed install of demo failed. Using the system version at /usr/bin/demo.",
        ),
        (
            "pretend",
            true,
            "The managed install of demo finished, but bivvy can't find that version. Using the system version at /usr/bin/demo.",
        ),
        (
            "add demo",
            false,
            "A managed version of demo needs a network to install, and there is none. Using the system version at /usr/bin/demo.",
        ),
    ] {
        let mut folder = demo(&format!("install_command: {command}"));
        folder.network = network;

        let handled = folder.handle_system_version("demo", None);

        assert_eq!(handled.outcome, READY, "{command}");
        assert_eq!(handled.ui.warnings(), ["System demo detected", message]);
        assert_eq!(handled.ui.successes(), [""; 0]);
    }
}

#[test]
fn managed_install_without_what_the_tool_needs_uses_the_system_version() {
    let folder = ToolFolder::with_a_tool_that_needs_a_base();
    let status = RequirementStatus::SystemOnly {
        path: PathBuf::from("/usr/bin/tool"),
        install_template: Some("add-tool".to_string()),
        warning: "System tool detected".to_string(),
    };

    let handled = folder.handle_with(
        "tool",
        Some(status),
        &[("managed_install_tool", "yes"), ("install_base", "no")],
        add_the_tool,
        true,
    );

    assert_eq!(handled.outcome, READY);
    assert_eq!(handled.commands, [""; 0]);
    assert_eq!(
        handled.ui.warnings(),
        [
            "System tool detected",
            "The managed install of tool needs base, which is not installed. Using the system version at /usr/bin/tool."
        ]
    );
}
