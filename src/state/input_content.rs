//! Selects the files a step depends on and hashes what they hold right now.

mod file_digest;
mod patterns;
mod project_files;
mod project_scan;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::git_tree::matching_input_paths;
use super::hashing::{hash_field, hash_len};
use file_digest::{
    existing, hash_outside_file, hash_submodule_commit, link_target, read_error, ProjectFileHasher,
};
use patterns::{InputPattern, ProjectPattern};
use project_files::{FileList, FileSource, ProjectFiles};

pub(super) use project_files::ScanEnvironment;
pub(super) use project_scan::ProjectScan;

/// Which files decide whether a step's recorded result still counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputSpec {
    /// Every project file that is not ignored.
    DefaultScope,
    /// The step's ordered `input_files` patterns. A list with only `!` patterns
    /// starts from the default scope.
    Patterns(Vec<String>),
}

impl InputSpec {
    /// Build the scope for a step's effective `input_files` list.
    ///
    /// ```
    /// use bivvy::state::input_content::InputSpec;
    ///
    /// assert_eq!(InputSpec::from_patterns(&[]), InputSpec::DefaultScope);
    /// ```
    pub fn from_patterns(patterns: &[String]) -> Self {
        if patterns.is_empty() {
            Self::DefaultScope
        } else {
            Self::Patterns(patterns.to_vec())
        }
    }
}

/// The selected files, each with its own digest, and a digest of the whole selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputContent {
    /// Digest of every selected path and what it holds.
    pub digest: String,
    /// Digest of each selected file, keyed by its path from the project folder.
    pub file_hashes: BTreeMap<String, String>,
}

/// Select the files `inputs` names and hash the path, content and executable bit of each
/// one as it is on disk now.
///
/// # Errors
///
/// Returns the reason when a pattern is invalid, the project's files cannot be
/// listed, or a selected file cannot be read.
pub(super) fn read_project_inputs(
    scan: &ProjectScan,
    inputs: &InputSpec,
) -> Result<InputContent, String> {
    let selection = Selection::of(scan, inputs)?;
    let mut file_hashes = BTreeMap::new();

    let mut hasher = ProjectFileHasher::new(&scan.files.root)?;
    for (label, source) in selection.project_files {
        let hash = match source {
            FileSource::Disk(location) => scan.hash(&mut hasher, &label, &location)?,
            FileSource::SubmoduleCommit(commit) => Some(hash_submodule_commit(&commit)),
        };
        file_hashes.extend(hash.map(|hash| (label, hash)));
    }
    for (label, location) in selection.outside_files {
        let hash = hash_outside_file(&label, &location)?;
        file_hashes.extend(hash.map(|hash| (label, hash)));
    }

    Ok(InputContent {
        digest: digest_of(&file_hashes),
        file_hashes,
    })
}

fn digest_of(file_hashes: &BTreeMap<String, String>) -> String {
    let mut hasher = Sha256::new();
    hash_len(&mut hasher, b"files", file_hashes.len());
    for (label, hash) in file_hashes {
        hash_field(&mut hasher, b"path", Some(label));
        hash_field(&mut hasher, b"hash", Some(hash));
    }
    hex::encode(hasher.finalize())
}

struct Selection {
    project_files: FileList,
    outside_files: BTreeMap<String, PathBuf>,
}

impl Selection {
    fn of(scan: &ProjectScan, inputs: &InputSpec) -> Result<Self, String> {
        let project = &scan.files;
        let configured = match inputs {
            InputSpec::DefaultScope => &[][..],
            InputSpec::Patterns(patterns) => patterns,
        };
        let mut project_patterns = Vec::new();
        let mut outside_files = BTreeMap::new();
        let mut selects_outside_files = false;
        for pattern in configured {
            match InputPattern::parse(pattern, &project.root, project.home.as_deref())? {
                InputPattern::Project(pattern) => project_patterns.push(pattern),
                InputPattern::Outside(file) if file.negated => {
                    outside_files.remove(&file.label);
                }
                InputPattern::Outside(file) => {
                    selects_outside_files = true;
                    outside_files.insert(file.label, file.location);
                }
            }
        }

        let selects_project_files = project_patterns.iter().any(|pattern| !pattern.negated);
        let project_files = if selects_outside_files && !selects_project_files {
            FileList::new()
        } else {
            select_project_files(scan, &project_patterns)?
        };
        Ok(Self {
            project_files,
            outside_files,
        })
    }
}

