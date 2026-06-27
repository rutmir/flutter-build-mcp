//! `flutter build <target>` plain-text output parser.
//!
//! Flutter's build command does NOT support `--machine` (only `--version`
//! does). The output is a stream of mixed messages from pub, dart compile,
//! gradle, and the engine. We extract two things:
//!
//! 1. **Dart compiler diagnostics** matching the canonical pattern
//!    `<path>:<line>:<col>: <Error|Warning|Info|Hint>: <message>` (with the
//!    severity capitalized). Stable across the entire Flutter 3.x line.
//! 2. **The built artifact path** matching `Built <path>` near the tail.
//!    Used to populate `BuildReport.artifact_path` on success.
//!
//! Anything unrecognized passes through; the caller (`runner::run_build`)
//! optionally writes the full raw log to disk if the parser produced no
//! structured output.

use crate::report::{Diagnostic, Severity};

#[derive(Debug)]
pub enum LineKind {
    /// A parsed Dart compiler diagnostic.
    Diagnostic(Diagnostic),
    /// A "Built <path>" artifact line.
    Artifact(String),
    /// Nothing we recognize; the caller may forward to raw log.
    Other,
}

/// Classify one line of `flutter build` stdout/stderr.
pub fn parse_line(line: &str) -> LineKind {
    if let Some(d) = parse_dart_diagnostic(line) {
        return LineKind::Diagnostic(d);
    }
    if let Some(p) = parse_artifact(line) {
        return LineKind::Artifact(p);
    }
    LineKind::Other
}

/// Match the canonical Dart compiler diagnostic line.
///
/// Examples:
///   `lib/foo.dart:42:13: Error: Type 'X' isn't a subtype of type 'Y'.`
///   `lib/views/main.dart:12:5: Warning: Operand of null-aware operation '!'
///     has type 'String' which excludes null.`
///   `pubspec.yaml:7:3: Error: Could not resolve dependency 'foo'.`
fn parse_dart_diagnostic(line: &str) -> Option<Diagnostic> {
    // Split on the FIRST three colons to isolate path/line/col/rest.
    // Using splitn(4) keeps the message text intact even if it contains
    // additional colons (which it often does — e.g. "Type 'X':").
    let mut parts = line.splitn(4, ':');
    let path = parts.next()?;
    let line_str = parts.next()?;
    let col_str = parts.next()?;
    let rest = parts.next()?;

    // Path heuristic: limit to Flutter-relevant source files so we don't
    // false-positive on Java/Kotlin/Gradle output that also uses colons.
    if !looks_like_dart_source(path) {
        return None;
    }

    let line_num: u32 = line_str.trim().parse().ok()?;
    let col_num: u32 = col_str.trim().parse().ok()?;

    // `rest` is " Error: Type 'X' ..." (with leading space).
    let rest = rest.trim_start();
    let (severity_word, message) = rest.split_once(": ")?;
    let severity = match severity_word {
        "Error" => Severity::Error,
        "Warning" => Severity::Warning,
        "Info" | "Hint" => Severity::Info,
        _ => return None,
    };

    use crate::categorize::classify;
    use crate::report::DiagnosticSource;

    let category = classify(None, message, DiagnosticSource::Compiler);

    Some(Diagnostic {
        file: normalize_path(path),
        line: line_num,
        col: Some(col_num),
        severity,
        code: None,
        category,
        message: message.to_string(),
        source: DiagnosticSource::Compiler,
    })
}

/// `Built build/app/outputs/.../app-debug.apk (XX.X MB).` or just
/// `Built ./build/foo.aab`. We accept the first artifact-looking path
/// after the literal "Built " token.
fn parse_artifact(line: &str) -> Option<String> {
    let trimmed = line.trim();
    // Lines may be prefixed with status glyphs (✓, ✔) in some Flutter
    // versions even with --no-color. Strip common prefixes.
    let trimmed = trimmed
        .trim_start_matches(['✓', '✔', '•', '*'])
        .trim_start();
    let rest = trimmed.strip_prefix("Built ")?;
    // Take up to the first whitespace or "(" — Flutter often appends
    // "(XX.X MB)" after the path.
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '(')
        .unwrap_or(rest.len());
    let path = &rest[..end];
    if path.is_empty() {
        return None;
    }
    // Sanity: artifact paths should have a recognizable extension.
    if !has_artifact_extension(path) {
        return None;
    }
    Some(path.to_string())
}

