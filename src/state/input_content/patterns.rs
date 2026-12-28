//! Works out what each `input_files` pattern names.

use std::path::{Path, PathBuf};

use crate::config::state::{
    has_wildcards, names_outside_path, normalize_input_path, outside_glob_message,
};
use crate::config::validate_input_pattern;

/// A pattern matched against paths in the project folder.
pub(super) struct ProjectPattern {
    pub(super) configured: String,
    pub(super) negated: bool,
    pub(super) path: String,
}

impl ProjectPattern {
    /// The pattern in the form `matching_input_paths` takes.
    pub(super) fn rule(&self) -> String {
        let prefix = if self.negated { "!" } else { "" };
        format!("{prefix}{}", self.path)
    }

    /// The folders and file named before the first wildcard.
    pub(super) fn literal_prefix(&self) -> String {
        literal_prefix(&self.path)
    }

    /// Whether the pattern looks inside the folder its literal prefix names.
    pub(super) fn looks_inside_prefix(&self) -> bool {
        has_wildcards(&self.path) || self.path.ends_with('/')
    }

    /// Whether the pattern has wildcards that each stay within one folder level.
    pub(super) fn is_single_level_glob(&self) -> bool {
        has_wildcards(&self.path) && !self.path.contains("**") && !self.path.ends_with('/')
    }
}

/// A file outside the project folder that a pattern names exactly.
pub(super) struct OutsideFile {
    pub(super) negated: bool,
    pub(super) label: String,
    pub(super) location: PathBuf,
}

pub(super) enum InputPattern {
    Project(ProjectPattern),
    Outside(OutsideFile),
}

impl InputPattern {
    pub(super) fn parse(
        configured: &str,
        project_root: &Path,
        home: Option<&Path>,
    ) -> Result<Self, String> {
        validate_input_pattern(configured)?;
        let trimmed = configured.trim();
        let (negated, body) = match trimmed.strip_prefix('!') {
            Some(body) => (true, body),
            None => (false, trimmed),
        };
        let path = normalize_input_path(body);
        let project_pattern = |path: &str| {
            Self::Project(ProjectPattern {
                configured: trimmed.to_string(),
                negated,
                path: path.to_string(),
            })
        };

        if let Some(inside) = path_inside_project(&path, project_root) {
            return Ok(project_pattern(&inside));
        }
        if let Some(anchored) = path.strip_prefix('/') {
            if !exists_only_outside(&literal_prefix(anchored), project_root) {
                return Ok(project_pattern(anchored));
            }
            if has_wildcards(&path) {
                return Err(outside_glob_message(trimmed));
            }
        } else if !names_outside_path(&path) {
            return Ok(project_pattern(&path));
        }

        let location = outside_location(&path, project_root, home)?;
        Ok(Self::Outside(OutsideFile {
            negated,
            label: path,
            location,
        }))
    }
}

fn literal_prefix(path: &str) -> String {
    path.split('/')
        .take_while(|component| !has_wildcards(component))
        .filter(|component| !component.is_empty() && *component != ".")
        .collect::<Vec<_>>()
        .join("/")
}

fn path_inside_project(path: &str, project_root: &Path) -> Option<String> {
    let roots = [
        Some(project_root.to_path_buf()),
        project_root.canonicalize().ok(),
    ];
    roots
        .iter()
        .flatten()
        .filter(|root| root.is_absolute())
        .find_map(|root| {
            let root = root.to_string_lossy().replace('\\', "/");
            let inside = path.strip_prefix(root.trim_end_matches('/'))?;
            inside.strip_prefix('/').map(str::to_string)
        })
}

fn exists_only_outside(prefix: &str, project_root: &Path) -> bool {
    !prefix.is_empty()
        && project_root.join(prefix).symlink_metadata().is_err()
        && Path::new("/").join(prefix).symlink_metadata().is_ok()
}

fn outside_location(
    path: &str,
    project_root: &Path,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    match path.strip_prefix('~') {
        Some(from_home) => home
            .map(|home| home.join(from_home.trim_start_matches('/')))
            .ok_or_else(|| {
                format!("could not read input file '{path}': the home folder is not known")
            }),
        None => Ok(project_root.join(path)),
    }
}
