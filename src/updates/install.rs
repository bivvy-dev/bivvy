//! Install method detection and structured update commands.

use std::env;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// Raw Homebrew formula URL used for Homebrew installs and upgrades.
pub const HOMEBREW_FORMULA_URL: &str =
    "https://raw.githubusercontent.com/bivvy-dev/bivvy/main/dist/homebrew/bivvy.rb";

/// Default curl installer script URL.
pub const CURL_INSTALL_SCRIPT_URL: &str = "https://bivvy.dev/install";

const CURL_INSTALL_SHELL_SNIPPET: &str =
    "set -e; script=$(curl -fsSL \"$1\"); printf '%s\\n' \"$script\" | sh";

/// A structured command for updating bivvy without whitespace splitting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCommand {
    program: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    display: String,
}

impl UpdateCommand {
    /// Create an update command with a program and argument list.
    pub fn new(program: impl Into<String>, args: Vec<String>) -> Self {
        let program = program.into();
        let display = if args.is_empty() {
            program.clone()
        } else {
            format!("{} {}", program, args.join(" "))
        };
        Self {
            program,
            args,
            env: Vec::new(),
            display,
        }
    }

    /// Add an environment variable to pass when executing this command.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Override the human-readable display representation of this command.
    pub fn with_display(mut self, display: impl Into<String>) -> Self {
        self.display = display.into();
        self
    }

    /// Executable program name or path.
    pub fn program(&self) -> &str {
        &self.program
    }

    /// Argument list passed directly to the executable.
    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// Extra environment variables set when running the command.
    pub fn env(&self) -> &[(String, String)] {
        &self.env
    }

    /// Human-readable command string for display to users.
    pub fn display(&self) -> &str {
        &self.display
    }

    /// Build a `std::process::Command` ready to execute.
    pub fn to_command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        for (key, value) in &self.env {
            cmd.env(key, value);
        }
        cmd
    }
}

impl fmt::Display for UpdateCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display)
    }
}

/// How bivvy was installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallMethod {
    /// Installed via the curl installer script into `install_dir`.
    Curl {
        /// Directory containing the installed `bivvy` binary.
        install_dir: PathBuf,
    },
    /// Installed via Homebrew from the raw formula URL.
    Homebrew,
    /// Installed via `cargo install`.
    Cargo,
    /// Installed via RubyGems (`gem install bivvy`).
    Gem,
    /// Installed via Python pip (`pip install bivvy`).
    Pip {
        /// Python interpreter for the environment containing bivvy, if resolved.
        python: Option<PathBuf>,
    },
    /// Downloaded binary or built from source in a custom location.
    Manual {
        /// Path to the running executable.
        path: PathBuf,
    },
    /// Could not determine install method.
    Unknown,
}

impl InstallMethod {
    /// Build the structured update command for this install method.
    pub fn update_command(&self) -> Option<UpdateCommand> {
        self.update_command_for_version(None)
    }

