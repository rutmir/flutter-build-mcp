use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use tracing::info;

mod categorize;
mod config;
mod diff;
mod parser;
mod report;
mod runner;
mod serve;

use config::Config;

#[derive(Parser)]
#[command(name = "flutter-build-mcp", version, about, long_about = None)]
struct Cli {
    /// Optional TOML file of power-user overrides (custom timeout etc.).
    /// Omit it for the normal global / stateless mode — the project is
    /// taken from `--project-dir` (CLI) or the `project_dir` tool
    /// parameter (MCP), defaulting to the current directory.
    #[arg(long, short = 'c')]
    config: Option<PathBuf>,

    /// Flutter project directory for one-shot CLI subcommands. Defaults
    /// to the current directory. (In `serve` mode each tool call carries
    /// its own `project_dir`, so this is ignored there.)
    #[arg(long)]
    project_dir: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Validate config and probe `flutter --version` on the project's PATH.
    Check,
    /// Run as an MCP server over stdio. Exposes `fb_info`, `fb_build`,
    /// `fb_test`, `fb_analyze`. Used by Claude Code via `.mcp.json` at the
    /// project root.
    Serve,
    /// Run `flutter build` once from the CLI for debugging the parser.
    /// Prints the BuildReport as JSON.
    Build {
        #[arg(long)]
        target: Option<String>,
        #[arg(long)]
        mode: Option<String>,
        /// --dart-define=K=V flag, repeatable. Example: -D API_URL=https://x.example.com
        #[arg(short = 'D', long = "define", value_parser = parse_kv)]
        defines: Vec<(String, String)>,
    },
    /// Run `flutter test` once from the CLI. Prints the TestReport as JSON.
    Test {
        #[arg(long)]
        filter: Option<String>,
        #[arg(long)]
        name_pattern: Option<String>,
    },
    /// Run `flutter analyze` once from the CLI. Prints the AnalyzeReport as JSON.
    Analyze,
    /// Run `flutter pub get` (or pub upgrade with --upgrade). Prints PubGetReport as JSON.
    PubGet {
        #[arg(long)]
        upgrade: bool,
    },
    /// Run `flutter doctor`. Prints DoctorReport as JSON.
    Doctor,
    /// Diff two diagnostic JSON files (arrays of {file,line,severity,code,message}).
    /// Prints a DiffReport. Useful for testing the diff logic from the shell.
    ErrorsDiff {
        /// Path to a JSON file containing the baseline diagnostics array.
        base: PathBuf,
        /// Path to a JSON file containing the current diagnostics array.
        head: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();

    let cli = Cli::parse();
    let base = Config::load(cli.config.as_deref())?;

    // `serve` resolves per-call configs internally; ErrorsDiff needs no
    // project. Everything else resolves an effective config against
    // --project-dir (default cwd) up front.
    if let Command::Serve = cli.command {
        return serve::run(&base).await;
    }
    if let Command::ErrorsDiff { base: bp, head: hp } = &cli.command {
        return run_errors_diff_cli(bp, hp);
    }

    let config = base.with_project_dir(cli.project_dir.as_deref())?;
    info!(
        project = %config.project.name,
        root = %config.project.root.display(),
        flutter_bin = %config.runner.flutter_bin,
        "resolved project"
    );

    match cli.command {
        Command::Check => run_check(&config).await,
        Command::Serve => unreachable!("handled above"),
        Command::Build {
            target,
            mode,
            defines,
        } => run_build_cli(&config, target, mode, defines).await,
        Command::Test {
            filter,
            name_pattern,
        } => run_test_cli(&config, filter, name_pattern).await,
        Command::Analyze => run_analyze_cli(&config).await,
        Command::PubGet { upgrade } => {
            let report = runner::run_pub_get(&config, upgrade, None).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        Command::Doctor => {
            let report = runner::run_doctor(&config, None).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        Command::ErrorsDiff { .. } => unreachable!("handled above"),
    }
}

fn run_errors_diff_cli(base: &Path, head: &Path) -> Result<()> {
    let base_raw = std::fs::read_to_string(base)
        .with_context(|| format!("reading base: {}", base.display()))?;
    let head_raw = std::fs::read_to_string(head)
        .with_context(|| format!("reading head: {}", head.display()))?;
    let base_v: Vec<diff::DiagInput> = serde_json::from_str(&base_raw)?;
    let head_v: Vec<diff::DiagInput> = serde_json::from_str(&head_raw)?;
    let report = diff::diff(&base_v, &head_v);
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

async fn run_check(config: &Config) -> Result<()> {
    info!("probing flutter binary at {}", config.runner.flutter_bin);
    let version = runner::probe_flutter_version(&config.runner).await?;
    info!(flutter_version = %version, "flutter binary OK");

    if !config.project.root.exists() {
        anyhow::bail!(
            "project.root does not exist: {}",
            config.project.root.display()
        );
    }
    let pubspec = config.project.root.join("pubspec.yaml");
    if !pubspec.exists() {
        anyhow::bail!("no pubspec.yaml at project root: {}", pubspec.display());
    }
    info!("project root and pubspec.yaml present");
    info!("all checks passed");
    Ok(())
}

async fn run_build_cli(
    config: &Config,
    target: Option<String>,
    mode: Option<String>,
    defines: Vec<(String, String)>,
) -> Result<()> {
    // CLI calls never stream progress (there's no JSON-RPC peer); pass None.
    let report =
        runner::run_build(config, target.as_deref(), mode.as_deref(), &defines, None).await?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn parse_kv(s: &str) -> Result<(String, String), String> {
    let (k, v) = s
        .split_once('=')
        .ok_or_else(|| format!("expected KEY=VALUE, got {:?}", s))?;
    Ok((k.to_string(), v.to_string()))
}

async fn run_test_cli(
    config: &Config,
    filter: Option<String>,
    name_pattern: Option<String>,
) -> Result<()> {
    let report = runner::run_test(config, filter.as_deref(), name_pattern.as_deref(), None).await?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

async fn run_analyze_cli(config: &Config) -> Result<()> {
    let report = runner::run_analyze(config, None).await?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// Tracing setup: everything goes to stderr.
/// stdout is reserved for MCP JSON-RPC framing in `serve` mode.
fn init_tracing() {
    use tracing_subscriber::{fmt, EnvFilter};
    fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("flutter_build_mcp=info,info")),
        )
        .init();
}
