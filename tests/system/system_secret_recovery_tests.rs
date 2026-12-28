//! System tests for keeping secret values out of what an interactive run shows and saves.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use expectrl::Session;
use tempfile::TempDir;

use super::helpers::*;

const SECRET: &str = "orders_dev";

fn write_script(folder: &Path, name: &str, body: &str) {
    let script = folder.join(name);
    fs::write(&script, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A step that fails until `createdb orders_dev` has run. `createdb` is a stand-in that
/// adds a git tag.
fn project_without_database(parallel: bool) -> TempDir {
    let temp = setup_project_with_git(&format!(
        r#"
app_name: "SecretFix"
settings:
  parallel: {parallel}
steps:
  database:
    title: "Migrate database"
    command: "migrate"
    env:
      DB_PASSWORD: {SECRET}
workflows:
  default:
    steps: [database]
"#
    ));
    write_script(
        temp.path(),
        "migrate",
        "git rev-parse -q --verify \"refs/tags/database-$DB_PASSWORD\" && exit 0\necho \"database \\\"$DB_PASSWORD\\\" does not exist\" >&2\nexit 1\n",
    );
    write_script(temp.path(), "createdb", "git tag \"database-$1\"\n");
    temp
}

fn start(project: &Path) -> Session {
    let path = format!("{}:{}", project.display(), std::env::var("PATH").unwrap());
    spawn_bivvy_with_env(&["run"], project, &[("PATH", &path)])
}

fn shown_until(s: &mut Session, pattern: &str) -> String {
    let found = s
        .expect(pattern)
        .unwrap_or_else(|err| panic!("waiting for {pattern:?}: {err}"));
    strip_ansi(&String::from_utf8_lossy(found.before()))
}

fn choose(s: &Session, downs: usize) {
    for _ in 0..downs {
        send_keys(s, ARROW_DOWN);
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    send_key(s, KEY_ENTER);
}

fn assert_fixed_without_saving_the_secret(mut s: Session, project: &Path) {
    let rest = read_to_eof(&mut s);
    assert!(!rest.contains(SECRET), "{rest}");
    assert!(rest.contains("1 run"), "{rest}");
    assert_exit_code(&s, 0);
    let saved = text_of_files_in(&project_test_home(project));
    assert!(saved.contains(r#""command":"createdb ***""#));
    assert!(!saved.contains(SECRET));
}

fn text_of_files_in(folder: &Path) -> String {
    fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| {
            if path.is_dir() {
                text_of_files_in(&path)
            } else {
                String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned()
            }
        })
        .collect()
}

#[test]
fn suggested_fix_with_a_secret_value_runs_and_is_shown_masked() {
    for parallel in [false, true] {
        let temp = project_without_database(parallel);
        let mut s = start(temp.path());

        let failure = shown_until(&mut s, "How do you want to proceed?");
        assert!(
            failure.contains(r#"database "***" does not exist"#),
            "{failure}"
        );
        assert!(!failure.contains(SECRET), "{failure}");
        let menu = shown_until(&mut s, "Abort");
        assert!(menu.contains("Suggestion — createdb ***"), "{menu}");
        assert!(!menu.contains(SECRET), "{menu}");
        choose(&s, 1);
        shown_until(&mut s, "Run `createdb ***`?");
        send_key(&s, KEY_Y);

        assert_fixed_without_saving_the_secret(s, temp.path());
    }
}

#[test]
fn typed_fix_with_a_secret_value_runs_and_is_masked_afterwards() {
    for parallel in [false, true] {
        let temp = project_without_database(parallel);
        let mut s = start(temp.path());

        shown_until(&mut s, "Abort");
        choose(&s, 2);
        shown_until(&mut s, "Enter fix command:");
        send_keys(&s, format!("createdb {SECRET}\n").as_bytes());
        shown_until(&mut s, "Run `createdb ***`?");
        send_key(&s, KEY_Y);

        assert_fixed_without_saving_the_secret(s, temp.path());
    }
}

#[test]
fn typed_answer_with_a_secret_name_is_never_saved() {
    for parallel in [false, true] {
        let temp = setup_project_with_git(&format!(
            r#"
app_name: "SecretAnswer"
settings:
  parallel: {parallel}
steps:
  announce:
    title: "Announce the release"
    command: "git log -1 --format='sent ${{api_token}}' && git log --no-such-option-${{api_token}}"
    prompts:
      - {{key: api_token, question: "Release token", type: input}}
    check: {{type: change, kind: command, target: "git log -1 --format='${{api_token}}'"}}
workflows:
  default:
    steps: [announce]
"#
        ));
        let mut s = spawn_bivvy(&["run"], temp.path());

        wait_and_send_line(&s, "Release token", SECRET, "Type the token");
        let failure = shown_until(&mut s, "How do you want to proceed?");
        let (_, after_the_answer) = failure.split_once("Running").unwrap();
        assert!(after_the_answer.contains("***"), "{failure}");
        assert!(!after_the_answer.contains(SECRET), "{failure}");
        shown_until(&mut s, "Abort");
        choose(&s, 1);

        let rest = read_to_eof(&mut s);
        assert!(!rest.contains(SECRET), "{rest}");
        assert!(rest.contains("✗ announce"), "{rest}");
        assert_exit_code(&s, 0);
        assert!(!text_of_files_in(&project_test_home(temp.path())).contains(SECRET));
    }
}
