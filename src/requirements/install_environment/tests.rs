use super::*;
use std::fs;
use tempfile::TempDir;

fn environment(temp: &TempDir, vars: &[(&str, &str)]) -> InstallEnvironment {
    InstallEnvironment {
        project_root: temp.path().to_path_buf(),
        vars: vars
            .iter()
            .chain(&[("PATH", "/usr/bin:/bin")])
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
        project_vars: [
            ("PROJECT_TOKEN", "fake-project-value"),
            ("VERSION", "1.2.3"),
        ]
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .into(),
        secret_env: vec!["COMPANY_LOGIN".to_string()],
        templates: Registry::new(Some(temp.path())).unwrap(),
        platform: Platform::Linux,
    }
}

#[test]
fn install_command_runs_in_the_project_with_its_variables() {
    let temp = TempDir::new().unwrap();
    let context = context_for(environment(&temp, &[("GREETING", "hello")]));

    assert!((context.run_command)(
        "printf '%s' \"$GREETING ${CARGO_PKG_NAME:-clean}\" > installed.txt"
    ));

    let installed = fs::read_to_string(temp.path().join("installed.txt")).unwrap();
    assert_eq!(installed, "hello clean");
    assert!(!(context.run_command)("exit 3"));
}

#[cfg(unix)]
#[test]
fn install_command_finds_the_tools_in_added_folders() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new().unwrap();
    let tool = temp.path().join("tools/bivvy-added-tool");
    fs::create_dir(temp.path().join("tools")).unwrap();
    fs::write(&tool, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let context = context_for(environment(&temp, &[]));
    assert!(!(context.run_command)("bivvy-added-tool"));

    (context.prepend_path)(tool.parent().unwrap());

    assert!((context.run_command)("bivvy-added-tool"));
}

#[test]
fn only_project_commands_get_the_variables_of_the_project() {
    let temp = TempDir::new().unwrap();
    let context = context_for(environment(&temp, &[("GREETING", "hello")]));
    let note = "printf '%s' \"$GREETING ${VERSION:-none}\" > installed.txt";
    let installed = || fs::read_to_string(temp.path().join("installed.txt")).unwrap();

    assert!((context.run_command)(note));
    assert_eq!(installed(), "hello none");

    assert!((context.run_project_command)(note));
    assert_eq!(installed(), "hello 1.2.3");
    assert!(!(context.run_project_command)("exit 3"));
    assert_eq!((context.mask_secrets)("use fake-project-value"), "use ***");
}

#[derive(Clone, Default)]
struct Screen(Arc<Mutex<Vec<u8>>>);

impl Write for Screen {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Screen {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[test]
fn output_of_a_project_command_is_masked() {
    let mut masker = OutputMasker::with_mask("***");
    masker.add_secret("fake-token");
    let masker = Arc::new(masker);
    for (command, succeeds) in [("exit 0", true), ("exit 3", false)] {
        let (stdout, stderr) = (Screen::default(), Screen::default());
        let mut shell = Command::new("/bin/sh");
        let script = format!("printf 'got fake-token'; echo 'no fake-token' >&2; {command}");
        shell.args(["-c", &script]);

        let succeeded = succeeds_with_masked_output(shell, &masker, stdout.clone(), stderr.clone());

        assert_eq!(succeeded, succeeds);
        assert_eq!(stdout.text(), "got ***");
        assert_eq!(stderr.text(), "no ***\n");
    }
}

#[test]
fn program_left_running_by_a_project_command_does_not_block() {
    let mut masker = OutputMasker::new();
    masker.add_secret("fake-token");
    let started = std::time::Instant::now();
    let mut shell = Command::new("/bin/sh");
    shell.args(["-c", "sleep 20 & echo done"]);
    let screen = Screen::default();

    assert!(succeeds_with_masked_output(
        shell,
        &Arc::new(masker),
        screen.clone(),
        Screen::default()
    ));

    assert!(started.elapsed() < Duration::from_secs(15));
    assert_eq!(screen.text(), "done\n");
}

#[test]
fn secret_values_are_masked() {
    let temp = TempDir::new().unwrap();
    let context = context_for(environment(
        &temp,
        &[
            ("DEMO_TOKEN", "fake-token-value"),
            ("COMPANY_LOGIN", "fake-login-value"),
            ("REGION", "north"),
        ],
    ));

    assert_eq!(
        (context.mask_secrets)("get --token fake-token-value --as fake-login-value north"),
        "get --token *** --as *** north"
    );
}

#[test]
fn install_template_of_the_project_is_used_for_the_given_platform() {
    let temp = TempDir::new().unwrap();
    let folder = temp.path().join(".bivvy/templates/steps");
    fs::create_dir_all(&folder).unwrap();
    for (name, platform) in [("here", "linux"), ("elsewhere", "macos")] {
        fs::write(
            folder.join(format!("{name}.yml")),
            format!(
                "name: {name}\ndescription: Install it\ncategory: install\nplatforms: [{platform}]\nstep: {{command: get {name}}}\n"
            ),
        )
        .unwrap();
    }
    let context = context_for(environment(&temp, &[]));

    let resolve = &context.resolve_install_command;
    assert_eq!(resolve("here").as_deref(), Some("get here"));
    assert_eq!(resolve("elsewhere"), None);
    assert_eq!(
        resolve("mise-ruby").as_deref(),
        Some("MISE_IDIOMATIC_VERSION_FILE_ENABLE_TOOLS=ruby mise install ruby")
    );
    assert_eq!(resolve("no-such-template"), None);
}
