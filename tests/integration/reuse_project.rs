//! A project in a temporary folder whose steps leave a count of how often they ran.

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;
use tempfile::TempDir;

use crate::support::{
    bivvy_cmd, combined_output, init_git_project, parse_json_stdout, run_git, write_project,
};
#[cfg(unix)]
use crate::support::{spawn_bivvy_run_with_env, wait_until};

/// The state mode and the runner a test case uses.
#[derive(Clone, Copy, Debug)]
pub struct Case {
    pub mode: &'static str,
    pub parallel: bool,
}

const fn case(mode: &'static str, parallel: bool) -> Case {
    Case { mode, parallel }
}

pub const FOLDER_CASES: [Case; 2] = [case("folder", false), case("folder", true)];
pub const TREE_CASES: [Case; 2] = [case("tree", false), case("tree", true)];
pub const ALL_CASES: [Case; 4] = [
    FOLDER_CASES[0],
    FOLDER_CASES[1],
    TREE_CASES[0],
    TREE_CASES[1],
];

pub struct Report {
    pub exit_code: Option<i32>,
    pub stderr: String,
    json: Value,
}

impl Report {
    pub fn from_output(output: &std::process::Output) -> Self {
        Self {
            exit_code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            json: parse_json_stdout(output),
        }
    }

    pub fn step(&self, name: &str) -> &Value {
        self.json["steps"]
            .as_array()
            .expect("steps array")
            .iter()
            .find(|step| step["name"] == name)
            .unwrap_or_else(|| panic!("step '{name}' not found in {}", self.json))
    }

    pub fn reason(&self, name: &str) -> &str {
        self.step(name)["decision_reason"].as_str().unwrap_or("")
    }
}

pub struct ReuseProject {
    temp: TempDir,
    pub home: PathBuf,
    pub root: PathBuf,
    case: Case,
}

impl ReuseProject {
    /// Create a git project. `{count:NAME}` in `config` becomes a command that adds
    /// one line to the count called NAME, and `{outside}` a folder beside the project.
    /// `settings` that contain `state:` must set `mode: {mode}` themselves.
    pub fn new(case: Case, settings: &str, config: &str) -> Self {
        let project = Self::without_git(case, settings, config);
        let config = project.read(".bivvy/config.yml");
        init_git_project(&project.root, &project.home, &config);
        project
    }

    pub fn without_git(case: Case, settings: &str, config: &str) -> Self {
        let temp = TempDir::new().unwrap();
        let project = Self {
            home: temp.path().join("home"),
            root: temp.path().join("project"),
            temp,
            case,
        };
        for folder in [&project.home, &project.outside(""), &project.root] {
            fs::create_dir_all(folder).unwrap();
        }
        project.edit(".gitignore", "dist/\nnode_modules/\n");
        project.edit("Cargo.toml", "[package]\nname = \"demo\"\n");
        project.edit("src/lib.rs", "pub fn first() {}\n");
        project.edit("docs/guide.md", "# First\n");
        project.configure(settings, config);
        project
    }

    pub fn configure(&self, settings: &str, config: &str) {
        let Case { mode, parallel } = self.case;
        let mut text = format!(
            "app_name: demo\nsettings:\n  parallel: {parallel}\n  max_parallel: 2\n{settings}\n{config}"
        );
        if !settings.contains("state:") {
            text = text.replacen("settings:\n", "settings:\n  state:\n    mode: {mode}\n", 1);
        }
        let text = text
            .replace("{mode}", mode)
            .replace("{outside}", self.outside("").to_str().unwrap());
        write_project(&self.root, &self.with_counting_commands(&text));
    }

    fn with_counting_commands(&self, config: &str) -> String {
        let mut parts = config.split("{count:");
        let mut text = parts.next().unwrap_or_default().to_string();
        for part in parts {
            let (name, rest) = part.split_once('}').expect("{count:NAME}");
            text.push_str(&format!(
                "printf 'run\\n' >> '{}'",
                self.outside(&format!("{name}.count")).display()
            ));
            text.push_str(rest);
        }
        text
    }

    pub fn outside(&self, name: &str) -> PathBuf {
        self.temp.path().join("outside").join(name)
    }

    pub fn set_flag(&self, name: &str) {
        fs::write(self.outside(name), "").unwrap();
    }

    pub fn clear_flag(&self, name: &str) {
        fs::remove_file(self.outside(name)).unwrap();
    }

    pub fn edit(&self, path: &str, content: &str) {
        edit_in(&self.root, path, content);
    }

