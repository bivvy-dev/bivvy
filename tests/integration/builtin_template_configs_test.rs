//! Tests that `bivvy add` and `bivvy init` write a usable config for every built-in template.

use std::fs;
use std::path::Path;

use bivvy::config::BivvyConfig;
use bivvy::registry::BuiltinLoader;
use tempfile::TempDir;

use crate::support::{bivvy_cmd, combined_output, write_project};

fn bivvy(project: &Path, args: &[&str]) -> String {
    let home = project.parent().unwrap().join("home");
    let output = bivvy_cmd(project, &home).args(args).output().unwrap();
    let printed = combined_output(&output);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {printed}");
    printed
}

fn empty_project(temp: &TempDir) -> std::path::PathBuf {
    let project = temp.path().join("project");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(temp.path().join("home")).unwrap();
    project
}

fn assert_config_uses(project: &Path, template: &str) {
    let written = fs::read_to_string(project.join(".bivvy/config.yml")).unwrap();
    let config: BivvyConfig = serde_yaml::from_str(&written)
        .unwrap_or_else(|error| panic!("{template}: {error}\n{written}"));
    let whole: serde_yaml::Mapping = serde_yaml::from_str(&written).unwrap();
    let names = whole.keys().map(|key| key.as_str().unwrap());
    assert!(
        names
            .into_iter()
            .all(|name| ["app_name", "settings", "steps", "workflows"].contains(&name)),
        "{template}: {written}"
    );
    let short_name = template.rsplit('/').next().unwrap();
    let step = config
        .steps
        .values()
        .find(|step| {
            let used = step.template.as_deref().unwrap_or_default();
            used.rsplit('/').next() == Some(short_name)
        })
        .unwrap_or_else(|| panic!("{template}: {written}"));
    assert!(
        step.unknown_field_keys().is_empty(),
        "{template}: {written}"
    );
    let commented_commands = written
        .lines()
        .skip_while(|line| *line != "steps:")
        .filter(|line| line.trim_start().starts_with('#') && !line.contains("Needed"));
    assert_eq!(commented_commands.count(), 1, "{template}: {written}");
}

fn for_each_template(test: impl Fn(&str, &Path)) {
    let templates = BuiltinLoader::new().unwrap();
    let mut names = templates.template_names();
    names.sort_unstable();
    assert!(names.len() > 90);
    for name in names {
        println!("{name}");
        let temp = TempDir::new().unwrap();
        test(name, &empty_project(&temp));
    }
}

#[test]
fn add_writes_a_config_that_parses_for_every_builtin_template() {
    for_each_template(|template, project| {
        write_project(
            project,
            "app_name: demo\nsteps:\n  first:\n    command: make\nworkflows:\n  default:\n    steps: [first]\n",
        );
        bivvy(project, &["add", template]);
        assert_config_uses(project, template);
    });
}

#[test]
fn init_writes_a_config_that_parses_for_every_builtin_template() {
    for_each_template(|template, project| {
        bivvy(project, &["init", "--template", template]);
        assert_config_uses(project, template);
    });
}

#[test]
fn init_says_which_line_a_step_still_needs() {
    let message = "Before you run Bivvy, complete step 'turbo-build' in .bivvy/config.yml. Needed, with your own value: inputs: { output: apps/web/dist }";
    for args in [&["init"][..], &["init", "--template", "turbo-build"]] {
        let temp = TempDir::new().unwrap();
        let project = empty_project(&temp);
        fs::write(project.join("turbo.json"), "{}").unwrap();

        let printed = bivvy(&project, args);

        let printed = printed.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(printed.contains(message), "{args:?}: {printed}");
    }

    let temp = TempDir::new().unwrap();
    let project = empty_project(&temp);
    let printed = bivvy(&project, &["init", "--template", "cargo-build"]);
    assert!(!printed.contains("Before you run Bivvy"), "{printed}");
}
