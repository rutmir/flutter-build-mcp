//! Process orchestration: spawn `flutter` subprocesses, stream their
//! stdout/stderr through the appropriate parser, and assemble typed
//! reports.

use anyhow::Result;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;
use tracing::{debug, info, warn};

use crate::config::{Config, RunnerConfig};
use crate::parser::build::{parse_line, LineKind};
use crate::report::{
    AnalyzeReport, BuildReport, Category, Diagnostic, DiagnosticSource, DoctorReport, DoctorStatus,
    InfoReport, PubGetReport, Severity, TestReport,
};
use crate::serve::ProgressSink;

/// Probe `flutter --version` to confirm the binary is callable.
/// Returns the trimmed first line of stdout, which Flutter formats as
/// `Flutter X.Y.Z • channel stable • https://github.com/...`.
pub async fn probe_flutter_version(runner: &RunnerConfig) -> Result<String> {
    let output = Command::new(&runner.flutter_bin)
        .arg("--version")
        .output()
        .await?;
    if !output.status.success() {
        anyhow::bail!(
            "flutter --version exited with status {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.lines().next().unwrap_or("").trim().to_string())
}

pub async fn run_info(config: &Config) -> Result<InfoReport> {
    let flutter_version = probe_flutter_version(&config.runner).await.ok();
    Ok(InfoReport {
        name: config.project.name.clone(),
        root: config.project.root.display().to_string(),
        default_target: config.project.default_target.clone(),
        available_targets: known_targets(),
        flutter_version,
    })
}

/// Every target identifier `split_target` understands. Surfaced by
/// `fb_info` so the agent knows what it can pass to `fb_build`. iOS /
/// macOS are listed but soft-skip at runtime on non-Darwin hosts.
pub fn known_targets() -> Vec<String> {
    [
        "apk-debug",
        "apk-release",
        "apk-profile",
        "appbundle",
        "appbundle-debug",
        "web-debug",
        "web-release",
        "linux",
        "linux-debug",
        "windows",
        "macos",
        "ios",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn is_valid_dart_define_key(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Translate our target identifier to the `flutter build` subcommand +
/// `--debug|--release|--profile` mode flag.
///
/// We use hyphenated identifiers (`apk-debug`, `apk-release`, `web-debug`)
/// because they're stable across our config, schema, and tool inputs.
/// Flutter itself takes `flutter build apk --debug`.
fn split_target(target: &str) -> Option<(&'static str, &'static str)> {
    match target {
        "apk-debug" => Some(("apk", "--debug")),
        "apk-release" => Some(("apk", "--release")),
        "apk-profile" => Some(("apk", "--profile")),
        "appbundle" => Some(("appbundle", "--release")),
        "appbundle-debug" => Some(("appbundle", "--debug")),
        "web-debug" => Some(("web", "--debug")),
        "web-release" => Some(("web", "--release")),
        "linux" => Some(("linux", "--release")),
        "linux-debug" => Some(("linux", "--debug")),
        "windows" => Some(("windows", "--release")),
        "macos" => Some(("macos", "--release")),
        "ios" => Some(("ios", "--release")),
        _ => None,
    }
}

/// Soft-skip check: returns a BuildReport if the target can't run on this
/// host (currently iOS/macOS on non-Darwin). The agent reads the structured
/// "wrong platform" message and adapts, without us escalating to isError.
fn check_platform_compat(target: &str) -> Option<BuildReport> {
    let unavailable_on_linux = matches!(target, "ios" | "macos");
    if unavailable_on_linux && !cfg!(target_os = "macos") {
        let diag = Diagnostic {
            file: String::new(),
            line: 0,
            col: None,
            severity: Severity::Error,
            code: None,
            category: Category::PlatformSpecific,
            message: format!("target {:?} requires a Darwin (macOS) host", target),
            source: DiagnosticSource::Runtime,
        };
        return Some(BuildReport {
            target: target.to_string(),
            success: false,
            duration_ms: 0,
            flutter_version: None,
            errors: vec![diag],
            warnings: vec![],
            artifact_path: None,
            raw_log_path: None,
        });
    }
    None
}

pub async fn run_build(
    config: &Config,
    target: Option<&str>,
    mode: Option<&str>,
    dart_defines: &[(String, String)],
    progress: Option<ProgressSink>,
) -> Result<BuildReport> {
    let started = Instant::now();
    let target = target.unwrap_or(&config.project.default_target).to_string();

    // No separate allow-list: `split_target` is the whitelist — it maps
    // only known target identifiers and rejects everything else below.

    if let Some(report) = check_platform_compat(&target) {
        info!(target = %target, "soft-skip: target unavailable on this host");
        return Ok(report);
    }

    let (subcommand, default_mode_flag) = split_target(&target).ok_or_else(|| {
        anyhow::anyhow!(
            "no flutter build subcommand mapping for target {:?}",
            target
        )
    })?;

    // Caller-supplied `mode` overrides the target's default mode flag.
    let mode_flag = match mode {
        Some("debug") => "--debug",
        Some("release") => "--release",
        Some("profile") => "--profile",
        Some(other) => anyhow::bail!("invalid mode {:?}; expected debug|release|profile", other),
        None => default_mode_flag,
    };

    let mut cmd = Command::new(&config.runner.flutter_bin);
    cmd.arg("build").arg(subcommand).arg(mode_flag);
    if config.runner.no_color {
        cmd.arg("--no-color");
    }
    // --dart-define=K=V, one flag per pair. Keys validated as Dart-identifier
    // shaped: `[A-Za-z_][A-Za-z0-9_]*`. Defense against arg injection through
    // the MCP boundary — a key like "X --kill-flutter-bin" would otherwise
    // smuggle a second flag.
    for (k, v) in dart_defines {
        if !is_valid_dart_define_key(k) {
            anyhow::bail!(
                "invalid --dart-define key {:?}: must match [A-Za-z_][A-Za-z0-9_]*",
                k
            );
        }
        cmd.arg(format!("--dart-define={}={}", k, v));
    }
    cmd.current_dir(&config.project.root);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    // kill_on_drop: if the parent task is cancelled (notifications/cancelled
    // from the client, stdin EOF, etc.), dropping the Child sends SIGKILL.
    // Without this, a cancelled gradle/dart-compile keeps running until it
    // finishes naturally — wasting CPU and locking gradle wrappers.
    cmd.kill_on_drop(true);

    info!(
        target = %target,
        flutter_bin = %config.runner.flutter_bin,
        root = %config.project.root.display(),
        "spawning flutter build"
    );
    if let Some(p) = &progress {
        p.emit(&format!("starting flutter build {}", target));
    }

    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take().expect("stdout was piped");
    let stderr = child.stderr.take().expect("stderr was piped");

    // Read stdout and stderr concurrently, classify lines as we go.
    // We also retain the raw text so we can dump a tail-log when the
    // parser found nothing structured but flutter still exited non-zero
    // (typical infrastructure failure: gradle wrapper download, network).
    let stdout_task = tokio::spawn(collect_lines(BufReader::new(stdout)));
    let stderr_task = tokio::spawn(collect_lines(BufReader::new(stderr)));

    let exit_with_timeout = timeout(
        Duration::from_secs(config.runner.timeout_secs),
        child.wait(),
    );

    let status = match exit_with_timeout.await {
        Ok(r) => r?,
        Err(_) => {
            warn!("flutter build timed out; killing child");
            let _ = child.start_kill();
            anyhow::bail!(
                "flutter build exceeded timeout of {}s",
                config.runner.timeout_secs
            );
        }
    };

    let stdout_lines = stdout_task.await.unwrap_or_default();
    let stderr_lines = stderr_task.await.unwrap_or_default();

    let mut errors: Vec<Diagnostic> = Vec::new();
    let mut warnings: Vec<Diagnostic> = Vec::new();
    let mut artifact_path: Option<String> = None;

    for (_text, kind) in stdout_lines.iter().chain(stderr_lines.iter()) {
        match kind {
            LineKind::Diagnostic(d) => {
                if let Some(p) = &progress {
                    p.emit(&format!(
                        "{} at {}:{}",
                        match d.severity {
                            Severity::Error => "error",
                            Severity::Warning => "warning",
                            Severity::Info => "info",
                        },
                        d.file,
                        d.line
                    ));
                }
                match d.severity {
                    Severity::Error => errors.push(d.clone()),
                    Severity::Warning => warnings.push(d.clone()),
                    Severity::Info => warnings.push(d.clone()),
                }
            }
            LineKind::Artifact(p_path) => {
                if let Some(p) = &progress {
                    p.emit(&format!("built {}", p_path));
                }
                artifact_path = Some(p_path.clone());
            }
            LineKind::Other => {}
        }
    }

    let exit_ok = status.success();
    if !exit_ok {
        // Flutter occasionally prints "Built X" for a partial step before
        // failing later. Drop the artifact reference so the agent doesn't
        // think a non-zero exit produced a usable APK.
        artifact_path = None;
    }

    // Raw-log fallback: if flutter failed but we have nothing structured
    // to show the agent, dump the captured output to a tmp file and point
    // raw_log_path at it. The agent can Read the tail to figure out what
    // gradle / dart / pub said.
    let raw_log_path = if !exit_ok && errors.is_empty() && warnings.is_empty() {
        match write_raw_log(&stdout_lines, &stderr_lines) {
            Ok(p) => Some(p),
            Err(e) => {
                warn!(error = %e, "failed to write raw log fallback");
                None
            }
        }
    } else {
        None
    };

    debug!(
        exit_code = ?status.code(),
        errors = errors.len(),
        warnings = warnings.len(),
        artifact = ?artifact_path,
        raw_log = ?raw_log_path,
        "flutter build finished"
    );

    let flutter_version = probe_flutter_version(&config.runner).await.ok();
    let success = exit_ok && errors.is_empty() && artifact_path.is_some();

    Ok(BuildReport {
        target,
        success,
        duration_ms: started.elapsed().as_millis() as u64,
        flutter_version,
        errors,
        warnings,
        artifact_path,
        raw_log_path,
    })
}

/// Write captured stdout+stderr to a temp file and return its path.
/// Used only as a fallback when the parser found nothing structured.
fn write_raw_log(
    stdout_lines: &[(String, LineKind)],
    stderr_lines: &[(String, LineKind)],
) -> std::io::Result<String> {
    use std::io::Write as _;
    use std::time::SystemTime;

    let pid = std::process::id();
    let ts = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("flutter-build-mcp-{}-{}.log", pid, ts));
    let mut f = std::fs::File::create(&path)?;
    writeln!(f, "# flutter-build-mcp raw build log")?;
    writeln!(
        f,
        "# parser produced no structured diagnostics; this is the raw"
    )?;
    writeln!(
        f,
        "# stdout/stderr text the subprocess emitted before failing."
    )?;
    writeln!(f, "#")?;
    writeln!(f, "# === stdout ({} lines) ===", stdout_lines.len())?;
    for (line, _) in stdout_lines {
        writeln!(f, "{}", line)?;
    }
    writeln!(f, "# === stderr ({} lines) ===", stderr_lines.len())?;
    for (line, _) in stderr_lines {
        writeln!(f, "{}", line)?;
    }
    Ok(path.display().to_string())
}

/// Read all lines from `reader`, classify each via `parse_line`, and
/// return the resulting Vec of `(raw_line, classification)` tuples.
/// Used for both stdout and stderr. Raw lines are retained so the
/// caller can write a fallback raw log on infra failures.
async fn collect_lines<R>(reader: BufReader<R>) -> Vec<(String, LineKind)>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut out = Vec::new();
    let mut lines = reader.lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                let kind = parse_line(&line);
                out.push((line, kind));
            }
            Ok(None) => return out,
            Err(e) => {
                warn!(error = %e, "reading flutter output");
                return out;
            }
        }
    }
}

