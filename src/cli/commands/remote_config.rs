//! Config loading shared by commands that may download remote URLs.

use std::path::Path;

use crate::config::{
    load_merged_config_with_trust_and_warnings, BivvyConfig, ExtendsResolver, RemoteTrust,
};
use crate::error::Result;
use crate::ui::UserInterface;

/// Load the merged config, asking before any `extends:` URL that is not yet
/// trusted, and show offline warnings unless `show_warnings` is false.
pub(crate) fn load_merged_config_trusted(
    project_root: &Path,
    trust: &RemoteTrust,
    ui: &mut dyn UserInterface,
    show_warnings: bool,
) -> Result<BivvyConfig> {
    let (config, warnings) = load_merged_config_with_trust_and_warnings(
        project_root,
        &ExtendsResolver::default(),
        trust.policy(),
        trust.store_path(),
        ui,
    )?;
    if show_warnings {
        for warning in &warnings {
            ui.warning(warning);
        }
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{TrustPolicy, TrustStore};
    use crate::error::BivvyError;
    use crate::ui::MockUI;
    use httpmock::prelude::*;
    use std::fs;
    use tempfile::TempDir;

    fn project_extending(url: &str) -> TempDir {
        let project = TempDir::new().unwrap();
        fs::create_dir_all(project.path().join(".bivvy")).unwrap();
        fs::write(
            project.path().join(".bivvy/config.yml"),
            format!("app_name: Consumer\nextends:\n  - url: {url}\n"),
        )
        .unwrap();
        project
    }

    #[test]
    fn refuses_unapproved_extends_without_downloading() {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200).body("app_name: Base\n");
        });
        let url = server.url("/base.yml");
        let project = project_extending(&url);
        let trust_dir = TempDir::new().unwrap();
        let trust = RemoteTrust::new(
            TrustPolicy::Reject,
            trust_dir.path().join("trusted_urls.yml"),
        );
        let mut ui = MockUI::new();

        let result = load_merged_config_trusted(project.path(), &trust, &mut ui, true);

        assert!(
            matches!(result, Err(BivvyError::UntrustedUrl { url: ref refused, .. }) if *refused == url)
        );
        mock.assert_calls(0);
    }

    #[test]
    fn trusts_and_saves_url_with_trust_all() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/base.yml");
            then.status(200)
                .body("steps:\n  lint:\n    command: cargo clippy\n");
        });
        let url = server.url("/base.yml");
        let project = project_extending(&url);
        let trust_dir = TempDir::new().unwrap();
        let trust = RemoteTrust::new(
            TrustPolicy::TrustAll,
            trust_dir.path().join("trusted_urls.yml"),
        );
        let mut ui = MockUI::new();

        let config = load_merged_config_trusted(project.path(), &trust, &mut ui, true).unwrap();

        assert!(config.steps.contains_key("lint"));
        assert!(TrustStore::load(trust.store_path())
            .unwrap()
            .is_trusted(&url));
        assert!(ui.warnings().is_empty());
    }
}