    pub fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root.join(path)).unwrap()
    }

    pub fn count(&self, name: &str) -> usize {
        fs::read_to_string(self.outside(&format!("{name}.count")))
            .map(|runs| runs.lines().count())
            .unwrap_or(0)
    }

    pub fn run(&self, args: &[&str]) -> Report {
        self.run_in(&self.root, args, &[])
    }

    pub fn run_with_env(&self, args: &[&str], env: &[(&str, &str)]) -> Report {
        self.run_in(&self.root, args, env)
    }

    pub fn run_in(&self, folder: &Path, args: &[&str], env: &[(&str, &str)]) -> Report {
        let output = bivvy_cmd(folder, &self.home)
            .args(["run", "--non-interactive", "--json"])
            .args(args)
            .envs(env.iter().copied())
            .output()
            .unwrap();
        Report::from_output(&output)
    }

    /// Run bivvy with exactly `args`, and return its exit code and everything it printed.
    pub fn bivvy(&self, args: &[&str]) -> (Option<i32>, String) {
        self.bivvy_in(&self.root, args)
    }

    pub fn bivvy_in(&self, folder: &Path, args: &[&str]) -> (Option<i32>, String) {
        let output = bivvy_cmd(folder, &self.home).args(args).output().unwrap();
        (output.status.code(), combined_output(&output))
    }

    pub fn git(&self, args: &[&str]) {
        run_git(&self.root, &self.home, args);
    }

    pub fn run_as_text(&self) -> String {
        let output = bivvy_cmd(&self.root, &self.home)
            .args(["run", "--non-interactive"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        String::from_utf8(output.stdout).unwrap()
    }

    pub fn add_worktree(&self, name: &str) -> PathBuf {
        let folder = self.temp.path().join(name);
        let path = folder.to_str().unwrap();
        run_git(
            &self.root,
            &self.home,
            &["worktree", "add", "-b", name, path, "main"],
        );
        folder
    }

    /// Give the project an `origin`, so that a later clone is the same project to bivvy.
    pub fn publish(&self) {
        let origin = self.outside("origin.git");
        let origin = origin.to_str().unwrap();
        self.git(&["clone", "--bare", ".", origin]);
        self.git(&["remote", "add", "origin", origin]);
    }

    /// Replace the project folder with a fresh clone of its `origin`.
    pub fn clone_again(&self) {
        fs::remove_dir_all(&self.root).unwrap();
        let origin = self.outside("origin.git");
        let paths = [origin.to_str().unwrap(), self.root.to_str().unwrap()];
        run_git(self.temp.path(), &self.home, &["clone", paths[0], paths[1]]);
    }

    /// Return everything that is saved in the home folder.
    pub fn saved_text(&self) -> String {
        text_of_files_in(&self.home)
    }

    pub fn state_file(&self, name: &str) -> PathBuf {
        ["projects", "repos"]
            .iter()
            .filter_map(|scope| fs::read_dir(self.home.join(".bivvy").join(scope)).ok())
            .flatten()
            .map(|entry| entry.unwrap().path().join(name))
            .find(|path| path.exists())
            .unwrap_or_else(|| panic!("{name} was not saved"))
    }

    pub fn saved_results(&self) -> Value {
        let content = fs::read_to_string(self.state_file("step-results.json")).unwrap();
        serde_json::from_str(&content).unwrap()
    }

    /// Move every recorded time back, as if the earlier runs were that much older.
    pub fn age_results(&self, age: TimeDelta) {
        let results = self.state_file("step-results.json");
        let mut saved = self.saved_results();
        move_times_back(&mut saved, age);
        fs::write(results, saved.to_string()).unwrap();

        let state = self.state_file("state.yml");
        let mut saved: serde_yaml::Value =
            serde_yaml::from_str(&fs::read_to_string(&state).unwrap()).unwrap();
        for (_, step) in saved["steps"].as_mapping_mut().unwrap() {
            for field in ["last_run", "last_success"] {
                if let Some(time) = step[field].as_str() {
                    let time: DateTime<Utc> = time.parse().unwrap();
                    step[field] = (time - age).to_rfc3339().into();
                }
            }
        }
        fs::write(state, serde_yaml::to_string(&saved).unwrap()).unwrap();
    }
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

pub fn edit_in(folder: &Path, path: &str, content: &str) {
    let file = folder.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, content).unwrap();
}

pub const LOCK: &str = "package-lock.json";
pub const LOCK_CHANGED: &str = "check failed: \u{25B3} package-lock.json changed - step will run";

pub fn one_step(name: &str, fields: &str) -> String {
    let fields: String = fields
        .trim_matches('\n')
        .lines()
        .map(|line| format!("    {line}\n"))
        .collect();
    format!("steps:\n  {name}:\n{fields}workflows:\n  default:\n    steps: [{name}]\n")
}

/// An install step with `src` as its inputs and one change check. Fails while the flag
/// `fail` is set.
pub fn install_watching(check: &str) -> String {
    one_step(
        "install",
        &format!(
            "command: \"{{count:install}}; test ! -f '{{outside}}fail'\"\ninput_files: [\"src/**\"]\ncheck: {{type: change, {check}}}"
        ),
    )
}

pub const SAME_INPUTS: &str = "passed seconds ago with the same inputs";
pub const INPUTS_CHANGED: &str = "check failed: \u{25B3} the step's inputs changed - step will run";
pub const NO_RESULT: &str = "no recorded result for the current inputs";
pub const CHANGED_SINCE: &str = "inputs changed since the last run in this folder";

pub fn assert_ran(report: &Report, step: &str, case: Case) {
    assert_eq!(report.exit_code, Some(0), "{case:?}: {}", report.stderr);
    assert_eq!(
        report.step(step)["ran"],
        true,
        "{case:?}: {}",
        report.reason(step)
    );
    assert_eq!(report.step(step)["decision"], "passed", "{case:?}");
}

pub fn assert_ran_because(report: &Report, step: &str, reason: &str, case: Case) {
    assert_ran(report, step, case);
    assert_eq!(report.reason(step), reason, "{case:?}");
}

pub fn assert_reused(report: &Report, step: &str, case: Case) {
    assert_eq!(report.exit_code, Some(0), "{case:?}: {}", report.stderr);
    assert_eq!(report.step(step)["ran"], false, "{case:?}");
    assert_eq!(
        report.step(step)["decision"],
        "reused_recorded_result",
        "{case:?}"
    );
    assert_eq!(report.reason(step), SAME_INPUTS, "{case:?}");
}

pub fn assert_satisfied(report: &Report, step: &str, case: Case) {
    assert_eq!(report.exit_code, Some(0), "{case:?}: {}", report.stderr);
    assert_eq!(
        report.step(step)["ran"],
        false,
        "{case:?}: {}",
        report.reason(step)
    );
    assert_eq!(report.step(step)["status"], "skipped", "{case:?}");
    assert_eq!(report.step(step)["decision"], "satisfied", "{case:?}");
    assert_eq!(report.step(step)["skip_reason"], "satisfied", "{case:?}");
}

/// A forced run of one step whose command waits while the flag `wait` is set, and
/// sets the flag `started` when it begins to wait.
#[cfg(unix)]
pub struct ForcedRun<'p> {
    project: &'p ReuseProject,
    child: std::process::Child,
}

