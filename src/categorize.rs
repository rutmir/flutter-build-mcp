//! Heuristics mapping raw flutter / dart-analyzer diagnostic codes and
//! messages to our coarse [`Category`] enum.
//!
//! Intentionally coarse for v0.1.0: refine the bucket boundaries once we
//! have a representative sample of real ROEX / vitsail build outputs.

use crate::report::{Category, DiagnosticSource};

/// Pick a category from a (best-effort) dart analyzer code and the
/// raw diagnostic message. `code` is the analyzer's machine-readable
/// identifier when available (e.g. "argument_type_not_assignable");
/// `message` is the human-readable text.
// Not yet called: the parsers in src/parser/ are scaffold stubs in
// v0.0.1; classify() lights up once they start emitting Diagnostics.
#[allow(dead_code)]
pub fn classify(code: Option<&str>, message: &str, source: DiagnosticSource) -> Category {
    if matches!(source, DiagnosticSource::DependencyResolver) {
        return Category::DependencyResolution;
    }

    if let Some(c) = code {
        if c.contains("import") || c.contains("uri") {
            return Category::MissingImport;
        }
        if c.contains("type") || c.contains("argument") {
            return Category::TypeError;
        }
    }

    // Lowercased substring scan on the message text. Cheap, lossy, OK for v0.1.0.
    let m = message.to_ascii_lowercase();
    if m.contains("isn't defined") || m.contains("undefined") {
        return Category::TypeError;
    }
    if m.contains("uri") && m.contains("doesn't exist") {
        return Category::MissingImport;
    }
    if m.contains("gradle") || m.contains("podfile") || m.contains("xcodebuild") {
        return Category::PlatformSpecific;
    }
    if matches!(source, DiagnosticSource::Analyzer) {
        return Category::Lint;
    }

    Category::Other
}
