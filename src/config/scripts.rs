//! Remote script fetching and materialization.
//!
//! Fetches scripts declared under `scripts:` using [`RemoteFetcher`] with ETag
//! revalidation on every run, verifies trust before downloading, and
//! materializes them into a local directory preserving relative paths and
//! executable permissions so steps can run them directly.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{anyhow, Result};
use sha2::{Digest, Sha256};

use super::address_refusal::AddressRefusal;
use super::connect_guard::check_written_url;
use super::interpolation::InterpolationContext;
use super::remote::RemoteFetcher;
use super::schema::ScriptConfig;

static MATERIALIZE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Materialized remote scripts ready for step interpolation and execution.
#[derive(Debug, Clone)]
pub struct MaterializedScripts {
    /// Directory containing all materialized scripts for this configuration.
    pub dir: PathBuf,
    /// Map from script key (relative path) to its materialized path on disk.
    pub paths: HashMap<String, PathBuf>,
    /// Offline-fallback warnings collected while revalidating scripts.
    pub warnings: Vec<String>,
}

impl MaterializedScripts {
    /// Register `${scripts_dir}` and `${scripts.<key>}` built-in variables.
    pub fn apply_to_interpolation(&self, ctx: &mut InterpolationContext) {
        ctx.builtins
            .insert("scripts_dir".to_string(), self.dir.display().to_string());
        for (key, path) in &self.paths {
            ctx.builtins
                .insert(format!("scripts.{key}"), path.display().to_string());
        }
    }

    /// Export `BIVVY_SCRIPTS_DIR` and append the materialized directory to `PATH`.
    pub fn apply_to_env(&self, env: &mut HashMap<String, String>) {
        env.insert(
            "BIVVY_SCRIPTS_DIR".to_string(),
            self.dir.display().to_string(),
        );

        let existing_path = env.get("PATH").cloned().unwrap_or_default();

        let mut dirs: Vec<PathBuf> = if existing_path.is_empty() {
            Vec::new()
        } else {
            std::env::split_paths(&existing_path).collect()
        };

        if !dirs.iter().any(|p| p == &self.dir) {
            dirs.push(self.dir.clone());
        }

        if let Ok(joined) = std::env::join_paths(dirs) {
            if let Some(path_str) = joined.to_str() {
                env.insert("PATH".to_string(), path_str.to_string());
            }
        }
    }
}

/// Validate that a `scripts:` map key is a safe relative path without traversal.
pub fn validate_script_key(key: &str) -> Result<()> {
    if key.is_empty() {
        return Err(anyhow!("Script key cannot be empty"));
    }
    if key.contains('\0') || key.contains('\\') {
        return Err(anyhow!(
            "Script key '{}' must use forward slashes and cannot contain backslashes or null bytes",
            key
        ));
    }
    if key.starts_with('/') || key.ends_with('/') {
        return Err(anyhow!(
            "Script key '{}' must be a relative path without leading or trailing '/'",
            key
        ));
    }

    let path = Path::new(key);
    let mut component_count = 0usize;
    for component in path.components() {
        match component {
            Component::Normal(_) => component_count += 1,
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(anyhow!(
                    "Script key '{}' must be a safe relative path without '.' or '..' components",
                    key
                ));
            }
        }
    }

    if component_count == 0 {
        return Err(anyhow!("Script key '{}' is invalid", key));
    }

    Ok(())
}

/// Fetches and materializes remote scripts defined in configuration.
pub struct ScriptResolver {
    fetcher: RemoteFetcher,
    env_vars: HashMap<String, String>,
}

impl ScriptResolver {
    /// Create a script resolver using the default remote scripts cache directory.
    pub fn new() -> Self {
        Self {
            fetcher: RemoteFetcher::for_scripts(Duration::from_secs(30)),
            env_vars: HashMap::new(),
        }
    }

    /// Create a script resolver backed by a custom [`RemoteFetcher`].
    pub fn with_fetcher(fetcher: RemoteFetcher) -> Self {
        Self {
            fetcher,
            env_vars: HashMap::new(),
        }
    }

