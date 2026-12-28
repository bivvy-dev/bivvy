//! Decides what the target of a change check stands for.

use std::path::{Component, Path};

use super::{BaselineConfig, ChangeKind, Check, SizeLimit, SnapshotScope};

/// Return whether `target` is the project folder itself.
///
/// `.`, `./` and the absolute path of the project folder all mean the same.
///
/// ```
/// use bivvy::checks::change_target::is_project_folder;
/// use std::path::Path;
///
/// let project = Path::new("/work/app");
/// assert!(is_project_folder(".", project));
/// assert!(is_project_folder("./", project));
/// assert!(is_project_folder("/work/app", project));
/// assert!(!is_project_folder("src", project));
/// ```
pub fn is_project_folder(target: &str, project_root: &Path) -> bool {
    let path = Path::new(target);
    if path.is_absolute() {
        return path == project_root || is_same_folder(path, project_root);
    }
    !target.is_empty()
        && path
            .components()
            .all(|component| component == Component::CurDir)
}

fn is_same_folder(path: &Path, project_root: &Path) -> bool {
    match (path.canonicalize(), project_root.canonicalize()) {
        (Ok(path), Ok(project_root)) => path == project_root,
        _ => false,
    }
}

/// Return how `target` is read: a file target with `*` or `?` is a glob, unless a
/// file with exactly that name exists.
pub fn effective_kind(target: &str, kind: ChangeKind, project_root: &Path) -> ChangeKind {
    let is_glob = kind == ChangeKind::File
        && target.contains(['*', '?'])
        && !project_root.join(target).is_file();
    if is_glob {
        ChangeKind::Glob
    } else {
        kind
    }
}

/// Return whether a change check with this target and kind compares the step's own
/// inputs. A command called `.` is still a command.
pub fn compares_own_inputs(target: &str, kind: ChangeKind, project_root: &Path) -> bool {
    kind != ChangeKind::Command && is_project_folder(target, project_root)
}

/// Return the settings of `check` that have no meaning when it compares the project
/// folder. Empty for every other check.
pub fn unusable_settings(check: &Check, project_root: &Path) -> Vec<&'static str> {
    let Check::Change {
        target,
        kind,
        baseline,
        baseline_snapshot,
        baseline_git,
        size_limit,
        scope,
        ..
    } = check
    else {
        return Vec::new();
    };
    if !compares_own_inputs(target, *kind, project_root) {
        return Vec::new();
    }
    [
        ("baseline", *baseline != BaselineConfig::default()),
        ("baseline_snapshot", baseline_snapshot.is_some()),
        ("baseline_git", baseline_git.is_some()),
        ("scope", *scope != SnapshotScope::default()),
        ("size_limit", *size_limit != SizeLimit::default()),
    ]
    .into_iter()
    .filter_map(|(setting, is_set)| is_set.then_some(setting))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;

    use tempfile::TempDir;

    fn change(fields: &str) -> Check {
        serde_yaml::from_str(&format!("{{type: change, {fields}}}")).unwrap()
    }

    #[test]
    fn project_folder_has_three_spellings() {
        let project = TempDir::new().unwrap();
        fs::create_dir(project.path().join("src")).unwrap();
        let absolute = project.path().to_str().unwrap();

        for target in [".", "./", absolute, &format!("{absolute}/")] {
            assert!(is_project_folder(target, project.path()), "{target}");
        }
        for target in [
            "",
            "src",
            "./src",
            "..",
            "*",
            "/",
            &format!("{absolute}/src"),
        ] {
            assert!(!is_project_folder(target, project.path()), "{target}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn absolute_path_through_a_link_is_the_project_folder() {
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("project");
        fs::create_dir(&project).unwrap();
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&project, &link).unwrap();

        assert!(is_project_folder(link.to_str().unwrap(), &project));
        assert!(is_project_folder(project.to_str().unwrap(), &link));
    }

    #[test]
    fn file_target_with_a_wildcard_is_a_glob() {
        let project = TempDir::new().unwrap();
        let kind = |target: &str, kind| effective_kind(target, kind, project.path());

        for target in ["*.lock", "src/**", "file?.txt"] {
            assert_eq!(kind(target, ChangeKind::File), ChangeKind::Glob, "{target}");
        }
        for target in ["Cargo.lock", "src/[id].ts"] {
            assert_eq!(kind(target, ChangeKind::File), ChangeKind::File, "{target}");
        }
        assert_eq!(kind("ls *", ChangeKind::Command), ChangeKind::Command);
        assert_eq!(kind("Cargo.lock", ChangeKind::Glob), ChangeKind::Glob);
    }

    #[cfg(unix)]
    #[test]
    fn existing_file_with_a_wildcard_in_its_name_stays_a_file() {
        let project = TempDir::new().unwrap();
        let file = project.path().join("a*.txt");
        fs::write(&file, "one").unwrap();
        let absolute = file.to_str().unwrap();

        for target in ["a*.txt", absolute] {
            let kind = effective_kind(target, ChangeKind::File, project.path());
            assert_eq!(kind, ChangeKind::File, "{target}");
        }

        fs::remove_file(&file).unwrap();
        let kind = effective_kind("a*.txt", ChangeKind::File, project.path());
        assert_eq!(kind, ChangeKind::Glob);
    }

    #[test]
    fn settings_that_cannot_apply_to_the_project_folder_are_named() {
        let project = TempDir::new().unwrap();
        for (fields, expected) in [
            ("target: .", vec![]),
            (
                "target: ., baseline: each_run, scope: project, on_change: fail",
                vec![],
            ),
            ("target: ., baseline: first_run", vec!["baseline"]),
            (
                "target: ., baseline_snapshot: base",
                vec!["baseline_snapshot"],
            ),
            ("target: ./, baseline_git: main", vec!["baseline_git"]),
            ("target: ., kind: glob, scope: workflow", vec!["scope"]),
            ("target: ., size_limit: 10", vec!["size_limit"]),
            (
                "target: ., baseline_git: main, scope: workflow",
                vec!["baseline_git", "scope"],
            ),
            ("target: ., kind: command, baseline: first_run", vec![]),
            ("target: src, baseline: first_run", vec![]),
        ] {
            assert_eq!(
                unusable_settings(&change(fields), project.path()),
                expected,
                "{fields}"
            );
        }
    }
}
