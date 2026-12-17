//! User preferences persistence.
//!
//! This module provides the [`Preferences`] struct for storing
//! saved user choices like prompt answers and skip behaviors.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use super::{ProjectId, StateStore};

/// Saved user preferences for a project.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Preferences {
    /// Saved prompt answers.
    #[serde(default)]
    pub prompts: HashMap<String, String>,

    /// Skip behavior preferences.
    #[serde(default)]
    pub skip_behavior: HashMap<String, String>,

    /// Template source preferences (for collision resolution).
    #[serde(default)]
    pub template_sources: HashMap<String, String>,

    /// Other arbitrary preferences.
    #[serde(default)]
    pub other: HashMap<String, String>,

    #[serde(skip)]
    dirty_prompts: HashSet<String>,

    #[serde(skip)]
    dirty_skip_behavior: HashSet<String>,

    #[serde(skip)]
    dirty_template_sources: HashSet<String>,
}

impl Preferences {
    /// Get the preferences file path.
    pub fn file_path(project_id: &ProjectId) -> PathBuf {
        StateStore::state_dir(project_id).join("preferences.yml")
    }

    /// Load preferences from disk.
    pub fn load(project_id: &ProjectId) -> crate::error::Result<Self> {
        let path = Self::file_path(project_id);

        if !path.exists() {
            if let Some(legacy_id) = project_id.legacy_folder_id() {
                let legacy_path = Self::file_path(&legacy_id);
                if legacy_path.exists() {
                    let mut migrated = Self::load_from_path(&legacy_path)?;
                    migrated
                        .dirty_prompts
                        .extend(migrated.prompts.keys().cloned());
                    migrated
                        .dirty_skip_behavior
                        .extend(migrated.skip_behavior.keys().cloned());
                    migrated
                        .dirty_template_sources
                        .extend(migrated.template_sources.keys().cloned());
                    if let Err(err) = migrated.save(project_id) {
                        tracing::debug!(
                            "Failed to persist migrated preferences to {}: {err}",
                            path.display()
                        );
                    }
                    return Ok(migrated);
                }
            }
            return Ok(Self::default());
        }

        Self::load_from_path(&path)
    }

    fn load_from_path(path: &std::path::Path) -> crate::error::Result<Self> {
        let content = fs::read_to_string(path)?;
        let prefs: Self = serde_yaml::from_str(&content).map_err(|e| {
            crate::error::BivvyError::ConfigParseError {
                path: path.to_path_buf(),
                message: e.to_string(),
            }
        })?;

        Ok(prefs)
    }

    /// Save preferences to disk using an exclusive file lock and atomic write.
    pub fn save(&mut self, project_id: &ProjectId) -> crate::error::Result<()> {
        let dir = StateStore::state_dir(project_id);
        fs::create_dir_all(&dir)?;
        let _lock = crate::sys::FileLock::lock_exclusive(&dir.join("preferences.lock"))?;

        let path = Self::file_path(project_id);
        let merged = if path.exists() {
            match fs::read_to_string(&path)
                .ok()
                .and_then(|c| serde_yaml::from_str::<Self>(&c).ok())
            {
                Some(mut disk) => {
                    for key in &self.dirty_prompts {
                        if let Some(val) = self.prompts.get(key) {
                            disk.prompts.insert(key.clone(), val.clone());
                        }
                    }
                    for key in &self.dirty_skip_behavior {
                        if let Some(val) = self.skip_behavior.get(key) {
                            disk.skip_behavior.insert(key.clone(), val.clone());
                        }
                    }
                    for key in &self.dirty_template_sources {
                        if let Some(val) = self.template_sources.get(key) {
                            disk.template_sources.insert(key.clone(), val.clone());
                        }
                    }
                    for (key, val) in &self.other {
                        disk.other.entry(key.clone()).or_insert_with(|| val.clone());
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
                message: format!("Failed to serialize preferences: {}", e),
            }
        })?;

        crate::sys::write_atomic(&path, content.as_bytes())?;

        self.prompts = merged.prompts;
        self.skip_behavior = merged.skip_behavior;
        self.template_sources = merged.template_sources;
        self.other = merged.other;
        self.dirty_prompts.clear();
        self.dirty_skip_behavior.clear();
        self.dirty_template_sources.clear();

        Ok(())
    }

    /// Get a saved prompt value.
    pub fn get_prompt(&self, key: &str) -> Option<&str> {
        self.prompts.get(key).map(|s| s.as_str())
    }

    /// Save a prompt value.
    pub fn set_prompt(&mut self, key: &str, value: &str) {
        self.dirty_prompts.insert(key.to_string());
        self.prompts.insert(key.to_string(), value.to_string());
    }

    /// Get skip behavior for a step.
    pub fn get_skip_behavior(&self, step: &str) -> Option<&str> {
        self.skip_behavior.get(step).map(|s| s.as_str())
    }

    /// Save skip behavior for a step.
    pub fn set_skip_behavior(&mut self, step: &str, behavior: &str) {
        self.dirty_skip_behavior.insert(step.to_string());
        self.skip_behavior
            .insert(step.to_string(), behavior.to_string());
    }

    /// Get template source for a template.
    pub fn get_template_source(&self, template: &str) -> Option<&str> {
        self.template_sources.get(template).map(|s| s.as_str())
    }

    /// Save template source preference.
    pub fn set_template_source(&mut self, template: &str, source: &str) {
        self.dirty_template_sources.insert(template.to_string());
        self.template_sources
            .insert(template.to_string(), source.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn preferences_default() {
        let prefs = Preferences::default();
        assert!(prefs.prompts.is_empty());
        assert!(prefs.skip_behavior.is_empty());
    }

    #[test]
    fn preferences_save_and_load() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut prefs = Preferences::default();
        prefs.set_prompt("install_mode", "frozen");
        prefs.set_skip_behavior("seeds", "skip_only");

        prefs.save(&project).unwrap();

        let loaded = Preferences::load(&project).unwrap();
        assert_eq!(loaded.get_prompt("install_mode"), Some("frozen"));
        assert_eq!(loaded.get_skip_behavior("seeds"), Some("skip_only"));
    }

    #[test]
    fn preferences_load_nonexistent_returns_default() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let prefs = Preferences::load(&project).unwrap();
        assert!(prefs.prompts.is_empty());
    }

    #[test]
    fn preferences_serializes_correctly() {
        let mut prefs = Preferences::default();
        prefs.set_prompt("key", "value");

        let yaml = serde_yaml::to_string(&prefs).unwrap();
        assert!(yaml.contains("key"));
        assert!(yaml.contains("value"));
    }

    #[test]
    fn preferences_template_sources() {
        let mut prefs = Preferences::default();
        prefs.set_template_source("rails", "builtin");

        assert_eq!(prefs.get_template_source("rails"), Some("builtin"));
        assert!(prefs.get_template_source("unknown").is_none());
    }

    #[test]
    fn preferences_save_uses_atomic_write() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut prefs = Preferences::default();
        prefs.set_prompt("test", "value");

        prefs.save(&project).unwrap();

        // Verify no temp file remains
        let temp_path = Preferences::file_path(&project).with_extension("yml.tmp");
        assert!(
            !temp_path.exists(),
            "Temp file should not exist after successful save"
        );

        // Verify the file was actually saved
        let loaded = Preferences::load(&project).unwrap();
        assert_eq!(loaded.get_prompt("test"), Some("value"));
    }