pub async fn run_test(
    config: &Config,
    filter: Option<&str>,
    name_pattern: Option<&str>,
    progress: Option<ProgressSink>,
) -> Result<TestReport> {
    use crate::parser::test::TestAggregator;

    let started = Instant::now();

    let mut cmd = Command::new(&config.runner.flutter_bin);
    cmd.arg("test").arg("--reporter=json");
    if config.runner.no_color {
        cmd.arg("--no-color");
    }
    if let Some(pattern) = name_pattern {
        cmd.arg("--plain-name").arg(pattern);
    }
    if let Some(f) = filter {
        cmd.arg(f);
    }
    cmd.current_dir(&config.project.root);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    // kill_on_drop: if the parent task is cancelled (notifications/cancelled
    // from the client, stdin EOF, etc.), dropping the Child sends SIGKILL.
    // Without this, a cancelled gradle/dart-compile keeps running until it
    // finishes naturally — wasting CPU and locking gradle wrappers.
    cmd.kill_on_drop(true);

    info!(
        flutter_bin = %config.runner.flutter_bin,
        root = %config.project.root.display(),
        filter = ?filter,
        name_pattern = ?name_pattern,
        "spawning flutter test"
    );
    if let Some(p) = &progress {
        p.emit("starting flutter test");
    }

    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take().expect("stdout was piped");
    let stderr = child.stderr.take().expect("stderr was piped");

    let stdout_task = tokio::spawn(read_lines(BufReader::new(stdout)));
    // We don't aggregate stderr — Flutter writes the JSON event stream to
    // stdout. stderr is drained to a Vec only as a debugging aid and to
    // keep the pipe from filling.
    let stderr_task = tokio::spawn(read_lines(BufReader::new(stderr)));

    let exit_with_timeout = timeout(
        Duration::from_secs(config.runner.timeout_secs),
        child.wait(),
    );

    let status = match exit_with_timeout.await {
        Ok(r) => r?,
        Err(_) => {
            warn!("flutter test timed out; killing child");
            let _ = child.start_kill();
            anyhow::bail!(
                "flutter test exceeded timeout of {}s",
                config.runner.timeout_secs
            );
        }
    };

    let stdout_lines = stdout_task.await.unwrap_or_default();
    let stderr_lines = stderr_task.await.unwrap_or_default();

    let mut agg = TestAggregator::new();
    for line in &stdout_lines {
        agg.feed(line);
    }
    if let Some(p) = &progress {
        p.emit(&format!(
            "flutter test finished ({} lines)",
            stdout_lines.len()
        ));
    }

    let mut report = agg.finish(
        filter.map(str::to_string),
        started.elapsed().as_millis() as u64,
    );

    // Relativize test failure paths against the project root for portability.
    let root = config.project.root.display().to_string();
    for f in report.failed.iter_mut() {
        if let Some(stripped) = f.file.strip_prefix(&root) {
            f.file = stripped.trim_start_matches('/').to_string();
        }
    }

    debug!(
        exit_code = ?status.code(),
        passed = report.passed,
        failed = report.failed.len(),
        skipped = report.skipped,
        success = report.success,
        stderr_lines = stderr_lines.len(),
        "flutter test finished"
    );

    Ok(report)
}

