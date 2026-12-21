//! The version of the installed git, read from `git --version`.

use std::fmt;

/// A git release version, such as 2.37.0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct GitVersion {
    major: u32,
    minor: u32,
    patch: u32,
}

/// Output of `git --version` that does not name a git version.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum GitVersionError {
    /// The output does not start with `git version` followed by a version number.
    #[error("Could not read a git version from the `git --version` output {output:?}")]
    Unrecognized {
        /// The output that was read.
        output: String,
    },
}

impl GitVersion {
    const FIRST_WITH_CURLOPT_RESOLVE: GitVersion = GitVersion::new(2, 37, 0);

    /// The version `major.minor.patch`.
    pub(crate) const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Read the version from the output of `git --version`, such as `git version 2.50.1`.
    pub(crate) fn from_version_output(output: &str) -> Result<Self, GitVersionError> {
        let trimmed = output.trim();
        Self::parse_version_number(trimmed).ok_or_else(|| GitVersionError::Unrecognized {
            output: trimmed.to_string(),
        })
    }

    /// Whether git accepts `http.curloptResolve`, which pins a host to an address.
    pub(crate) fn supports_curlopt_resolve(self) -> bool {
        self >= Self::FIRST_WITH_CURLOPT_RESOLVE
    }

    fn parse_version_number(output: &str) -> Option<Self> {
        let number = output
            .strip_prefix("git version ")?
            .split_whitespace()
            .next()?;
        let mut parts = number.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = match parts.next() {
            Some(part) => part.parse().ok()?,
            None => 0,
        };
        Some(Self::new(major, minor, patch))
    }
}

impl fmt::Display for GitVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_plain_release_versions() {
        assert_eq!(
            GitVersion::from_version_output("git version 2.37.0\n"),
            Ok(GitVersion::new(2, 37, 0))
        );
    }

    #[test]
    fn reads_vendor_suffixed_versions() {
        assert_eq!(
            GitVersion::from_version_output("git version 2.50.1 (Apple Git-155)\n"),
            Ok(GitVersion::new(2, 50, 1))
        );
        assert_eq!(
            GitVersion::from_version_output("git version 2.39.2.windows.1\n"),
            Ok(GitVersion::new(2, 39, 2))
        );
        assert_eq!(
            GitVersion::from_version_output("git version 2.37.0.rc1\n"),
            Ok(GitVersion::new(2, 37, 0))
        );
    }

    #[test]
    fn reads_versions_without_a_patch_number() {
        assert_eq!(
            GitVersion::from_version_output("git version 2.37"),
            Ok(GitVersion::new(2, 37, 0))
        );
    }

    #[test]
    fn refuses_output_that_is_not_a_git_version() {
        for output in [
            "",
            "not git",
            "git version",
            "git version two.37.0",
            "git version 2",
        ] {
            assert_eq!(
                GitVersion::from_version_output(output),
                Err(GitVersionError::Unrecognized {
                    output: output.trim().to_string()
                }),
                "{output:?}"
            );
        }
    }

    #[test]
    fn curlopt_resolve_needs_git_2_37_or_later() {
        assert!(!GitVersion::new(2, 36, 6).supports_curlopt_resolve());
        assert!(!GitVersion::new(1, 99, 0).supports_curlopt_resolve());
        assert!(GitVersion::new(2, 37, 0).supports_curlopt_resolve());
        assert!(GitVersion::new(3, 0, 0).supports_curlopt_resolve());
    }

    #[test]
    fn shows_as_dotted_numbers() {
        assert_eq!(GitVersion::new(2, 36, 6).to_string(), "2.36.6");
    }
}