fn select_project_files(
    scan: &ProjectScan,
    patterns: &[ProjectPattern],
) -> Result<FileList, String> {
    let listed = scan.list()?;
    let mut files = listed.clone();
    for pattern in patterns.iter().filter(|pattern| !pattern.negated) {
        add_named_path(&scan.files, pattern, listed, &mut files)?;
    }

    let labels: Vec<String> = files.keys().cloned().collect();
    let rules: Vec<String> = patterns.iter().map(ProjectPattern::rule).collect();
    let selected: HashSet<String> = matching_input_paths(&labels, &rules).into_iter().collect();
    files.retain(|label, _| selected.contains(label));
    Ok(files)
}

fn add_named_path(
    project: &ProjectFiles,
    pattern: &ProjectPattern,
    listed: &FileList,
    files: &mut FileList,
) -> Result<(), String> {
    let named = pattern.literal_prefix();
    if let Some(link) = linked_folder_on_the_way(&project.root, pattern, &named) {
        return Err(linked_folder_error(pattern, &link));
    }
    if pattern.is_single_level_glob() {
        return project.add_single_level_matches(&pattern.path, files);
    }
    if named.is_empty() {
        return Ok(());
    }

    let location = project.root.join(&named);
    let metadata = existing(location.symlink_metadata()).map_err(|err| read_error(&named, &err))?;
    match metadata {
        Some(metadata) if metadata.is_dir() => project.add_left_out_folder(&named, files),
        Some(metadata) if !pattern.looks_inside_prefix() => {
            if metadata.is_symlink() {
                add_linked_folder(project, pattern, &named, listed, files)?;
            }
            files.entry(named).or_insert(FileSource::Disk(location));
            Ok(())
        }
        _ => Ok(()),
    }
}

fn add_linked_folder(
    project: &ProjectFiles,
    pattern: &ProjectPattern,
    link: &str,
    listed: &FileList,
    files: &mut FileList,
) -> Result<(), String> {
    let target = link_target(&project.root.join(link)).map_err(|err| read_error(link, &err))?;
    let Some(target) = target.filter(|target| target.is_dir()) else {
        return Ok(());
    };
    let root = project
        .root
        .canonicalize()
        .map_err(|err| read_error(link, &err))?;
    let Ok(target) = target.strip_prefix(&root) else {
        return Err(linked_folder_error(pattern, link));
    };

    let target = target.to_string_lossy().replace('\\', "/");
    let mut target_files = listed.clone();
    let folder_prefix = if target.is_empty() {
        String::new()
    } else {
        project.add_left_out_folder(&target, &mut target_files)?;
        format!("{target}/")
    };
    for (label, source) in target_files {
        if let Some(inside) = label.strip_prefix(&folder_prefix) {
            files.insert(format!("{link}/{inside}"), source);
        }
    }
    Ok(())
}

fn linked_folder_error(pattern: &ProjectPattern, link: &str) -> String {
    format!(
        "input pattern '{}' goes through the symbolic link '{link}'; name the real path instead",
        pattern.configured
    )
}

fn linked_folder_on_the_way(root: &Path, pattern: &ProjectPattern, named: &str) -> Option<String> {
    named
        .match_indices('/')
        .map(|(split, _)| &named[..split])
        .chain(pattern.looks_inside_prefix().then_some(named))
        .filter(|folder| !folder.is_empty())
        .find(|folder| {
            root.join(folder)
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_symlink())
        })
        .map(str::to_string)
}

#[cfg(test)]
mod tests;
