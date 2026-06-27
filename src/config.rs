use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Runtime settings for one tool invocation.
///
/// In the global / stateless model the MCP is registered once and knows
/// nothing about any project in advance: every subprocess tool receives a
/// `project_dir` and [`Config::with_project_dir`] resolves an effective
/// `Config` for that single call. A config FILE is entirely optional —
/// it only carries power-user overrides (custom timeout). Project
/// identity is never stored; it always comes from the caller.
#[derive(Debug, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Config {
    pub project: ProjectConfig,
    pub runner: RunnerConfig,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(default)]
pub struct ProjectConfig {
    /// Display name reported by `fb_info`. Empty → derived from the
    /// project directory's basename in `with_project_dir`.
    pub name: String,
    /// Flutter project root (dir containing `pubspec.yaml`). Defaults to
    /// "." but is normally overridden per-call by the `project_dir` tool
    /// parameter. Canonicalized in `with_project_dir`.
    pub root: PathBuf,
    /// Target used by `fb_build` when the caller doesn't pass one.
    pub default_target: String,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            root: PathBuf::from("."),
            default_target: default_target(),
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
#[serde(default)]
pub struct RunnerConfig {
    /// Path or PATH-resolved name of the flutter binary. Left at the
    /// default, `with_project_dir` auto-prefers a project-local FVM SDK
    /// (`<root>/.fvm/flutter_sdk/bin/flutter`) when present.
    pub flutter_bin: String,
    /// Hard cap on a single tool invocation. After this the runner kills
    /// the child and bubbles up an MCP error.
    pub timeout_secs: u64,
    /// Pass `--no-color` to flutter where supported.
    pub no_color: bool,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            flutter_bin: default_flutter_bin(),
            timeout_secs: default_timeout_secs(),
            no_color: true,
        }
    }
}

fn default_target() -> String {
    "apk-debug".to_string()
}

fn default_flutter_bin() -> String {
    "flutter".to_string()
}

fn default_timeout_secs() -> u64 {
    600
}

impl Config {
    /// Load base config. `None` → all defaults (the normal global mode).
    /// `Some(path)` → parse a TOML file of power-user overrides. Project
    /// identity (root) is NOT resolved here; that happens per-call in
    /// [`Config::with_project_dir`].
    pub fn load(path: Option<&Path>) -> Result<Self> {
        match path {
            None => Ok(Config::default()),
            Some(p) => {
                let expanded = shellexpand::tilde(&p.display().to_string()).to_string();
                let raw = std::fs::read_to_string(&expanded)
                    .with_context(|| format!("reading config: {}", expanded))?;
                let cfg: Config = toml::from_str(&raw)
                    .with_context(|| format!("parsing config: {}", expanded))?;
                Ok(cfg)
            }
        }
    }

    /// Resolve an effective config for one tool call against a project
    /// directory. `project_dir` (the `project_dir` tool parameter) wins;
    /// if absent, falls back to a non-default config root, else the
    /// process cwd (".").
    ///
    /// Validates the directory exists and contains a `pubspec.yaml`,
    /// canonicalizes it, derives `project.name` from the basename when
    /// unset, and auto-selects a project-local FVM Flutter SDK if the
    /// user hasn't pinned `flutter_bin`.
    pub fn with_project_dir(&self, project_dir: Option<&str>) -> Result<Config> {
        let mut cfg = self.clone();

        let root_str = match project_dir {
            Some(d) if !d.trim().is_empty() => d.to_string(),
            _ => {
                let cfg_root = cfg.project.root.display().to_string();
                if cfg_root.trim().is_empty() {
                    ".".to_string()
                } else {
                    cfg_root
                }
            }
        };

        let expanded = shellexpand::tilde(&root_str).to_string();
        let mut root = PathBuf::from(expanded);
        if !root.exists() {
            anyhow::bail!("project dir does not exist: {}", root.display());
        }
        root = std::fs::canonicalize(&root)
            .with_context(|| format!("canonicalizing project dir: {}", root.display()))?;

        let pubspec = root.join("pubspec.yaml");
        if !pubspec.exists() {
            anyhow::bail!(
                "not a Flutter project (no pubspec.yaml): {}",
                root.display()
            );
        }

        if cfg.project.name.trim().is_empty() {
            cfg.project.name = root
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "flutter-project".to_string());
        }

        // FVM: prefer the project-local Flutter SDK when present and the
        // user hasn't pinned a custom binary. Derived purely from the
        // path — nothing stored, fully in the stateless spirit.
        if cfg.runner.flutter_bin == default_flutter_bin() {
            let fvm = root
                .join(".fvm")
                .join("flutter_sdk")
                .join("bin")
                .join("flutter");
            if fvm.exists() {
                cfg.runner.flutter_bin = fvm.display().to_string();
            }
        }

        cfg.project.root = root;
        Ok(cfg)
    }
}