#[cfg(unix)]
impl<'p> ForcedRun<'p> {
    pub fn start(project: &'p ReuseProject, step: &str) -> Self {
        Self::start_with_env(project, step, &[])
    }

    pub fn start_with_env(project: &'p ReuseProject, step: &str, env: &[(&str, &str)]) -> Self {
        project.set_flag("wait");
        let child = spawn_bivvy_run_with_env(
            &project.root,
            &project.home,
            &["run", "--non-interactive", "--force", step],
            env,
        );
        let run = Self { project, child };
        wait_until(Duration::from_secs(20), "the step to start", || {
            project.outside("started").exists()
        });
        run
    }

    pub fn signal(&self, signal: libc::c_int) {
        let pid = libc::pid_t::try_from(self.child.id()).unwrap();
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
    }

    pub fn wait(&mut self) -> std::process::ExitStatus {
        let child = &mut self.child;
        let mut status = None;
        wait_until(Duration::from_secs(20), "bivvy to exit", || {
            status = child.try_wait().unwrap();
            status.is_some()
        });
        status.unwrap()
    }

    pub fn kill(mut self) {
        self.signal(libc::SIGKILL);
        self.wait();
    }
}

#[cfg(unix)]
impl Drop for ForcedRun<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.project.outside("wait"));
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn move_times_back(value: &mut Value, age: TimeDelta) {
    match value {
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|field| move_times_back(field, age)),
        Value::Array(items) => items.iter_mut().for_each(|item| move_times_back(item, age)),
        Value::String(text) => {
            if let Ok(time) = text.parse::<DateTime<Utc>>() {
                *text = (time - age).to_rfc3339();
            }
        }
        _ => {}
    }
}
