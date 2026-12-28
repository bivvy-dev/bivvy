//! Names the files that made a step's inputs different.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Files that were added, removed or changed, of which only the first few are named.
///
/// ```
/// use std::collections::BTreeMap;
/// use bivvy::state::ChangedFiles;
///
/// let digests = |files: &[(&str, &str)]| -> BTreeMap<String, String> {
///     files.iter().map(|(path, digest)| (path.to_string(), digest.to_string())).collect()
/// };
/// let before = digests(&[("a.txt", "1"), ("b.txt", "1"), ("c.txt", "1")]);
/// let after = digests(&[("a.txt", "2"), ("c.txt", "1"), ("d.txt", "1")]);
///
/// let changed = ChangedFiles::between(&before, &after, 2).unwrap();
/// assert_eq!(changed.to_string(), "a.txt, b.txt and 1 more");
/// assert_eq!(ChangedFiles::between(&before, &before, 2), None);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFiles {
    named: Vec<String>,
    #[serde(default)]
    more: usize,
}

impl ChangedFiles {
    /// Compare the digests of files, keyed by path, and name at most `limit` files that
    /// differ. Returns `None` when no file differs.
    pub fn between(
        before: &BTreeMap<String, String>,
        after: &BTreeMap<String, String>,
        limit: usize,
    ) -> Option<Self> {
        let mut named: Vec<String> = before
            .iter()
            .filter(|(path, digest)| after.get(*path) != Some(digest))
            .map(|(path, _)| path)
            .chain(after.keys().filter(|path| !before.contains_key(*path)))
            .cloned()
            .collect();
        named.sort_unstable();
        let more = named.len().saturating_sub(limit);
        named.truncate(limit);
        (!named.is_empty()).then_some(Self { named, more })
    }
}

impl fmt::Display for ChangedFiles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.named.join(", "))?;
        match self.more {
            0 => Ok(()),
            more => write!(f, " and {more} more"),
        }
    }
}
