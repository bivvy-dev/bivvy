//! Project index management.
//!
//! This module provides the [`ProjectIndex`] for tracking all known
//! projects that Bivvy has been used with.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use super::ProjectId;

/// Index of all known projects.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectIndex {
    pub projects: HashMap<String, ProjectEntry>,

    #[serde(skip)]
    dirty_projects: HashSet<String>,

    #[serde(skip)]
    removed_projects: HashSet<String>,
}

/// Entry for a project in the index.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectEntry {
    pub path: String,
    pub git_remote: Option<String>,
    pub name: String,
    pub last_accessed: DateTime<Utc>,
}

impl ProjectIndex {
    /// Get the index file path.
    pub fn file_path() -> PathBuf {
        crate::sys::home_dir()
            .unwrap_or_else(|| PathBuf::from("~"))
            .join(".bivvy")
            .join("projects")
            .join("index.yml")
    }

    /// Load the project index.
    pub fn load() -> crate::error::Result<Self> {
        let path = Self::file_path();

        if !path.exists() {
            return Ok(Self::default());
        }

        let content = fs::read_to_string(&path)?;
        let index: Self = serde_yaml::from_str(&content).map_err(|e| {
            crate::error::BivvyError::ConfigParseError {
                path,
                message: e.to_string(),
            }
        })?;

        Ok(index)
    }

    /// Save the project index using an exclusive file lock and atomic write.
    pub fn save(&mut self) -> crate::error::Result<()> {
        self.save_to(&Self::file_path())
    }

    fn save_to(&mut self, path: &std::path::Path) -> crate::error::Result<()> {
        let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
        fs::create_dir_all(parent)?;
        let _lock = crate::sys::FileLock::lock_exclusive(&parent.join("index.lock"))?;

        let merged = if path.exists() {
            match fs::read_to_string(path)
                .ok()
                .and_then(|c| serde_yaml::from_str::<Self>(&c).ok())
            {
                Some(mut disk) => {
                    for hash in &self.removed_projects {
                        disk.projects.remove(hash);
                    }
                    for hash in &self.dirty_projects {
                        if let Some(entry) = self.projects.get(hash) {
                            disk.projects.insert(hash.clone(), entry.clone());
                        }
                    }
                    disk
                }
                None => self.clone(),
            }
        } else {
            self.clone()
        };

        let content = serde_yaml::to_string(&merged).map_err(|e| {
            crate::error::BivvyError::ConfigValidationError {
                message: format!("Failed to serialize index: {}", e),
            }
        })?;

        crate::sys::write_atomic(path, content.as_bytes())?;

        self.projects = merged.projects;
        self.dirty_projects.clear();
        self.removed_projects.clear();

        Ok(())
    }

    /// Update or add a project to the index.
    pub fn update(&mut self, project_id: &ProjectId) {
        let hash = project_id.hash().to_string();
        let entry = ProjectEntry {
            path: project_id.path().to_string_lossy().to_string(),
            git_remote: project_id.git_remote().map(String::from),
            name: project_id.name().to_string(),
            last_accessed: Utc::now(),
        };
        self.removed_projects.remove(&hash);
        self.dirty_projects.insert(hash.clone());
        self.projects.insert(hash, entry);
    }

    /// Remove projects that no longer exist on disk.
    pub fn prune(&mut self) -> Vec<String> {
        let mut removed = Vec::new();

        self.projects.retain(|hash, entry| {
            let exists = std::path::Path::new(&entry.path).exists();
            if !exists {
                removed.push(hash.clone());
            }
            exists
        });

        for hash in &removed {
            self.dirty_projects.remove(hash);
            self.removed_projects.insert(hash.clone());
        }

        removed
    }

    /// List all projects.
    pub fn list(&self) -> impl Iterator<Item = (&str, &ProjectEntry)> {
        self.projects.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Get a project by hash.
    pub fn get(&self, hash: &str) -> Option<&ProjectEntry> {
        self.projects.get(hash)
    }

    /// Number of tracked projects.
    pub fn len(&self) -> usize {
        self.projects.len()
    }

    /// Check if index is empty.
    pub fn is_empty(&self) -> bool {
        self.projects.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn project_index_default() {
        let index = ProjectIndex::default();
        assert!(index.is_empty());
    }

    #[test]
    fn project_index_update() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut index = ProjectIndex::default();
        index.update(&project);

        assert!(index.projects.contains_key(project.hash()));
        assert_eq!(index.len(), 1);
    }

    #[test]
    fn project_index_prune_removes_missing() {
        let mut index = ProjectIndex::default();
        index.projects.insert(
            "test".to_string(),
            ProjectEntry {
                path: "/nonexistent/path".to_string(),
                git_remote: None,
                name: "test".to_string(),
                last_accessed: Utc::now(),
            },
        );

        let removed = index.prune();
        assert!(removed.contains(&"test".to_string()));
        assert!(index.projects.is_empty());
    }

    #[test]
    fn project_index_prune_keeps_existing() {
        let temp = TempDir::new().unwrap();

        let mut index = ProjectIndex::default();
        index.projects.insert(
            "test".to_string(),
            ProjectEntry {
                path: temp.path().to_string_lossy().to_string(),
                git_remote: None,
                name: "test".to_string(),
                last_accessed: Utc::now(),
            },
        );

        let removed = index.prune();
        assert!(removed.is_empty());
        assert_eq!(index.len(), 1);
    }

    #[test]
    fn project_index_list() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut index = ProjectIndex::default();
        index.update(&project);

        let entries: Vec<_> = index.list().collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn project_index_get() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut index = ProjectIndex::default();
        index.update(&project);

        assert!(index.get(project.hash()).is_some());
        assert!(index.get("nonexistent").is_none());
    }

    #[test]
    fn project_entry_serializes() {
        let entry = ProjectEntry {
            path: "/path/to/project".to_string(),
            git_remote: Some("https://github.com/test/repo".to_string()),
            name: "project".to_string(),
            last_accessed: Utc::now(),
        };

        let yaml = serde_yaml::to_string(&entry).unwrap();
        assert!(yaml.contains("project"));
        assert!(yaml.contains("github.com"));
    }

    #[test]
    fn concurrent_project_index_saves_preserve_all_projects() {
        let index_dir = TempDir::new().unwrap();
        let index_path = index_dir.path().join("index.yml");
        let dir_a = TempDir::new().unwrap();
        let dir_b = TempDir::new().unwrap();
        let proj_a = ProjectId::from_path(dir_a.path()).unwrap();
        let proj_b = ProjectId::from_path(dir_b.path()).unwrap();

        let mut index_a = ProjectIndex::default();
        let mut index_b = ProjectIndex::default();

        index_a.update(&proj_a);
        index_a.save_to(&index_path).unwrap();

        index_b.update(&proj_b);
        index_b.save_to(&index_path).unwrap();

        let reloaded: ProjectIndex =
            serde_yaml::from_str(&fs::read_to_string(&index_path).unwrap()).unwrap();
        assert!(reloaded.get(proj_a.hash()).is_some());
        assert!(reloaded.get(proj_b.hash()).is_some());
    }
}