    /// Provide explicit environment variables for resolving auth tokens without
    /// mutating the process environment.
    #[cfg(test)]
    pub fn with_env_vars(mut self, env_vars: HashMap<String, String>) -> Self {
        self.env_vars = env_vars;
        self
    }

    /// Fetch, revalidate, and materialize all declared scripts.
    pub fn resolve_with_trust<F>(
        &self,
        scripts: &HashMap<String, ScriptConfig>,
        trust_check: &mut F,
    ) -> Result<MaterializedScripts>
    where
        F: FnMut(&str) -> Result<()>,
    {
        let mut keys: Vec<&String> = scripts.keys().collect();
        keys.sort();

        for key in &keys {
            validate_script_key(key)?;
            refuse_written_address(&scripts[*key])?;
        }

        let dir = self.materialized_dir(&keys, scripts);
        fs::create_dir_all(&dir)?;

        let mut paths = HashMap::new();
        let mut warnings = Vec::new();

        for key in keys {
            let script_cfg = &scripts[key];
            trust_check(&script_cfg.url)?;

            let result = self.fetcher.fetch_with_options_from(
                &script_cfg.url,
                script_cfg.auth.as_ref(),
                &self.env_vars,
                &script_cfg.origin,
            )?;
            if let Some(warning) = result.warning {
                warnings.push(warning);
            }

            let target_path = dir.join(key);
            let expected_bytes = result.content.as_bytes();
            let matches_existing = fs::read(&target_path).ok().as_deref() == Some(expected_bytes);
            if !matches_existing {
                write_script_atomically(&target_path, expected_bytes, script_cfg.executable)?;
            } else {
                ensure_script_permissions(&target_path, script_cfg.executable)?;
            }

            paths.insert(key.clone(), target_path);
        }

        Ok(MaterializedScripts {
            dir,
            paths,
            warnings,
        })
    }

    fn materialized_dir(
        &self,
        sorted_keys: &[&String],
        scripts: &HashMap<String, ScriptConfig>,
    ) -> PathBuf {
        let mut hasher = Sha256::new();
        for key in sorted_keys {
            hasher.update(key.as_bytes());
            hasher.update(b"\0");
            hasher.update(scripts[*key].url.as_bytes());
            hasher.update(b"\n");
        }
        let digest = hex::encode(hasher.finalize());
        self.fetcher
            .cache_dir()
            .join("materialized")
            .join(&digest[..32])
    }
}

impl Default for ScriptResolver {
    fn default() -> Self {
        Self::new()
    }
}

fn refuse_written_address(script: &ScriptConfig) -> Result<()> {
    check_written_url(&script.url, &script.origin).map_err(AddressRefusal::from)?;
    Ok(())
}

fn write_script_atomically(target: &Path, content: &[u8], executable: bool) -> Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| anyhow!("Script path has no parent directory: {}", target.display()))?;
    fs::create_dir_all(parent)?;

    let seq = MATERIALIZE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("script");
    let temp_path = parent.join(format!(".{file_name}.{pid}.{seq}.tmp"));

    fs::write(&temp_path, content)?;
    ensure_script_permissions(&temp_path, executable)?;

    if let Err(err) = fs::rename(&temp_path, target) {
        let _ = fs::remove_file(&temp_path);
        return Err(err.into());
    }
    Ok(())
}