/// Drain `reader` into a Vec<String>. Used for the test command where we
/// just need the raw lines (the parser is line-oriented and stateful).
async fn read_lines<R>(reader: BufReader<R>) -> Vec<String>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut out = Vec::new();
    let mut lines = reader.lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => out.push(line),
            Ok(None) => return out,
            Err(e) => {
                warn!(error = %e, "reading flutter test output");
                return out;
            }
        }
    }
}

pub async fn run_doctor(config: &Config, progress: Option<ProgressSink>) -> Result<DoctorReport> {
    use crate::parser::doctor::parse as parse_doctor;

    let started = Instant::now();

    let mut cmd = Command::new(&config.runner.flutter_bin);
    cmd.arg("doctor");
    if config.runner.no_color {
        cmd.arg("--no-color");
    }
    // doctor is global, not per-project, but we still cd into the project
    // root for consistency.
    cmd.current_dir(&config.project.root);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.kill_on_drop(true);

    info!(flutter_bin = %config.runner.flutter_bin, "spawning flutter doctor");
    if let Some(p) = &progress {
        p.emit("starting flutter doctor");
    }

    let output = timeout(
        Duration::from_secs(config.runner.timeout_secs),
        cmd.output(),
    )
    .await
    .map_err(|_| {
        anyhow::anyhow!(
            "flutter doctor exceeded timeout of {}s",
            config.runner.timeout_secs
        )
    })??;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let checks = parse_doctor(&stdout);
    let success = checks
        .iter()
        .all(|c| matches!(c.status, DoctorStatus::Pass));

    if let Some(p) = &progress {
        p.emit(&format!(
            "flutter doctor finished: {} checks, success={}",
            checks.len(),
            success
        ));
    }

    Ok(DoctorReport {
        success,
        duration_ms: started.elapsed().as_millis() as u64,
        checks,
    })
}

