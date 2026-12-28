//! Lists the files that belong to a project folder.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use super::file_digest::existing;
use crate::config::state::has_wildcards;
use crate::detection::command_detection::command_succeeds;
use crate::state::git_tree::{create_unique_temp_dir, TempDirGuard};
use crate::sys::glob_match_path;

const VERSION_CONTROL_FOLDERS: [&str; 4] = [".git", ".hg", ".svn", ".jj"];
const REPO_SPECIFIC_GIT_VARIABLES: [&str; 15] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_CONFIG",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_DIR",
    "GIT_GRAFT_FILE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_REPLACE_REF_BASE",
    "GIT_SHALLOW_FILE",
    "GIT_WORK_TREE",
];
const GIT_TRACE_VARIABLES: [&str; 2] = ["GIT_TRACE", "GIT_TRACE_SETUP"];
const RUN_LOCK_FILES: [&str; 2] = [".bivvy/run.lock", ".bivvy/run.lock.os"];
const UNLISTED_FILE_NAME: &str = "bivvy-ignore-probe";
const SUBMODULE_MODE: &str = "160000";

/// Whether git can list files, and the variables it runs with.
#[derive(Debug, Clone)]
pub(in crate::state) enum GitAccess {
    Available { env: Vec<(String, OsString)> },
    Missing,
}

/// What a scan of project files relies on outside the project itself.
#[derive(Debug, Clone)]
pub(in crate::state) struct ScanEnvironment {
    pub(in crate::state) git: GitAccess,
    pub(in crate::state) home: Option<PathBuf>,
}

impl ScanEnvironment {
    pub(in crate::state) fn detect() -> Self {
        let git = if command_succeeds("git --version") {
            GitAccess::Available { env: Vec::new() }
        } else {
            GitAccess::Missing
        };
        Self {
            git,
            home: crate::sys::home_dir(),
        }
    }

    #[cfg(test)]
    pub(in crate::state) fn isolated(home: &Path) -> Self {
        let env = vec![
            ("HOME".to_string(), home.as_os_str().to_owned()),
            (
                "XDG_CONFIG_HOME".to_string(),
                home.join(".config").into_os_string(),
            ),
            (
                "GIT_CONFIG_GLOBAL".to_string(),
                home.join(".gitconfig").into_os_string(),
            ),
            ("GIT_CONFIG_NOSYSTEM".to_string(), OsString::from("1")),
        ];
        Self {
            git: GitAccess::Available { env },
            home: Some(home.to_path_buf()),
        }
    }
}

/// Where a listed path's content comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FileSource {
    Disk(PathBuf),
    SubmoduleCommit(String),
}

/// Listed files, keyed by their `/`-separated path from the project folder.
pub(super) type FileList = BTreeMap<String, FileSource>;

enum Listing {
    Repo {
        env: Vec<(String, OsString)>,
    },
    Folder {
        env: Vec<(String, OsString)>,
        scratch: TempDirGuard,
    },
    EveryFile,
}

/// A project folder and the way its files are listed.
pub(super) struct ProjectFiles {
    pub(super) root: PathBuf,
    pub(super) home: Option<PathBuf>,
    subpath: Option<String>,
    state_folder: Option<String>,
    listing: Listing,
}

impl ProjectFiles {
    pub(super) fn open(root: &Path, scan: &ScanEnvironment) -> Result<Self, String> {
        let mut project = Self {
            root: root.to_path_buf(),
            home: scan.home.clone(),
            subpath: None,
            state_folder: state_folder_in_project(root, scan.home.as_deref()),
            listing: Listing::EveryFile,
        };
        let GitAccess::Available { env } = &scan.git else {
            return Ok(project);
        };

        project.listing = Listing::Repo { env: env.clone() };
        if let Some(subpath) = project.path_in_repo()? {
            if subpath.is_empty() {
                return Ok(project);
            }
            if !project.git_ignores_untracked(root, ".")? {
                project.subpath = Some(subpath);
                return Ok(project);
            }
        }

        project.listing = Listing::Folder {
            env: env.clone(),
            scratch: create_scratch_folder()?,
        };
        let created = project.run_git(
            root,
            &[
                "-c",
                "init.defaultBranch=main",
                "init",
                "--quiet",
                "--template=",
            ],
        )?;
        require_clean_run(&created)?;
        Ok(project)
    }

