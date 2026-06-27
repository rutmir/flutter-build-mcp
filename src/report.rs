//! Output structs returned from `fb_build` / `fb_test` / `fb_analyze` /
//! `fb_info`. The MCP serializes these to JSON via serde.

use serde::Serialize;

// Variant-level dead_code is allowed here because v0.0.1 ships stub
// runners — once the parsers in src/parser/ land in v0.1.0 they will
// construct every variant below.

#[allow(dead_code)]
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[allow(dead_code)]
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSource {
    Compiler,
    Analyzer,
    BuildRunner,
    DependencyResolver,
    Runtime,
}

#[allow(dead_code)]
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    CompileError,
    TypeError,
    MissingImport,
    Lint,
    DependencyResolution,
    PlatformSpecific,
    Other,
}

#[derive(Debug, Serialize, Clone)]
pub struct Diagnostic {
    /// Path relative to project root, forward-slash normalized.
    pub file: String,
    pub line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub col: Option<u32>,
    pub severity: Severity,
    /// Dart analyzer codes like "argument_type_not_assignable" when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub category: Category,
    pub message: String,
    pub source: DiagnosticSource,
}

#[derive(Debug, Serialize, Clone)]
pub struct BuildReport {
    pub target: String,
    pub success: bool,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flutter_version: Option<String>,
    pub errors: Vec<Diagnostic>,
    pub warnings: Vec<Diagnostic>,
    /// Absolute path to the produced artifact (apk / bundle / etc.).
    /// `None` when the build failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_path: Option<String>,
    /// Path to a truncated raw stderr log when the parser couldn't make
    /// sense of the output. Acts as an escape hatch for the agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_log_path: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct TestFailure {
    pub name: String,
    /// Test source file, relative to project root.
    pub file: String,
    pub line: u32,
    pub message: String,
    /// Capped at roughly 30 lines / 2 KB to keep token cost predictable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack_trace: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct TestReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
    pub success: bool,
    pub duration_ms: u64,
    pub passed: u32,
    pub failed: Vec<TestFailure>,
    pub skipped: u32,
}

#[derive(Debug, Serialize, Clone)]
pub struct AnalyzeReport {
    pub success: bool,
    pub duration_ms: u64,
    pub errors: Vec<Diagnostic>,
    pub warnings: Vec<Diagnostic>,
    pub infos: Vec<Diagnostic>,
}

#[allow(dead_code)]
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "snake_case")]
pub enum PubErrorKind {
    /// `Because X depends on Y ... version solving failed.`
    ConflictResolution,
    /// `(could not find package <name> at <url>)`
    PackageNotFound,
    /// Network / connectivity issue (host unreachable, TLS failure, etc.)
    Network,
    Other,
}

#[derive(Debug, Serialize, Clone)]
pub struct PubError {
    pub kind: PubErrorKind,
    /// Package name implicated when we can extract it. Best effort.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    pub message: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct PubGetReport {
    /// Resolved `flutter pub get` / `flutter pub upgrade` outcome.
    pub upgrade: bool,
    pub success: bool,
    pub duration_ms: u64,
    /// Parsed from `N packages have newer versions incompatible with
    /// dependency constraints.` Only populated on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outdated_count: Option<u32>,
    pub errors: Vec<PubError>,
    /// Path to a temp file with the captured raw stdout+stderr when the
    /// parser could not classify anything useful from a failed run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_log_path: Option<String>,
}

#[allow(dead_code)]
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "snake_case")]
pub enum DoctorStatus {
    Pass,
    Warning,
    Fail,
    Unknown,
}

#[derive(Debug, Serialize, Clone)]
pub struct DoctorCheck {
    pub name: String,
    pub status: DoctorStatus,
    /// Free-text summary from the `[…] Name (summary)` line.
    pub summary: String,
    /// Subsequent indented lines under the check (advisories, hints).
    /// Truncated entries get a "…" sentinel.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct DoctorReport {
    /// True iff every check is Pass.
    pub success: bool,
    pub duration_ms: u64,
    pub checks: Vec<DoctorCheck>,
}

#[derive(Debug, Serialize, Clone)]
pub struct InfoReport {
    pub name: String,
    pub root: String,
    pub default_target: String,
    pub available_targets: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flutter_version: Option<String>,
}
