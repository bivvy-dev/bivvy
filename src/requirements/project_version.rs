//! Finds the version of a language that a project asks for.

use std::fs;
use std::path::Path;

/// The Node version that a project asks for, in a form that Volta can read.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum VoltaVersion {
    Set(String),
    /// The named file has a version that Volta can't read.
    Unreadable(&'static str),
    Unset,
}

/// Return the first line of a version file in the project or a folder above it.
pub(super) fn version_in(project_root: &Path, file: &str) -> Option<String> {
    project_root
        .ancestors()
        .find_map(|folder| fs::read_to_string(folder.join(file)).ok())
        .and_then(|content| content.lines().next().map(|line| line.trim().to_string()))
        .filter(|version| !version.is_empty())
}

/// Return whether a `.tool-versions` file in the project or a folder above it names a
/// tool.
pub(super) fn tool_versions_name(project_root: &Path, tool: &str) -> bool {
    project_root
        .ancestors()
        .filter_map(|folder| fs::read_to_string(folder.join(".tool-versions")).ok())
        .any(|content| {
            content
                .lines()
                .any(|line| line.split_whitespace().next() == Some(tool))
        })
}

/// Return the Node version that Volta has to install for a project.
pub(super) fn volta_version(project_root: &Path) -> VoltaVersion {
    if let Some(pinned) = package_field(project_root, "/volta/node") {
        return VoltaVersion::Set(pinned);
    }
    for file in [".node-version", ".nvmrc"] {
        if let Some(version) = version_in(project_root, file) {
            return match readable_by_volta(&version) {
                Some(version) => VoltaVersion::Set(version),
                None => VoltaVersion::Unreadable(file),
            };
        }
    }
    VoltaVersion::Unset
}

/// Return whether a project has a file from which fnm reads the Node version.
pub(super) fn fnm_has_a_version(project_root: &Path) -> bool {
    [".node-version", ".nvmrc"]
        .iter()
        .any(|file| project_root.join(file).is_file())
        || package_field(project_root, "/engines/node").is_some()
}

fn package_field(project_root: &Path, field: &str) -> Option<String> {
    let package = fs::read_to_string(project_root.join("package.json")).ok()?;
    let package: serde_json::Value = serde_json::from_str(&package).ok()?;
    package.pointer(field)?.as_str().map(str::to_string)
}

fn readable_by_volta(version: &str) -> Option<String> {
    let number = version.strip_prefix('v').unwrap_or(version);
    let is_number = number.starts_with(|c: char| c.is_ascii_digit())
        && number.chars().all(|c| c.is_ascii_digit() || c == '.');
    match version {
        "lts" | "lts/*" => Some("lts".to_string()),
        "node" | "latest" => Some("latest".to_string()),
        _ => is_number.then(|| number.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn project(file: &str, content: &str) -> TempDir {
        let temp = TempDir::new().unwrap();
        fs::write(temp.path().join(file), content).unwrap();
        temp
    }

    #[test]
    fn volta_gets_versions_it_can_read() {
        for (content, version) in [
            ("20.11.1\n", "20.11.1"),
            ("v20\n", "20"),
            ("lts/*\n", "lts"),
            ("node\n", "latest"),
        ] {
            assert_eq!(
                volta_version(project(".nvmrc", content).path()),
                VoltaVersion::Set(version.to_string())
            );
        }
        for content in ["lts/jod\n", "$(touch x)\n", "20; touch x\n"] {
            assert_eq!(
                volta_version(project(".nvmrc", content).path()),
                VoltaVersion::Unreadable(".nvmrc")
            );
        }
        assert_eq!(
            volta_version(project(".nvmrc", "\n").path()),
            VoltaVersion::Unset
        );
    }

    #[test]
    fn version_files_above_the_project_count() {
        let temp = project(".ruby-version", "3.2.2\n");
        fs::write(temp.path().join(".tool-versions"), "ruby 3.2.2\n").unwrap();
        let project = temp.path().join("apps/web");
        fs::create_dir_all(&project).unwrap();

        assert_eq!(
            version_in(&project, ".ruby-version").as_deref(),
            Some("3.2.2")
        );
        assert!(tool_versions_name(&project, "ruby"));
        assert!(!tool_versions_name(&project, "rub"));
    }

    #[test]
    fn fnm_reads_the_engines_field() {
        let with_engines = project("package.json", r#"{"engines": {"node": ">=20"}}"#);
        assert!(fnm_has_a_version(with_engines.path()));
        assert!(!fnm_has_a_version(project("package.json", "{}").path()));
        assert!(!fnm_has_a_version(
            project("package.json", "not json").path()
        ));
    }
}