    /// The project folder's path in its git repository, or `None` at the root or outside one.
    pub(super) fn subpath(&self) -> Option<&str> {
        self.subpath.as_deref()
    }

    /// List every project file that is not ignored.
    pub(super) fn list(&self) -> Result<FileList, String> {
        let mut files = FileList::new();
        match self.listing {
            Listing::EveryFile => walk_folder(&self.root, "", &mut files)?,
            _ => self.list_with_git(&self.root, "", &mut files)?,
        }
        files.retain(|label, _| !self.is_bookkeeping(label));
        Ok(files)
    }

    /// Add every file in `folder` if ignore rules leave out that folder or what it holds.
    pub(super) fn add_left_out_folder(
        &self,
        folder: &str,
        files: &mut FileList,
    ) -> Result<(), String> {
        if self.is_bookkeeping(folder) || self.ignores_contents(&self.root, folder)? {
            walk_folder(&self.root.join(folder), folder, files)?;
        }
        Ok(())
    }

    /// Add every file on disk that `pattern` matches, reading only the folders it can reach.
    pub(super) fn add_single_level_matches(
        &self,
        pattern: &str,
        files: &mut FileList,
    ) -> Result<(), String> {
        let components: Vec<&str> = pattern
            .split('/')
            .filter(|component| !component.is_empty() && *component != ".")
            .collect();
        self.add_matches_below(&self.root, "", &components, files)
    }