pub async fn run_pub_get(
    config: &Config,
    upgrade: bool,
    progress: Option<ProgressSink>,
) -> Result<PubGetReport> {
    use crate::parser::pub_get::scan;

    let started = Instant::now();

    let mut cmd = Command::new(&config.runner.flutter_bin);
    cmd.arg("pub").arg(if upgrade { "upgrade" } else { "get" });
    if config.runner.no_color {
        cmd.arg("--no-color");
    }
    cmd.current_dir(&config.project.root);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.kill_on_drop(true);

    info!(
        flutter_bin = %config.runner.flutter_bin,
        root = %config.project.root.display(),
        upgrade,
        "spawning flutter pub"
    );
    if let Some(p) = &progress {
        p.emit(if upgrade {
            "starting flutter pub upgrade"
        } else {
            "starting flutter pub get"
        });
    }

    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take().expect("stdout was piped");
    let stderr = child.stderr.take().expect("stderr was piped");
    let stdout_task = tokio::spawn(read_lines(BufReader::new(stdout)));
    let stderr_task = tokio::spawn(read_lines(BufReader::new(stderr)));

    let status = match timeout(
        Duration::from_secs(config.runner.timeout_secs),
        child.wait(),
    )
    .await
    {
        Ok(r) => r?,
        Err(_) => {
            warn!("flutter pub timed out; killing child");
            let _ = child.start_kill();
            anyhow::bail!(
                "flutter pub exceeded timeout of {}s",
                config.runner.timeout_secs
            );
        }
    };

    let stdout_lines = stdout_task.await.unwrap_or_default();
    let stderr_lines = stderr_task.await.unwrap_or_default();

    let merged: Vec<String> = stdout_lines
        .iter()
        .chain(stderr_lines.iter())
        .filter(|l| !l.trim().is_empty())
        .cloned()
        .collect();
    let scan_result = scan(&merged);
    let success = status.success();

    let raw_log_path = if !success && scan_result.errors.is_empty() {
        write_raw_log_simple(&stdout_lines, &stderr_lines, "pub").ok()
    } else {
        None
    };

    if let Some(p) = &progress {
        p.emit(&format!(
            "flutter pub finished: success={} errors={}",
            success,
            scan_result.errors.len()
        ));
    }

    debug!(
        exit_code = ?status.code(),
        success,
        outdated = ?scan_result.outdated_count,
        errors = scan_result.errors.len(),
        "flutter pub finished"
    );

    Ok(PubGetReport {
        upgrade,
        success,
        duration_ms: started.elapsed().as_millis() as u64,
        outdated_count: scan_result.outdated_count,
        errors: scan_result.errors,
        raw_log_path,
    })
}