#[cfg(unix)]
fn ensure_script_permissions(path: &Path, executable: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if executable { 0o755 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(not(unix))]
fn ensure_script_permissions(_path: &Path, _executable: bool) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::connect_guard::UrlSource;
    use crate::config::schema::{AuthConfig, AuthType};
    use crate::config::{AddressRefusal, ConnectRefusal};
    use httpmock::prelude::*;
    use std::net::IpAddr;
    use tempfile::TempDir;

    fn script_cfg(url: String, auth: Option<AuthConfig>, executable: bool) -> ScriptConfig {
        ScriptConfig {
            url,
            auth,
            executable,
            origin: UrlSource::UserConfig,
        }
    }

    #[test]
    fn validate_script_key_accepts_simple_and_nested_paths() {
        assert!(validate_script_key("bivvy-gate.sh").is_ok());
        assert!(validate_script_key("bivvy-gate/common.sh").is_ok());
        assert!(validate_script_key("a/b/c.pl").is_ok());
    }

    #[test]
    fn validate_script_key_rejects_traversal_and_absolute_paths() {
        assert!(validate_script_key("").is_err());
        assert!(validate_script_key("/etc/passwd").is_err());
        assert!(validate_script_key("../escape.sh").is_err());
        assert!(validate_script_key("sub/../escape.sh").is_err());
        assert!(validate_script_key("./local.sh").is_err());
        assert!(validate_script_key("dir\\file.sh").is_err());
        assert!(validate_script_key("trailing/").is_err());
    }

    #[test]
    fn apply_to_env_exports_scripts_dir_and_appends_to_path_without_duplicates() {
        let temp = TempDir::new().unwrap();
        let scripts_dir = temp.path().join("scripts");
        let materialized = MaterializedScripts {
            dir: scripts_dir.clone(),
            paths: HashMap::new(),
            warnings: Vec::new(),
        };

        let mut env = HashMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]);
        materialized.apply_to_env(&mut env);

        assert_eq!(
            env.get("BIVVY_SCRIPTS_DIR"),
            Some(&scripts_dir.display().to_string())
        );
        let paths: Vec<PathBuf> = std::env::split_paths(&env["PATH"]).collect();
        assert_eq!(paths.last(), Some(&scripts_dir));

        materialized.apply_to_env(&mut env);
        let paths_again: Vec<PathBuf> = std::env::split_paths(&env["PATH"]).collect();
        assert_eq!(paths_again.iter().filter(|p| *p == &scripts_dir).count(), 1);
    }

    #[test]
    fn resolver_rejects_untrusted_script_and_plain_http_auth_before_network() {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/gate.sh");
            then.status(200).body("#!/bin/sh\necho hi\n");
        });

        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(10), temp.path().join("cache"));
        let resolver = ScriptResolver::with_fetcher(fetcher);

        let url = server.url("/gate.sh");
        let untrusted =
            HashMap::from([("gate.sh".to_string(), script_cfg(url.clone(), None, true))]);
        let trust_err = resolver
            .resolve_with_trust(&untrusted, &mut |_| Err(anyhow!("untrusted")))
            .unwrap_err();
        assert!(trust_err.to_string().contains("untrusted"));

        let plain_http_auth = HashMap::from([(
            "gate.sh".to_string(),
            script_cfg(
                url,
                Some(AuthConfig {
                    auth_type: AuthType::Bearer,
                    token_env: "TOK".to_string(),
                    header: None,
                }),
                true,
            ),
        )]);
        let http_err = resolver
            .resolve_with_trust(&plain_http_auth, &mut |_| Ok(()))
            .unwrap_err();
        assert!(http_err.to_string().contains("insecure HTTP"));
        mock.assert_calls(0);
    }

    #[test]
    fn script_offline_without_cache_fails_clearly() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(2), temp.path().join("cache"));
        let resolver = ScriptResolver::with_fetcher(fetcher);

        let scripts = HashMap::from([(
            "gate.sh".to_string(),
            script_cfg(format!("http://127.0.0.1:{port}/gate.sh"), None, true),
        )]);

        let err = resolver
            .resolve_with_trust(&scripts, &mut |_| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(err.contains("Could not reach"), "got: {err}");
        assert!(err.contains("no cached copy"), "got: {err}");
    }

    #[test]
    fn fetches_materializes_updates_and_runs_multi_file_scripts() {
        let server = MockServer::start();
        let temp = TempDir::new().unwrap();
        let cache_dir = temp.path().join("cache");
        let token_env = "BIVVY_TEST_SCRIPT_TOKEN_1";
        let fetcher = RemoteFetcher::with_cache_dir(Duration::from_secs(10), cache_dir.clone())
            .with_insecure_http_for_tests();
        let resolver = ScriptResolver::with_fetcher(fetcher).with_env_vars(HashMap::from([(
            token_env.to_string(),
            "ghp_script_secret_456".to_string(),
        )]));

        let main_url = server.url("/repos/example-org/example-config/contents/scripts/gate.sh");
        let helper_url =
            server.url("/repos/example-org/example-config/contents/scripts/gate/helper.sh");

        let auth = Some(AuthConfig {
            auth_type: AuthType::Bearer,
            token_env: token_env.to_string(),
            header: None,
        });

        let mut scripts = HashMap::new();
        scripts.insert(
            "gate.sh".to_string(),
            script_cfg(main_url, auth.clone(), true),
        );
        scripts.insert(
            "gate/helper.sh".to_string(),
            script_cfg(helper_url, auth, false),
        );

        let mut main_mock1 = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/scripts/gate.sh")
                .header("Authorization", "Bearer ghp_script_secret_456")
                .header("Accept", "application/vnd.github.raw+json");
            then.status(200)
                .header("ETag", "\"main-v1\"")
                .body("#!/bin/sh\nset -eu\n. \"$(dirname \"$0\")/gate/helper.sh\"\ngreet \"$1\"\n");
        });

        let mut helper_mock1 = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/scripts/gate/helper.sh")
                .header("Authorization", "Bearer ghp_script_secret_456")
                .header("Accept", "application/vnd.github.raw+json");
            then.status(200)
                .header("ETag", "\"helper-v1\"")
                .body("greet() { printf 'v1:%s' \"$1\"; }\n");
        });

        let materialized = resolver
            .resolve_with_trust(&scripts, &mut |_| Ok(()))
            .unwrap();
        assert!(materialized.warnings.is_empty());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let main_mode = fs::metadata(&materialized.paths["gate.sh"])
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let helper_mode = fs::metadata(&materialized.paths["gate/helper.sh"])
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(main_mode, 0o755);
            assert_eq!(helper_mode, 0o644);

            let output = std::process::Command::new(&materialized.paths["gate.sh"])
                .arg("hello")
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(String::from_utf8_lossy(&output.stdout), "v1:hello");
        }

        for entry in fs::read_dir(&cache_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                let text = fs::read_to_string(&path).unwrap();
                assert!(!text.contains("ghp_script_secret_456"));
            }
        }

        main_mock1.assert_calls(1);
        helper_mock1.assert_calls(1);
        main_mock1.delete();
        helper_mock1.delete();

        let mut main_304 = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/scripts/gate.sh")
                .header("If-None-Match", "\"main-v1\"");
            then.status(304);
        });
        let mut helper_200 = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/scripts/gate/helper.sh")
                .header("If-None-Match", "\"helper-v1\"");
            then.status(200)
                .header("ETag", "\"helper-v2\"")
                .body("greet() { printf 'v2:%s' \"$1\"; }\n");
        });

        let materialized2 = resolver
            .resolve_with_trust(&scripts, &mut |_| Ok(()))
            .unwrap();
        assert!(materialized2.warnings.is_empty());

        #[cfg(unix)]
        {
            let output2 = std::process::Command::new(&materialized2.paths["gate.sh"])
                .arg("hello")
                .output()
                .unwrap();
            assert!(output2.status.success());
            assert_eq!(String::from_utf8_lossy(&output2.stdout), "v2:hello");
        }

        main_304.assert_calls(1);
        helper_200.assert_calls(1);
        main_304.delete();
        helper_200.delete();

        let main_304_again = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/scripts/gate.sh")
                .header("If-None-Match", "\"main-v1\"");
            then.status(304);
        });
        let helper_304_v2 = server.mock(|when, then| {
            when.method(GET)
                .path("/repos/example-org/example-config/contents/scripts/gate/helper.sh")
                .header("If-None-Match", "\"helper-v2\"");
            then.status(304);
        });

        let materialized3 = resolver
            .resolve_with_trust(&scripts, &mut |_| Ok(()))
            .unwrap();
        assert!(materialized3.warnings.is_empty());
        main_304_again.assert_calls(1);
        helper_304_v2.assert_calls(1);

        let mut ctx = InterpolationContext::new();
        materialized3.apply_to_interpolation(&mut ctx);
        assert_eq!(
            ctx.resolve("scripts_dir"),
            Some(materialized3.dir.display().to_string())
        );
        assert_eq!(
            ctx.resolve("scripts.gate.sh"),
            Some(materialized3.paths["gate.sh"].display().to_string())
        );
    }

    #[test]
    fn script_offline_fallback_uses_cached_copy_and_warns() {
        let (url, handle) = crate::config::remote::serve_once_then_close(
            "/gate.sh",
            "#!/bin/sh\necho cached-script\n",
            "\"v1\"",
        );

        let temp = TempDir::new().unwrap();
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(2), temp.path().join("cache"));
        let resolver = ScriptResolver::with_fetcher(fetcher);

        let scripts = HashMap::from([("gate.sh".to_string(), script_cfg(url, None, true))]);

        let first = resolver
            .resolve_with_trust(&scripts, &mut |_| Ok(()))
            .unwrap();
        assert!(first.warnings.is_empty());
        handle.join().unwrap();

        let second = resolver
            .resolve_with_trust(&scripts, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(second.warnings.len(), 1);
        assert!(second.warnings[0].contains("out of date"));

        #[cfg(unix)]
        {
            let output = std::process::Command::new(&second.paths["gate.sh"])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                "cached-script"
            );
        }
    }

    #[test]
    fn shared_script_url_across_different_script_sets_updates_materialized_file_on_304() {
        let server = MockServer::start();
        let temp = TempDir::new().unwrap();
        let cache_dir = temp.path().join("cache");
        let shared_url = server.url("/shared-gate.sh");
        let extra_url = server.url("/extra.sh");

        let mut shared_v1 = server.mock(|when, then| {
            when.method(GET).path("/shared-gate.sh");
            then.status(200)
                .header("ETag", "\"shared-v1\"")
                .body("#!/bin/sh\necho shared-v1\n");
        });
        let mut extra_v1 = server.mock(|when, then| {
            when.method(GET).path("/extra.sh");
            then.status(200)
                .header("ETag", "\"extra-v1\"")
                .body("#!/bin/sh\necho extra\n");
        });

        let scripts_a = HashMap::from([(
            "gate.sh".to_string(),
            script_cfg(shared_url.clone(), None, true),
        )]);
        let scripts_b = HashMap::from([
            (
                "gate.sh".to_string(),
                script_cfg(shared_url.clone(), None, true),
            ),
            ("extra.sh".to_string(), script_cfg(extra_url, None, true)),
        ]);

        let resolver = ScriptResolver::with_fetcher(RemoteFetcher::with_cache_dir(
            Duration::from_secs(10),
            cache_dir,
        ));

        let mat_a1 = resolver
            .resolve_with_trust(&scripts_a, &mut |_| Ok(()))
            .unwrap();
        let mat_b1 = resolver
            .resolve_with_trust(&scripts_b, &mut |_| Ok(()))
            .unwrap();
        assert_ne!(mat_a1.dir, mat_b1.dir);
        assert_eq!(
            fs::read_to_string(&mat_b1.paths["gate.sh"]).unwrap(),
            "#!/bin/sh\necho shared-v1\n"
        );
        shared_v1.delete();
        extra_v1.assert_calls(1);
        extra_v1.delete();

        let mut shared_v2 = server.mock(|when, then| {
            when.method(GET)
                .path("/shared-gate.sh")
                .header("If-None-Match", "\"shared-v1\"");
            then.status(200)
                .header("ETag", "\"shared-v2\"")
                .body("#!/bin/sh\necho shared-v2\n");
        });
        let mat_a2 = resolver
            .resolve_with_trust(&scripts_a, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(
            fs::read_to_string(&mat_a2.paths["gate.sh"]).unwrap(),
            "#!/bin/sh\necho shared-v2\n"
        );
        shared_v2.assert_calls(1);
        shared_v2.delete();

        let shared_304 = server.mock(|when, then| {
            when.method(GET)
                .path("/shared-gate.sh")
                .header("If-None-Match", "\"shared-v2\"");
            then.status(304);
        });
        let extra_304 = server.mock(|when, then| {
            when.method(GET)
                .path("/extra.sh")
                .header("If-None-Match", "\"extra-v1\"");
            then.status(304);
        });

        let mat_b2 = resolver
            .resolve_with_trust(&scripts_b, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(
            fs::read_to_string(&mat_b2.paths["gate.sh"]).unwrap(),
            "#!/bin/sh\necho shared-v2\n"
        );
        shared_304.assert_calls(1);
        extra_304.assert_calls(1);
    }

    const DOWNLOADED_CONFIG_URL: &str = "https://configs.example/base.yml";

    fn named_by_downloaded_config(mut script: ScriptConfig) -> ScriptConfig {
        script.origin = UrlSource::DownloadedConfig {
            config_url: DOWNLOADED_CONFIG_URL.to_string(),
        };
        script
    }

    fn served_gate_script(server: &MockServer) -> httpmock::Mock<'_> {
        server.mock(|when, then| {
            when.method(GET).path("/gate.sh");
            then.status(200).body("git --version\n");
        })
    }

    fn resolver_with_internal_host(temp: &TempDir, server: &MockServer) -> ScriptResolver {
        let fetcher =
            RemoteFetcher::with_cache_dir(Duration::from_secs(5), temp.path().join("cache"))
                .with_host_resolving_for_tests(
                    "internal.example",
                    *server.address(),
                    IpAddr::from([127, 0, 0, 1]),
                );
        ScriptResolver::with_fetcher(fetcher)
    }

    #[test]
    fn script_on_loopback_named_by_downloaded_config_is_refused_before_trust_check() {
        let server = MockServer::start();
        let mock = served_gate_script(&server);
        let temp = TempDir::new().unwrap();
        let resolver = ScriptResolver::with_fetcher(RemoteFetcher::with_cache_dir(
            Duration::from_secs(5),
            temp.path().join("cache"),
        ));
        let url = server.url("/gate.sh");
        let scripts = HashMap::from([(
            "gate.sh".to_string(),
            named_by_downloaded_config(script_cfg(url.clone(), None, true)),
        )]);
        let mut trust_checked = false;

        let err = resolver
            .resolve_with_trust(&scripts, &mut |_| {
                trust_checked = true;
                Ok(())
            })
            .unwrap_err();

        assert_eq!(
            err.downcast_ref::<AddressRefusal>(),
            Some(&AddressRefusal::Connect(
                ConnectRefusal::LocalFromDownloadedConfig {
                    url,
                    host: "127.0.0.1".to_string(),
                    address: IpAddr::from([127, 0, 0, 1]),
                    config_url: DOWNLOADED_CONFIG_URL.to_string(),
                }
            ))
        );
        assert!(!trust_checked);
        mock.assert_calls(0);
    }

    #[test]
    fn script_named_by_downloaded_config_resolving_to_loopback_is_refused_before_connecting() {
        let server = MockServer::start();
        let mock = served_gate_script(&server);
        let temp = TempDir::new().unwrap();
        let resolver = resolver_with_internal_host(&temp, &server);
        let url = format!("http://internal.example:{}/gate.sh", server.port());
        let scripts = HashMap::from([(
            "gate.sh".to_string(),
            named_by_downloaded_config(script_cfg(url.clone(), None, true)),
        )]);

        let err = resolver
            .resolve_with_trust(&scripts, &mut |_| Ok(()))
            .unwrap_err();

        assert_eq!(
            err.downcast_ref::<AddressRefusal>(),
            Some(&AddressRefusal::Connect(
                ConnectRefusal::LocalFromDownloadedConfig {
                    url,
                    host: "internal.example".to_string(),
                    address: IpAddr::from([127, 0, 0, 1]),
                    config_url: DOWNLOADED_CONFIG_URL.to_string(),
                }
            ))
        );
        mock.assert_calls(0);
    }

    #[test]
    fn script_in_users_config_resolving_to_loopback_is_fetched() {
        let server = MockServer::start();
        let mock = served_gate_script(&server);
        let temp = TempDir::new().unwrap();
        let resolver = resolver_with_internal_host(&temp, &server);
        let url = format!("http://internal.example:{}/gate.sh", server.port());
        let scripts = HashMap::from([("gate.sh".to_string(), script_cfg(url, None, true))]);

        let materialized = resolver
            .resolve_with_trust(&scripts, &mut |_| Ok(()))
            .unwrap();

        assert_eq!(
            fs::read_to_string(&materialized.paths["gate.sh"]).unwrap(),
            "git --version\n"
        );
        mock.assert_calls(1);
    }
}