    fn add_matches_below(
        &self,
        folder: &Path,
        label: &str,
        components: &[&str],
        files: &mut FileList,
    ) -> Result<(), String> {
        let Some((component, deeper)) = components.split_first() else {
            return Ok(());
        };
        for name in self.matching_names(folder, label, component)? {
            let location = folder.join(&name);
            let entry_label = join_label(label, name.as_encoded_bytes());
            let metadata = existing(location.symlink_metadata())
                .map_err(|err| folder_error(&location, &err))?;
            match metadata {
                Some(metadata) if metadata.is_dir() => {
                    self.add_matches_below(&location, &entry_label, deeper, files)?;
                }
                Some(_) if deeper.is_empty() => {
                    files
                        .entry(entry_label)
                        .or_insert(FileSource::Disk(location));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn matching_names(
        &self,
        folder: &Path,
        label: &str,
        component: &str,
    ) -> Result<Vec<OsString>, String> {
        if !has_wildcards(component) {
            return Ok(vec![OsString::from(component)]);
        }
        let named_bookkeeping = self.is_bookkeeping(label);
        let mut names = Vec::new();
        for entry in fs::read_dir(folder).map_err(|err| folder_error(folder, &err))? {
            let name = entry.map_err(|err| folder_error(folder, &err))?.file_name();
            let is_match = glob_match_path(component, &join_label("", name.as_encoded_bytes()));
            let entry_label = join_label(label, name.as_encoded_bytes());
            if is_match && (named_bookkeeping || !self.is_bookkeeping(&entry_label)) {
                names.push(name);
            }
        }
        Ok(names)
    }

    fn is_bookkeeping(&self, label: &str) -> bool {
        let in_state_folder = self.state_folder.as_deref().is_some_and(|state| {
            label
                .strip_prefix(state)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        });
        in_state_folder
            || RUN_LOCK_FILES.contains(&label)
            || label
                .split('/')
                .any(|component| VERSION_CONTROL_FOLDERS.contains(&component))
    }

    fn path_in_repo(&self) -> Result<Option<String>, String> {
        let output = self.locate_repo(&self.root)?;
        let levels_to_git_entry = levels_to_git_entry(&self.root)?;
        match (repo_prefix(&output), levels_to_git_entry) {
            (Some(prefix), Some(levels)) if levels < prefix.split_terminator('/').count() => {
                Err(unusable_repo_error("the project folder or a parent"))
            }
            (Some(prefix), _) => Ok(Some(prefix)),
            (None, None) => Ok(None),
            (None, Some(_)) if output.status.success() => Err(listing_error(
                "the project folder is not a git working folder",
            )),
            (None, Some(_)) => Err(listing_error(&first_line(&output.stderr))),
        }
    }

    fn locate_repo(&self, folder: &Path) -> Result<Output, String> {
        self.run_git(
            folder,
            &["rev-parse", "--is-inside-work-tree", "--show-prefix"],
        )
    }

    fn list_nested_repo(
        &self,
        folder: &Path,
        label: &str,
        files: &mut FileList,
    ) -> Result<(), String> {
        let is_repo_root = repo_prefix(&self.locate_repo(folder)?).is_some_and(|p| p.is_empty());
        if !is_repo_root {
            return Err(unusable_repo_error(&format!("'{label}'")));
        }
        self.list_with_git(folder, label, files)
    }

    fn list_with_git(
        &self,
        folder: &Path,
        label: &str,
        files: &mut FileList,
    ) -> Result<(), String> {
        let tracked = self.git_paths(folder, &["ls-files", "-z", "--stage"])?;
        for entry in split_entries(&tracked) {
            let (mode, commit, path) = parse_stage_entry(entry)?;
            let location = folder.join(path_from_bytes(path)?);
            let entry_label = join_label(label, path);
            if mode != SUBMODULE_MODE {
                files.insert(entry_label, FileSource::Disk(location));
            } else if has_git_entry(&location) {
                self.list_nested_repo(&location, &entry_label, files)?;
            } else {
                files.insert(entry_label, FileSource::SubmoduleCommit(commit));
            }
        }

        let ignore_rules = match self.listing {
            Listing::Folder { .. } => "--exclude-per-directory=.gitignore",
            _ => "--exclude-standard",
        };
        let untracked = self.git_paths(folder, &["ls-files", "-z", "--others", ignore_rules])?;
        for path in split_entries(&untracked) {
            let Some(nested) = path.strip_suffix(b"/") else {
                let location = folder.join(path_from_bytes(path)?);
                files.insert(join_label(label, path), FileSource::Disk(location));
                continue;
            };
            let location = folder.join(path_from_bytes(nested)?);
            if !has_git_entry(&location) {
                return Err(listing_error(&format!(
                    "'{}' could not be opened",
                    join_label(label, nested)
                )));
            }
            self.list_nested_repo(&location, &join_label(label, nested), files)?;
        }
        Ok(())
    }

    fn ignores_contents(&self, folder: &Path, path: &str) -> Result<bool, String> {
        if matches!(self.listing, Listing::EveryFile) {
            return Ok(false);
        }
        let nested_repo = path
            .match_indices('/')
            .map(|(split, _)| (&path[..split], &path[split + 1..]))
            .chain((!path.is_empty()).then_some((path, "")))
            .find(|(parent, _)| has_git_entry(&folder.join(parent)));
        if let Some((repo, rest)) = nested_repo {
            return Ok(self.git_ignores_untracked(folder, &format!("./{repo}"))?
                || self.ignores_contents(&folder.join(repo), rest)?);
        }
        if path.is_empty() {
            return self.git_ignores_name(folder, UNLISTED_FILE_NAME);
        }
        Ok(self.git_ignores_name(folder, &format!("./{path}"))?
            || self.git_ignores_name(folder, &format!("./{path}/{UNLISTED_FILE_NAME}"))?)
    }

    fn git_ignores_untracked(&self, folder: &Path, path: &str) -> Result<bool, String> {
        self.check_ignore(folder, &["check-ignore", "--quiet", "--", path])
    }

    fn git_ignores_name(&self, folder: &Path, path: &str) -> Result<bool, String> {
        self.check_ignore(
            folder,
            &["check-ignore", "--quiet", "--no-index", "--", path],
        )
    }

    fn check_ignore(&self, folder: &Path, args: &[&str]) -> Result<bool, String> {
        let output = self.run_git(folder, args)?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(listing_error(&first_line(&output.stderr))),
        }
    }

    fn git_paths(&self, folder: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
        let output = self.run_git(folder, args)?;
        require_clean_run(&output)?;
        Ok(output.stdout)
    }

    fn run_git(&self, folder: &Path, args: &[&str]) -> Result<Output, String> {
        let mut command = Command::new("git");
        command.args(["-c", "core.fsmonitor=false"]);
        if let Listing::Repo { env } | Listing::Folder { env, .. } = &self.listing {
            command.envs(env.iter().map(|(name, value)| (name, value)));
        }
        for name in REPO_SPECIFIC_GIT_VARIABLES
            .iter()
            .chain(&GIT_TRACE_VARIABLES)
        {
            command.env_remove(name);
        }
        if let Listing::Folder { scratch, .. } = &self.listing {
            let mut no_global_ignores = OsString::from("core.excludesFile=");
            no_global_ignores.push(scratch.0.join("no-global-ignores"));
            command.arg("-c").arg(no_global_ignores);
            if folder == self.root {
                command.env("GIT_DIR", scratch.0.join("empty.git"));
                command.env("GIT_WORK_TREE", &self.root);
            }
        }
        command
            .args(args)
            .current_dir(folder)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|err| listing_error(&err.to_string()))
    }
}

fn create_scratch_folder() -> Result<TempDirGuard, String> {
    create_unique_temp_dir()
        .map(TempDirGuard)
        .ok_or_else(|| listing_error("a temporary folder could not be created"))
}

fn state_folder_in_project(root: &Path, home: Option<&Path>) -> Option<String> {
    let root = root.canonicalize().ok()?;
    let state_folder = home?.canonicalize().ok()?.join(".bivvy");
    let inside = state_folder.strip_prefix(root).ok()?;
    let label = inside.to_string_lossy().replace('\\', "/");
    (!label.is_empty()).then_some(label)
}

fn has_git_entry(folder: &Path) -> bool {
    folder.join(".git").symlink_metadata().is_ok()
}

fn levels_to_git_entry(folder: &Path) -> Result<Option<usize>, String> {
    let folder = folder
        .canonicalize()
        .map_err(|err| listing_error(&err.to_string()))?;
    Ok(folder.ancestors().position(has_git_entry))
}

fn repo_prefix(located: &Output) -> Option<String> {
    let text = String::from_utf8_lossy(&located.stdout);
    let mut lines = text.lines();
    if !located.status.success() || lines.next() != Some("true") {
        return None;
    }
    let prefix = lines.next().unwrap_or_default();
    Some(prefix.trim_end_matches('/').to_string())
}

fn unusable_repo_error(folder: &str) -> String {
    listing_error(&format!("{folder} holds a .git entry that git can't use"))
}

fn require_clean_run(output: &Output) -> Result<(), String> {
    if output.status.success() && output.stderr.is_empty() {
        Ok(())
    } else {
        Err(listing_error(&first_line(&output.stderr)))
    }
}

fn first_line(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .next()
        .unwrap_or("git failed without a message")
        .to_string()
}

fn listing_error(detail: &str) -> String {
    format!("could not list the project's files: {detail}")
}

fn folder_error(folder: &Path, err: &std::io::Error) -> String {
    listing_error(&format!("'{}': {err}", folder.display()))
}

fn split_entries(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
}

fn parse_stage_entry(entry: &[u8]) -> Result<(String, String, &[u8]), String> {
    let malformed = || listing_error("git printed an entry that could not be understood");
    let tab = entry
        .iter()
        .position(|byte| *byte == b'\t')
        .ok_or_else(malformed)?;
    let details = String::from_utf8_lossy(&entry[..tab]);
    let mut details = details.split(' ');
    let mode = details.next().ok_or_else(malformed)?.to_string();
    let object = details.next().ok_or_else(malformed)?.to_string();
    Ok((mode, object, &entry[tab + 1..]))
}

fn join_label(folder: &str, path: &[u8]) -> String {
    let name = match std::str::from_utf8(path) {
        Ok(name) => name.to_string(),
        Err(_) => path.escape_ascii().to_string(),
    };
    if folder.is_empty() {
        name
    } else {
        format!("{folder}/{name}")
    }
}

#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> Result<PathBuf, String> {
    use std::os::unix::ffi::OsStrExt;
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> Result<PathBuf, String> {
    std::str::from_utf8(bytes)
        .map(PathBuf::from)
        .map_err(|_| listing_error("a file name is not valid Unicode"))
}

fn walk_folder(folder: &Path, label: &str, files: &mut FileList) -> Result<(), String> {
    let failed = |err: std::io::Error| folder_error(folder, &err);
    for entry in fs::read_dir(folder).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let name = entry.file_name();
        if VERSION_CONTROL_FOLDERS
            .iter()
            .any(|skipped| name == *skipped)
        {
            continue;
        }
        let kind = entry.file_type().map_err(failed)?;
        let entry_label = join_label(label, name.as_encoded_bytes());
        if kind.is_dir() {
            walk_folder(&entry.path(), &entry_label, files)?;
        } else if kind.is_file() || kind.is_symlink() {
            files.insert(entry_label, FileSource::Disk(entry.path()));
        }
    }
    Ok(())
}