/// Tiny raw-log writer used by pub_get's fallback path. Build's runner
/// has a richer version (with classified-line tuples); we want a simpler
/// shape here since pub doesn't classify line-by-line.
fn write_raw_log_simple(
    stdout: &[String],
    stderr: &[String],
    tag: &str,
) -> std::io::Result<String> {
    use std::io::Write as _;
    use std::time::SystemTime;

    let pid = std::process::id();
    let ts = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("flutter-build-mcp-{}-{}-{}.log", tag, pid, ts));
    let mut f = std::fs::File::create(&path)?;
    writeln!(f, "# flutter-build-mcp raw {} log", tag)?;
    writeln!(f, "# === stdout ({} lines) ===", stdout.len())?;
    for l in stdout {
        writeln!(f, "{}", l)?;
    }
    writeln!(f, "# === stderr ({} lines) ===", stderr.len())?;
    for l in stderr {
        writeln!(f, "{}", l)?;
    }
    Ok(path.display().to_string())
}

pub async fn run_analyze(config: &Config, progress: Option<ProgressSink>) -> Result<AnalyzeReport> {
    use crate::parser::analyze::parse_line as parse_analyze_line;

    let started = Instant::now();

    let mut cmd = Command::new(&config.runner.flutter_bin);
    cmd.arg("analyze").arg("--machine").arg("--no-pub");
    if config.runner.no_color {
        cmd.arg("--no-color");
    }
    cmd.current_dir(&config.project.root);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    // kill_on_drop: if the parent task is cancelled (notifications/cancelled
    // from the client, stdin EOF, etc.), dropping the Child sends SIGKILL.
    // Without this, a cancelled gradle/dart-compile keeps running until it
    // finishes naturally — wasting CPU and locking gradle wrappers.
    cmd.kill_on_drop(true);

    info!(
        flutter_bin = %config.runner.flutter_bin,
        root = %config.project.root.display(),
        "spawning flutter analyze"
    );
    if let Some(p) = &progress {
        p.emit("starting flutter analyze");
    }

    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take().expect("stdout was piped");
    let stderr = child.stderr.take().expect("stderr was piped");

    let stdout_task = tokio::spawn(read_lines(BufReader::new(stdout)));
    let stderr_task = tokio::spawn(read_lines(BufReader::new(stderr)));

    let exit_with_timeout = timeout(
        Duration::from_secs(config.runner.timeout_secs),
        child.wait(),
    );

    let status = match exit_with_timeout.await {
        Ok(r) => r?,
        Err(_) => {
            warn!("flutter analyze timed out; killing child");
            let _ = child.start_kill();
            anyhow::bail!(
                "flutter analyze exceeded timeout of {}s",
                config.runner.timeout_secs
            );
        }
    };

    let stdout_lines = stdout_task.await.unwrap_or_default();
    let _stderr_lines = stderr_task.await.unwrap_or_default();

    let mut errors: Vec<Diagnostic> = Vec::new();
    let mut warnings: Vec<Diagnostic> = Vec::new();
    let mut infos: Vec<Diagnostic> = Vec::new();

    // Analyzer emits to stdout. stderr carries flutter-tool diagnostics
    // (deprecated_member_use warnings about the tool itself, etc.) which
    // we don't surface as project diagnostics.
    for line in &stdout_lines {
        if let Some(d) = parse_analyze_line(line) {
            match d.severity {
                Severity::Error => errors.push(d),
                Severity::Warning => warnings.push(d),
                Severity::Info => infos.push(d),
            }
        }
    }
    if let Some(p) = &progress {
        p.emit(&format!(
            "flutter analyze done: {} errors, {} warnings, {} infos",
            errors.len(),
            warnings.len(),
            infos.len()
        ));
    }

    debug!(
        exit_code = ?status.code(),
        errors = errors.len(),
        warnings = warnings.len(),
        infos = infos.len(),
        "flutter analyze finished"
    );

    // success iff there are no error-severity diagnostics.
    // Flutter analyze exits non-zero whenever there are warnings AND the
    // project sets `treat warnings as errors`; we don't reflect that
    // because the agent can decide policy from the report itself.
    let success = errors.is_empty();

    Ok(AnalyzeReport {
        success,
        duration_ms: started.elapsed().as_millis() as u64,
        errors,
        warnings,
        infos,
    })
}

#[cfg(test)]
mod tests {
    use super::is_valid_dart_define_key;

    #[test]
    fn dart_define_key_validation() {
        assert!(is_valid_dart_define_key("API_URL"));
        assert!(is_valid_dart_define_key("BuildFlavor"));
        assert!(is_valid_dart_define_key("_internal"));
        assert!(is_valid_dart_define_key("X1"));
        // Reject anything that could smuggle additional flags through the MCP boundary.
        assert!(!is_valid_dart_define_key(""));
        assert!(!is_valid_dart_define_key("1leading_digit"));
        assert!(!is_valid_dart_define_key("has space"));
        assert!(!is_valid_dart_define_key("has-dash"));
        assert!(!is_valid_dart_define_key("X --kill-flutter"));
        assert!(!is_valid_dart_define_key("X\nnewline"));
    }
}