    /// Build the structured update command for this install method, pinning a target version where supported.
    pub fn update_command_for_version(&self, version: Option<&str>) -> Option<UpdateCommand> {
        match self {
            InstallMethod::Curl { install_dir } => {
                let script_url = configured_install_script_url();
                let mut cmd = UpdateCommand::new(
                    "sh",
                    vec![
                        "-c".to_string(),
                        CURL_INSTALL_SHELL_SNIPPET.to_string(),
                        "_".to_string(),
                        script_url.clone(),
                    ],
                )
                .with_env(
                    "BIVVY_INSTALL_DIR",
                    install_dir.to_string_lossy().into_owned(),
                );

                if let Some(ver) = version {
                    cmd = cmd.with_env("BIVVY_VERSION", ver);
                }

                let display = format_curl_display(install_dir, &script_url);
                Some(cmd.with_display(display))
            }
            InstallMethod::Homebrew => Some(UpdateCommand::new(
                "brew",
                vec![
                    "install".to_string(),
                    "--force".to_string(),
                    HOMEBREW_FORMULA_URL.to_string(),
                ],
            )),
            InstallMethod::Cargo => Some(UpdateCommand::new(
                "cargo",
                vec![
                    "install".to_string(),
                    "bivvy".to_string(),
                    "--force".to_string(),
                ],
            )),
            InstallMethod::Gem => Some(UpdateCommand::new(
                "gem",
                vec!["update".to_string(), "bivvy".to_string()],
            )),
            InstallMethod::Pip { python } => match python {
                Some(py) => {
                    let program = py.to_string_lossy().into_owned();
                    let display =
                        format!("{} -m pip install --upgrade bivvy", shell_quote(&program));
                    Some(
                        UpdateCommand::new(
                            program,
                            vec![
                                "-m".to_string(),
                                "pip".to_string(),
                                "install".to_string(),
                                "--upgrade".to_string(),
                                "bivvy".to_string(),
                            ],
                        )
                        .with_display(display),
                    )
                }
                None => Some(UpdateCommand::new(
                    "pip",
                    vec![
                        "install".to_string(),
                        "--upgrade".to_string(),
                        "bivvy".to_string(),
                    ],
                )),
            },
            InstallMethod::Manual { .. } | InstallMethod::Unknown => None,
        }
    }

    /// Return the exact command a user should run to update manually.
    pub fn manual_update_command(&self) -> String {
        if let Some(cmd) = self.update_command() {
            return cmd.display().to_string();
        }

        if cfg!(windows) {
            return "cargo install bivvy --force".to_string();
        }

        match self {
            InstallMethod::Manual { path } => match path.parent() {
                Some(dir) if !dir.as_os_str().is_empty() => format!(
                    "BIVVY_INSTALL_DIR={} curl -fsSL {} | sh",
                    shell_quote(&dir.to_string_lossy()),
                    CURL_INSTALL_SCRIPT_URL
                ),
                _ => format!("curl -fsSL {} | sh", CURL_INSTALL_SCRIPT_URL),
            },
            _ => format!("curl -fsSL {} | sh", CURL_INSTALL_SCRIPT_URL),
        }
    }

    /// Check if this method supports automatic updates.
    pub fn supports_auto_update(&self) -> bool {
        matches!(
            self,
            InstallMethod::Curl { .. }
                | InstallMethod::Homebrew
                | InstallMethod::Cargo
                | InstallMethod::Gem
                | InstallMethod::Pip { .. }
        )
    }

    /// Get a human-readable name for this install method.
    pub fn name(&self) -> &str {
        match self {
            InstallMethod::Curl { .. } => "curl",
            InstallMethod::Homebrew => "homebrew",
            InstallMethod::Cargo => "cargo",
            InstallMethod::Gem => "gem",
            InstallMethod::Pip { .. } => "pip",
            InstallMethod::Manual { .. } => "manual",
            InstallMethod::Unknown => "unknown",
        }
    }
}

fn configured_install_script_url() -> String {
    env::var("BIVVY_INSTALL_SCRIPT_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| CURL_INSTALL_SCRIPT_URL.to_string())
}

fn format_curl_display(install_dir: &Path, script_url: &str) -> String {
    let is_default_dir = crate::sys::home_dir()
        .map(|home| path_equals_dir(install_dir, &home.join(".local").join("bin")))
        .unwrap_or(false);

    if is_default_dir {
        format!("curl -fsSL {} | sh", script_url)
    } else {
        format!(
            "BIVVY_INSTALL_DIR={} curl -fsSL {} | sh",
            shell_quote(&install_dir.to_string_lossy()),
            script_url
        )
    }
}

fn shell_quote(value: &str) -> String {
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '~' | ':'))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[derive(Debug, Default)]
struct DetectionContext {
    home_dir: Option<PathBuf>,
    cargo_home: Option<PathBuf>,
    homebrew_prefix: Option<PathBuf>,
    homebrew_cellar: Option<PathBuf>,
    gem_home: Option<PathBuf>,
    gem_path: Option<String>,
    bivvy_install_dir: Option<PathBuf>,
    check_brew_cli: bool,
    allow_curl_install: bool,
}