fn looks_like_dart_source(path: &str) -> bool {
    // Quick reject if path contains a space (we're inside a sentence) or
    // is suspiciously short. The minimum interesting paths are roughly
    // "x.dart" (6 chars) but practically "lib/x.dart" (10).
    if path.contains(' ') || path.len() < 5 {
        return false;
    }
    path.ends_with(".dart") || path.ends_with(".yaml") || path.ends_with(".arb")
}

fn has_artifact_extension(path: &str) -> bool {
    const EXTS: &[&str] = &[".apk", ".aab", ".ipa", ".app", ".exe", ".zip", ".dmg"];
    EXTS.iter().any(|e| path.ends_with(e))
}

fn normalize_path(p: &str) -> String {
    // Flutter on Linux already emits forward slashes; this is a guard
    // for the day someone runs the MCP on Windows.
    p.replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::Category;

    #[test]
    fn parses_dart_error() {
        let line = "lib/foo.dart:42:13: Error: Type 'X' isn't a subtype of type 'Y'.";
        let LineKind::Diagnostic(d) = parse_line(line) else {
            panic!("expected diagnostic");
        };
        assert_eq!(d.file, "lib/foo.dart");
        assert_eq!(d.line, 42);
        assert_eq!(d.col, Some(13));
        assert!(matches!(d.severity, Severity::Error));
        assert!(d.message.starts_with("Type 'X'"));
        assert!(matches!(d.category, Category::TypeError | Category::Other));
    }

    #[test]
    fn parses_dart_warning() {
        let line = "lib/views/main.dart:12:5: Warning: Operand of null-aware operation '!' has type 'String' which excludes null.";
        let LineKind::Diagnostic(d) = parse_line(line) else {
            panic!("expected diagnostic");
        };
        assert!(matches!(d.severity, Severity::Warning));
        assert_eq!(d.line, 12);
        assert_eq!(d.col, Some(5));
    }

    #[test]
    fn parses_yaml_error() {
        let line = "pubspec.yaml:7:3: Error: Could not resolve dependency 'foo'.";
        let LineKind::Diagnostic(d) = parse_line(line) else {
            panic!("expected diagnostic");
        };
        assert_eq!(d.file, "pubspec.yaml");
    }

    #[test]
    fn rejects_gradle_line() {
        // Gradle output uses colons in paths too but isn't a Dart diagnostic.
        let line = "FAILURE: Build failed with an exception.";
        assert!(matches!(parse_line(line), LineKind::Other));
    }

    #[test]
    fn rejects_non_dart_path() {
        let line = "android/build.gradle:12:5: Error: Something wrong.";
        assert!(matches!(parse_line(line), LineKind::Other));
    }

    #[test]
    fn message_with_internal_colons() {
        // Dart messages routinely contain colons; the splitn(4) form must
        // preserve them in the message field.
        let line = "lib/x.dart:1:1: Error: Type 'A': not assignable to 'B'.";
        let LineKind::Diagnostic(d) = parse_line(line) else {
            panic!("expected diagnostic");
        };
        assert!(d.message.contains("'A': not assignable"));
    }

    #[test]
    fn parses_artifact_apk() {
        let line = "✓ Built build/app/outputs/flutter-apk/app-debug.apk (45.2 MB).";
        let LineKind::Artifact(p) = parse_line(line) else {
            panic!("expected artifact");
        };
        assert_eq!(p, "build/app/outputs/flutter-apk/app-debug.apk");
    }

    #[test]
    fn parses_artifact_no_glyph() {
        let line = "Built build/app/outputs/foo.aab";
        let LineKind::Artifact(p) = parse_line(line) else {
            panic!("expected artifact");
        };
        assert_eq!(p, "build/app/outputs/foo.aab");
    }

    #[test]
    fn rejects_built_without_extension() {
        // "Built /tmp/foo" without a recognizable artifact extension is
        // usually a status/log line, not a real artifact.
        let line = "Built /tmp/foo";
        assert!(matches!(parse_line(line), LineKind::Other));
    }
}