    #[test]
    fn concurrent_preferences_saves_preserve_all_keys() {
        let temp = TempDir::new().unwrap();
        let project = ProjectId::from_path(temp.path()).unwrap();

        let mut prefs_a = Preferences::load(&project).unwrap();
        let mut prefs_b = Preferences::load(&project).unwrap();

        prefs_a.set_prompt("mode", "fast");
        prefs_a.save(&project).unwrap();

        prefs_b.set_skip_behavior("seeds", "skip_only");
        prefs_b.save(&project).unwrap();

        let loaded = Preferences::load(&project).unwrap();
        assert_eq!(loaded.get_prompt("mode"), Some("fast"));
        assert_eq!(loaded.get_skip_behavior("seeds"), Some("skip_only"));
    }

    #[test]
    fn repo_scoped_preferences_migrates_legacy_file_without_loss() {
        use crate::state::git_tree::test_support::{init_git_dir, CleanupDir};

        let temp = TempDir::new().unwrap();
        init_git_dir(temp.path());

        let legacy_id = ProjectId::from_path(temp.path()).unwrap();
        let repo_id = ProjectId::from_repo(temp.path()).unwrap();
        assert!(repo_id.is_repo_scoped());

        let _cleanup_legacy = CleanupDir(legacy_id.state_dir());
        let _cleanup_repo = CleanupDir(repo_id.state_dir());

        let mut legacy_prefs = Preferences::default();
        legacy_prefs.set_prompt("db_name", "app_dev");
        legacy_prefs.set_skip_behavior("seeds", "skip_only");
        legacy_prefs.set_template_source("rails", "builtin");
        legacy_prefs.save(&legacy_id).unwrap();

        let legacy_file = Preferences::file_path(&legacy_id);
        let repo_file = Preferences::file_path(&repo_id);
        assert!(legacy_file.exists());
        assert!(!repo_file.exists());

        let migrated = Preferences::load(&repo_id).unwrap();
        assert_eq!(migrated.get_prompt("db_name"), Some("app_dev"));
        assert_eq!(migrated.get_skip_behavior("seeds"), Some("skip_only"));
        assert_eq!(migrated.get_template_source("rails"), Some("builtin"));

        assert!(repo_file.exists());
        assert!(legacy_file.exists());

        let reloaded = Preferences::load(&repo_id).unwrap();
        assert_eq!(reloaded.get_prompt("db_name"), Some("app_dev"));
        assert_eq!(reloaded.get_skip_behavior("seeds"), Some("skip_only"));
        assert_eq!(reloaded.get_template_source("rails"), Some("builtin"));
    }

    #[test]
    fn repo_scoped_preferences_returns_default_when_no_legacy_file_exists() {
        use crate::state::git_tree::test_support::{init_git_dir, CleanupDir};

        let temp = TempDir::new().unwrap();
        init_git_dir(temp.path());

        let repo_id = ProjectId::from_repo(temp.path()).unwrap();
        assert!(repo_id.is_repo_scoped());
        let _cleanup_repo = CleanupDir(repo_id.state_dir());

        let prefs = Preferences::load(&repo_id).unwrap();
        assert!(prefs.prompts.is_empty());
        assert!(prefs.skip_behavior.is_empty());
        assert!(prefs.template_sources.is_empty());
        assert!(!Preferences::file_path(&repo_id).exists());
    }
}