impl DetectionContext {
    fn from_env() -> Self {
        Self {
            home_dir: crate::sys::home_dir(),
            cargo_home: env_path("CARGO_HOME"),
            homebrew_prefix: env_path("HOMEBREW_PREFIX"),
            homebrew_cellar: env_path("HOMEBREW_CELLAR"),
            gem_home: env_path("GEM_HOME"),
            gem_path: env::var("GEM_PATH").ok().filter(|s| !s.trim().is_empty()),
            bivvy_install_dir: env_path("BIVVY_INSTALL_DIR"),
            check_brew_cli: true,
            allow_curl_install: cfg!(unix),
        }
    }
}

fn env_path(var: &str) -> Option<PathBuf> {
    env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Detect how bivvy was installed.
pub fn detect_install_method() -> InstallMethod {
    let exe_path = match env::current_exe() {
        Ok(path) => path,
        Err(_) => return InstallMethod::Unknown,
    };

    let ctx = DetectionContext::from_env();
    detect_install_method_for_path(&exe_path, &ctx)
}

fn detect_install_method_for_path(exe_path: &Path, ctx: &DetectionContext) -> InstallMethod {
    if is_gem_install(exe_path, ctx) {
        return InstallMethod::Gem;
    }

    if let Some(pip_method) = detect_pip_install(exe_path) {
        return pip_method;
    }

    if is_cargo_install(exe_path, ctx) {
        return InstallMethod::Cargo;
    }

    if is_homebrew_install(exe_path, ctx) {
        return InstallMethod::Homebrew;
    }

    if let Some(install_dir) = curl_install_dir(exe_path, ctx) {
        return InstallMethod::Curl { install_dir };
    }

    InstallMethod::Manual {
        path: exe_path.to_path_buf(),
    }
}

fn path_is_within(path: &Path, dir: &Path) -> bool {
    if path.starts_with(dir) {
        return true;
    }

    match (fs::canonicalize(path), fs::canonicalize(dir)) {
        (Ok(canon_path), Ok(canon_dir)) => canon_path.starts_with(&canon_dir),
        _ => false,
    }
}

fn path_equals_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }

    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn normal_components(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

fn is_gem_install(exe_path: &Path, ctx: &DetectionContext) -> bool {
    let parts = normal_components(exe_path);

    for pair in parts.windows(2) {
        if pair[0].eq_ignore_ascii_case("gems")
            && (pair[1].eq_ignore_ascii_case("bivvy") || pair[1].starts_with("bivvy-"))
        {
            return true;
        }
    }

    if parts.len() >= 2 {
        let parent = &parts[parts.len() - 2];
        let file = &parts[parts.len() - 1];
        if parent.eq_ignore_ascii_case("exe")
            && (file.eq_ignore_ascii_case("bivvy-bin")
                || file.eq_ignore_ascii_case("bivvy-bin.exe"))
        {
            return true;
        }
    }

    if let Some(gem_home) = &ctx.gem_home {
        if path_is_within(exe_path, gem_home) {
            return true;
        }
    }

    if let Some(gem_path) = &ctx.gem_path {
        let sep = if cfg!(windows) { ';' } else { ':' };
        for entry in gem_path.split(sep).filter(|s| !s.is_empty()) {
            if path_is_within(exe_path, Path::new(entry)) {
                return true;
            }
        }
    }

    false
}

fn detect_pip_install(exe_path: &Path) -> Option<InstallMethod> {
    if !is_pip_install(exe_path) {
        return None;
    }
    let python = find_pip_python(exe_path);
    Some(InstallMethod::Pip { python })
}

fn is_pip_install(exe_path: &Path) -> bool {
    let parts = normal_components(exe_path);
    for pair in parts.windows(2) {
        let is_packages_dir = pair[0].eq_ignore_ascii_case("site-packages")
            || pair[0].eq_ignore_ascii_case("dist-packages");
        if is_packages_dir && pair[1].eq_ignore_ascii_case("bivvy") {
            return true;
        }
    }
    false
}

fn pip_env_info(exe_path: &Path) -> Option<(PathBuf, Option<String>)> {
    let mut current = Some(exe_path);
    while let Some(path) = current {
        let name = path.file_name().and_then(|n| n.to_str());
        if name.is_some_and(|n| {
            n.eq_ignore_ascii_case("site-packages") || n.eq_ignore_ascii_case("dist-packages")
        }) {
            let parent = path.parent()?;
            let parent_name = parent.file_name().and_then(|n| n.to_str())?;
            if parent_name.eq_ignore_ascii_case("lib") || parent_name.eq_ignore_ascii_case("lib64")
            {
                return parent.parent().map(|root| (root.to_path_buf(), None));
            }
            if parent_name.to_ascii_lowercase().starts_with("python") {
                let lib_dir = parent.parent()?;
                let lib_name = lib_dir.file_name().and_then(|n| n.to_str())?;
                if lib_name.eq_ignore_ascii_case("lib") || lib_name.eq_ignore_ascii_case("lib64") {
                    return lib_dir
                        .parent()
                        .map(|root| (root.to_path_buf(), Some(parent_name.to_string())));
                }
            }
            return None;
        }
        current = path.parent();
    }
    None
}

fn find_pip_python(exe_path: &Path) -> Option<PathBuf> {
    let (env_root, versioned_python) = pip_env_info(exe_path)?;
    let mut candidates = Vec::new();
    if cfg!(windows) {
        candidates.push(env_root.join("Scripts").join("python.exe"));
        candidates.push(env_root.join("python.exe"));
    } else {
        if let Some(name) = versioned_python {
            candidates.push(env_root.join("bin").join(name));
        }
        candidates.push(env_root.join("bin").join("python"));
        candidates.push(env_root.join("bin").join("python3"));
    }

    candidates.into_iter().find(|candidate| candidate.is_file())
}

fn is_cargo_install(exe_path: &Path, ctx: &DetectionContext) -> bool {
    if let Some(home) = &ctx.home_dir {
        let cargo_bin = home.join(".cargo").join("bin");
        if path_is_within(exe_path, &cargo_bin) {
            return true;
        }
    }

    if let Some(cargo_home) = &ctx.cargo_home {
        let cargo_bin = cargo_home.join("bin");
        if path_is_within(exe_path, &cargo_bin) {
            return true;
        }
    }

    false
}

fn is_homebrew_install(exe_path: &Path, ctx: &DetectionContext) -> bool {
    let candidate = fs::canonicalize(exe_path).unwrap_or_else(|_| exe_path.to_path_buf());

    if is_homebrew_cellar_or_opt_path(&candidate, ctx)
        || is_homebrew_cellar_or_opt_path(exe_path, ctx)
    {
        return true;
    }

    let mut homebrew_bins = vec![
        PathBuf::from("/usr/local/bin/bivvy"),
        PathBuf::from("/opt/homebrew/bin/bivvy"),
    ];
    if let Some(prefix) = &ctx.homebrew_prefix {
        homebrew_bins.push(prefix.join("bin").join("bivvy"));
    }

    let is_brew_bin_path = homebrew_bins
        .iter()
        .any(|bin| path_equals_dir(exe_path, bin));
    if is_brew_bin_path && ctx.check_brew_cli {
        if let Ok(output) = Command::new("brew")
            .args(["list", "--formula", "bivvy"])
            .output()
        {
            if output.status.success() {
                return true;
            }
        }
    }

    false
}

fn is_homebrew_cellar_or_opt_path(path: &Path, ctx: &DetectionContext) -> bool {
    let static_prefixes = [
        "/usr/local/Cellar/bivvy/",
        "/opt/homebrew/Cellar/bivvy/",
        "/home/linuxbrew/.linuxbrew/Cellar/bivvy/",
        "/home/linuxbrew/.linuxbrew/bin/bivvy",
        "/usr/local/opt/bivvy/",
        "/opt/homebrew/opt/bivvy/",
        "/home/linuxbrew/.linuxbrew/opt/bivvy/",
    ];

    let path_str = path.to_string_lossy();
    if static_prefixes
        .iter()
        .any(|prefix| path_str.starts_with(prefix))
    {
        return true;
    }

    if let Some(cellar) = &ctx.homebrew_cellar {
        if path_is_within(path, &cellar.join("bivvy")) {
            return true;
        }
    }

    if let Some(prefix) = &ctx.homebrew_prefix {
        if path_is_within(path, &prefix.join("Cellar").join("bivvy"))
            || path_is_within(path, &prefix.join("opt").join("bivvy"))
        {
            return true;
        }
    }

    false
}

fn curl_install_dir(exe_path: &Path, ctx: &DetectionContext) -> Option<PathBuf> {
    if !ctx.allow_curl_install {
        return None;
    }

    if let Some(custom_dir) = &ctx.bivvy_install_dir {
        if path_is_within(exe_path, custom_dir) {
            return Some(custom_dir.clone());
        }
    }

    if let Some(home) = &ctx.home_dir {
        let default_dir = home.join(".local").join("bin");
        if path_is_within(exe_path, &default_dir) {
            return Some(default_dir);
        }
    }

    None
}

/// Get the path where bivvy is installed.
pub fn get_install_path() -> Option<PathBuf> {
    env::current_exe().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_context(home: &str) -> DetectionContext {
        DetectionContext {
            home_dir: Some(PathBuf::from(home)),
            cargo_home: None,
            homebrew_prefix: None,
            homebrew_cellar: None,
            gem_home: None,
            gem_path: None,
            bivvy_install_dir: None,
            check_brew_cli: false,
            allow_curl_install: true,
        }
    }

    #[test]
    fn install_method_names_cover_all_variants() {
        assert_eq!(
            InstallMethod::Curl {
                install_dir: PathBuf::from("/home/dev/.local/bin")
            }
            .name(),
            "curl"
        );
        assert_eq!(InstallMethod::Homebrew.name(), "homebrew");
        assert_eq!(InstallMethod::Cargo.name(), "cargo");
        assert_eq!(InstallMethod::Gem.name(), "gem");
        assert_eq!(InstallMethod::Pip { python: None }.name(), "pip");
        assert_eq!(
            InstallMethod::Manual {
                path: PathBuf::from("/usr/bin/bivvy")
            }
            .name(),
            "manual"
        );
        assert_eq!(InstallMethod::Unknown.name(), "unknown");
    }

    #[test]
    fn update_command_builds_program_and_args_for_each_method() {
        let curl = InstallMethod::Curl {
            install_dir: PathBuf::from("/opt/custom/bin"),
        }
        .update_command_for_version(Some("1.13.0"))
        .unwrap();
        assert_eq!(curl.program(), "sh");
        assert_eq!(curl.args()[0], "-c");
        assert!(curl.args()[1].contains("curl -fsSL"));
        assert_eq!(curl.args()[2], "_");
        assert!(curl.env().contains(&(
            "BIVVY_INSTALL_DIR".to_string(),
            "/opt/custom/bin".to_string()
        )));
        assert!(curl
            .env()
            .contains(&("BIVVY_VERSION".to_string(), "1.13.0".to_string())));
        assert!(curl.display().contains("BIVVY_INSTALL_DIR=/opt/custom/bin"));

        let brew = InstallMethod::Homebrew.update_command().unwrap();
        assert_eq!(brew.program(), "brew");
        assert_eq!(brew.args(), &["install", "--force", HOMEBREW_FORMULA_URL]);
        assert_eq!(
            brew.display(),
            format!("brew install --force {}", HOMEBREW_FORMULA_URL)
        );

        let cargo = InstallMethod::Cargo.update_command().unwrap();
        assert_eq!(cargo.program(), "cargo");
        assert_eq!(cargo.args(), &["install", "bivvy", "--force"]);
        assert_eq!(cargo.display(), "cargo install bivvy --force");

        let gem = InstallMethod::Gem.update_command().unwrap();
        assert_eq!(gem.program(), "gem");
        assert_eq!(gem.args(), &["update", "bivvy"]);
        assert_eq!(gem.display(), "gem update bivvy");

        let pip_fallback = InstallMethod::Pip { python: None }
            .update_command()
            .unwrap();
        assert_eq!(pip_fallback.program(), "pip");
        assert_eq!(pip_fallback.args(), &["install", "--upgrade", "bivvy"]);
        assert_eq!(pip_fallback.display(), "pip install --upgrade bivvy");

        let pip_venv = InstallMethod::Pip {
            python: Some(PathBuf::from("/home/dev/.venv/bin/python")),
        }
        .update_command()
        .unwrap();
        assert_eq!(pip_venv.program(), "/home/dev/.venv/bin/python");
        assert_eq!(
            pip_venv.args(),
            &["-m", "pip", "install", "--upgrade", "bivvy"]
        );
        assert_eq!(
            pip_venv.display(),
            "/home/dev/.venv/bin/python -m pip install --upgrade bivvy"
        );

        assert!(InstallMethod::Manual {
            path: PathBuf::from("/tmp/bivvy")
        }
        .update_command()
        .is_none());
        assert!(InstallMethod::Unknown.update_command().is_none());
    }

    #[test]
    fn manual_update_command_returns_actionable_command() {
        let manual = InstallMethod::Manual {
            path: PathBuf::from("/opt/tools/bivvy"),
        };
        let cmd = manual.manual_update_command();
        if cfg!(windows) {
            assert_eq!(cmd, "cargo install bivvy --force");
        } else {
            assert_eq!(
                cmd,
                "BIVVY_INSTALL_DIR=/opt/tools curl -fsSL https://bivvy.dev/install | sh"
            );
        }

        let manual_with_spaces = InstallMethod::Manual {
            path: PathBuf::from("/opt/my tools/bivvy"),
        };
        if !cfg!(windows) {
            assert_eq!(
                manual_with_spaces.manual_update_command(),
                "BIVVY_INSTALL_DIR='/opt/my tools' curl -fsSL https://bivvy.dev/install | sh"
            );
        }

        let unknown = InstallMethod::Unknown.manual_update_command();
        if cfg!(windows) {
            assert_eq!(unknown, "cargo install bivvy --force");
        } else {
            assert_eq!(unknown, "curl -fsSL https://bivvy.dev/install | sh");
        }
    }

    #[test]
    fn install_method_supports_auto_update() {
        assert!(InstallMethod::Curl {
            install_dir: PathBuf::from("/home/dev/.local/bin")
        }
        .supports_auto_update());
        assert!(InstallMethod::Homebrew.supports_auto_update());
        assert!(InstallMethod::Cargo.supports_auto_update());
        assert!(InstallMethod::Gem.supports_auto_update());
        assert!(InstallMethod::Pip { python: None }.supports_auto_update());
        assert!(!InstallMethod::Manual {
            path: PathBuf::from("/tmp/bivvy")
        }
        .supports_auto_update());
        assert!(!InstallMethod::Unknown.supports_auto_update());
    }

    #[test]
    fn detect_curl_install_default_and_custom_dirs() {
        let ctx = test_context("/home/dev");
        let default_path = PathBuf::from("/home/dev/.local/bin/bivvy");
        assert_eq!(
            detect_install_method_for_path(&default_path, &ctx),
            InstallMethod::Curl {
                install_dir: PathBuf::from("/home/dev/.local/bin")
            }
        );

        let mut custom_ctx = test_context("/home/dev");
        custom_ctx.bivvy_install_dir = Some(PathBuf::from("/opt/bivvy/bin"));
        let custom_path = PathBuf::from("/opt/bivvy/bin/bivvy");
        assert_eq!(
            detect_install_method_for_path(&custom_path, &custom_ctx),
            InstallMethod::Curl {
                install_dir: PathBuf::from("/opt/bivvy/bin")
            }
        );
    }

    #[test]
    fn detect_homebrew_install_paths() {
        let ctx = test_context("/home/dev");
        for path in [
            "/usr/local/Cellar/bivvy/1.12.0/bin/bivvy",
            "/opt/homebrew/Cellar/bivvy/1.12.0/bin/bivvy",
            "/opt/homebrew/opt/bivvy/bin/bivvy",
            "/home/linuxbrew/.linuxbrew/Cellar/bivvy/1.12.0/bin/bivvy",
            "/home/linuxbrew/.linuxbrew/bin/bivvy",
        ] {
            assert_eq!(
                detect_install_method_for_path(Path::new(path), &ctx),
                InstallMethod::Homebrew,
                "path: {path}"
            );
        }

        let mut custom_ctx = test_context("/home/dev");
        custom_ctx.homebrew_prefix = Some(PathBuf::from("/custom/brew"));
        assert_eq!(
            detect_install_method_for_path(
                Path::new("/custom/brew/Cellar/bivvy/1.12.0/bin/bivvy"),
                &custom_ctx
            ),
            InstallMethod::Homebrew
        );
    }

    #[test]
    fn detect_cargo_install_paths() {
        let ctx = test_context("/home/dev");
        assert_eq!(
            detect_install_method_for_path(Path::new("/home/dev/.cargo/bin/bivvy"), &ctx),
            InstallMethod::Cargo
        );

        let mut custom_ctx = test_context("/home/dev");
        custom_ctx.cargo_home = Some(PathBuf::from("/opt/cargo"));
        assert_eq!(
            detect_install_method_for_path(Path::new("/opt/cargo/bin/bivvy"), &custom_ctx),
            InstallMethod::Cargo
        );
    }

    #[test]
    fn detect_gem_install_paths_including_homebrew_ruby() {
        let ctx = test_context("/home/dev");
        for path in [
            "/home/dev/.rbenv/versions/3.3.0/lib/ruby/gems/3.3.0/gems/bivvy-1.12.0/exe/bivvy-bin",
            "/opt/homebrew/Cellar/ruby/3.3.0/lib/ruby/gems/3.3.0/gems/bivvy-1.12.0/exe/bivvy-bin",
            "/var/lib/gems/3.1.0/gems/bivvy-1.12.0/exe/bivvy-bin",
        ] {
            assert_eq!(
                detect_install_method_for_path(Path::new(path), &ctx),
                InstallMethod::Gem,
                "path: {path}"
            );
        }

        let mut gem_home_ctx = test_context("/home/dev");
        gem_home_ctx.gem_home = Some(PathBuf::from("/custom/gemhome"));
        assert_eq!(
            detect_install_method_for_path(Path::new("/custom/gemhome/bin/bivvy"), &gem_home_ctx),
            InstallMethod::Gem
        );
    }

    #[test]
    fn detect_pip_install_paths() {
        let ctx = test_context("/home/dev");
        for path in [
            "/home/dev/.venv/lib/python3.11/site-packages/bivvy/bin/bivvy",
            "/usr/lib/python3/dist-packages/bivvy/bin/bivvy",
            "/opt/homebrew/lib/python3.12/site-packages/bivvy/bin/bivvy",
            "/home/dev/.local/lib/python3.11/site-packages/bivvy/bin/bivvy",
        ] {
            assert!(
                matches!(
                    detect_install_method_for_path(Path::new(path), &ctx),
                    InstallMethod::Pip { .. }
                ),
                "path: {path}"
            );
        }
    }

    #[test]
    fn detect_pip_install_resolves_venv_python_interpreter() {
        let temp = tempfile::TempDir::new().unwrap();
        let venv = temp.path().join(".venv");
        let (expected_python, binary) = if cfg!(windows) {
            (
                venv.join("Scripts").join("python.exe"),
                venv.join("Lib")
                    .join("site-packages")
                    .join("bivvy")
                    .join("bin")
                    .join("bivvy.exe"),
            )
        } else {
            (
                venv.join("bin").join("python"),
                venv.join("lib")
                    .join("python3.11")
                    .join("site-packages")
                    .join("bivvy")
                    .join("bin")
                    .join("bivvy"),
            )
        };
        fs::create_dir_all(expected_python.parent().unwrap()).unwrap();
        fs::write(&expected_python, b"").unwrap();
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, b"").unwrap();

        let ctx = test_context(&temp.path().to_string_lossy());
        let detected = detect_install_method_for_path(&binary, &ctx);
        assert_eq!(
            detected,
            InstallMethod::Pip {
                python: Some(expected_python.clone())
            }
        );

        let cmd = detected.update_command().unwrap();
        assert_eq!(cmd.program(), expected_python.to_string_lossy());
        assert_eq!(cmd.args(), &["-m", "pip", "install", "--upgrade", "bivvy"]);
    }

    #[test]
    #[cfg(unix)]
    fn detect_pip_install_prefers_versioned_python_in_shared_prefix() {
        let temp = tempfile::TempDir::new().unwrap();
        let prefix = temp.path().join("homebrew");
        let bin_dir = prefix.join("bin");
        let python3 = bin_dir.join("python3");
        let python312 = bin_dir.join("python3.12");
        let binary = prefix
            .join("lib")
            .join("python3.12")
            .join("site-packages")
            .join("bivvy")
            .join("bin")
            .join("bivvy");

        fs::create_dir_all(&bin_dir).unwrap();
        fs::write(&python3, b"").unwrap();
        fs::write(&python312, b"").unwrap();
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, b"").unwrap();

        let ctx = test_context(&temp.path().to_string_lossy());
        let detected = detect_install_method_for_path(&binary, &ctx);
        assert_eq!(
            detected,
            InstallMethod::Pip {
                python: Some(python312.clone())
            }
        );

        let cmd = detected.update_command().unwrap();
        assert_eq!(cmd.program(), python312.to_string_lossy());
        assert_eq!(cmd.args(), &["-m", "pip", "install", "--upgrade", "bivvy"]);
    }

    #[test]
    fn detect_pip_install_falls_back_to_plain_pip_without_venv_python() {
        let temp = tempfile::TempDir::new().unwrap();
        let binary = temp
            .path()
            .join("orphan-env")
            .join("lib")
            .join("python3.11")
            .join("site-packages")
            .join("bivvy")
            .join("bin")
            .join("bivvy");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, b"").unwrap();

        let ctx = test_context(&temp.path().to_string_lossy());
        let detected = detect_install_method_for_path(&binary, &ctx);
        assert_eq!(detected, InstallMethod::Pip { python: None });

        let cmd = detected.update_command().unwrap();
        assert_eq!(cmd.program(), "pip");
        assert_eq!(cmd.args(), &["install", "--upgrade", "bivvy"]);
    }

    #[test]
    fn detect_manual_install_for_unrecognized_path() {
        let ctx = test_context("/home/dev");
        let path = PathBuf::from("/tmp/bivvy");
        assert_eq!(
            detect_install_method_for_path(&path, &ctx),
            InstallMethod::Manual { path }
        );
    }

    #[test]
    fn detect_install_method_returns_something() {
        let method = detect_install_method();
        assert!(!method.name().is_empty());
    }

    #[test]
    fn get_install_path_returns_path() {
        assert!(get_install_path().is_some());
    }
}
