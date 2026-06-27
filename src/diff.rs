//! Deterministic diagnostic diff: compare a `base` set of diagnostics
//! against a `head` set and report which were added / removed.
//!
//! Why this is a tool and not left to the LLM: matching diagnostics
//! across two runs is fiddly. Line and column numbers shift whenever the
//! file is edited, so a naive "is this exact record in both lists" check
//! reports spurious adds/removes. The correct key ignores line/col and
//! matches on `(file, severity, code, message)` — and because the same
//! lint can legitimately occur N times in one file (e.g. 12 `withOpacity`
//! deprecations), the comparison is a *multiset* diff, not a set diff.
//! Doing that reliably by hand across dozens of entries is exactly the
//! kind of bookkeeping an LLM gets wrong.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// A diagnostic as accepted on the diff tool's input boundary. This is a
/// permissive subset of [`crate::report::Diagnostic`] — only the fields
/// that matter for identity plus `line` for display. Extra fields in the
/// incoming JSON are ignored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagInput {
    pub file: String,
    #[serde(default)]
    pub line: u32,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub message: String,
}

impl DiagInput {
    /// Identity key, deliberately excluding `line`/`col` so a diagnostic
    /// that merely shifted position counts as unchanged.
    fn key(&self) -> (String, String, String, String) {
        (
            self.file.clone(),
            self.severity.clone().unwrap_or_default(),
            self.code.clone().unwrap_or_default(),
            self.message.clone(),
        )
    }
}

#[derive(Debug, Serialize)]
pub struct DiffReport {
    pub added: Vec<DiagInput>,
    pub removed: Vec<DiagInput>,
    /// Count of diagnostics present (by identity) in both base and head.
    pub unchanged_count: u32,
}

/// Multiset diff. For each identity key:
///   - if head has more occurrences than base → the surplus head entries
///     are "added"
///   - if base has more → the surplus base entries are "removed"
///   - the overlap counts as unchanged
pub fn diff(base: &[DiagInput], head: &[DiagInput]) -> DiffReport {
    // Bucket indices by key so we can report concrete entries, not just counts.
    let mut base_buckets: HashMap<(String, String, String, String), Vec<usize>> = HashMap::new();
    for (i, d) in base.iter().enumerate() {
        base_buckets.entry(d.key()).or_default().push(i);
    }
    let mut head_buckets: HashMap<(String, String, String, String), Vec<usize>> = HashMap::new();
    for (i, d) in head.iter().enumerate() {
        head_buckets.entry(d.key()).or_default().push(i);
    }

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut unchanged_count: u32 = 0;

    // Keys present in head: surplus over base = added; overlap = unchanged.
    for (key, head_idxs) in &head_buckets {
        let base_n = base_buckets.get(key).map(|v| v.len()).unwrap_or(0);
        let head_n = head_idxs.len();
        let overlap = base_n.min(head_n);
        unchanged_count += overlap as u32;
        for &i in head_idxs.iter().skip(overlap) {
            added.push(head[i].clone());
        }
    }

    // Keys present in base with more occurrences than head = removed.
    for (key, base_idxs) in &base_buckets {
        let head_n = head_buckets.get(key).map(|v| v.len()).unwrap_or(0);
        for &i in base_idxs.iter().skip(head_n) {
            removed.push(base[i].clone());
        }
    }

    // Stable ordering for deterministic output / testable snapshots.
    added.sort_by(|a, b| (a.file.as_str(), a.line).cmp(&(b.file.as_str(), b.line)));
    removed.sort_by(|a, b| (a.file.as_str(), a.line).cmp(&(b.file.as_str(), b.line)));

    DiffReport {
        added,
        removed,
        unchanged_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(file: &str, line: u32, code: &str, msg: &str) -> DiagInput {
        DiagInput {
            file: file.to_string(),
            line,
            severity: Some("warning".to_string()),
            code: Some(code.to_string()),
            message: msg.to_string(),
        }
    }

    #[test]
    fn line_shift_is_unchanged() {
        // Same diagnostic, different line → unchanged, not add+remove.
        let base = vec![d("lib/a.dart", 10, "unused_import", "Unused import 'x'")];
        let head = vec![d("lib/a.dart", 14, "unused_import", "Unused import 'x'")];
        let r = diff(&base, &head);
        assert!(r.added.is_empty());
        assert!(r.removed.is_empty());
        assert_eq!(r.unchanged_count, 1);
    }

    #[test]
    fn detects_added_and_removed() {
        let base = vec![d("lib/a.dart", 1, "c1", "m1")];
        let head = vec![d("lib/b.dart", 2, "c2", "m2")];
        let r = diff(&base, &head);
        assert_eq!(r.added.len(), 1);
        assert_eq!(r.added[0].file, "lib/b.dart");
        assert_eq!(r.removed.len(), 1);
        assert_eq!(r.removed[0].file, "lib/a.dart");
        assert_eq!(r.unchanged_count, 0);
    }

    #[test]
    fn multiset_counts_within_file() {
        // 3 identical deprecations in base, 5 in head → 2 added, 0 removed,
        // 3 unchanged. This is the case a naive set-diff gets wrong.
        let base: Vec<_> = (0..3)
            .map(|i| {
                d(
                    "lib/x.dart",
                    100 + i,
                    "deprecated_member_use",
                    "withOpacity",
                )
            })
            .collect();
        let head: Vec<_> = (0..5)
            .map(|i| {
                d(
                    "lib/x.dart",
                    200 + i,
                    "deprecated_member_use",
                    "withOpacity",
                )
            })
            .collect();
        let r = diff(&base, &head);
        assert_eq!(r.added.len(), 2);
        assert!(r.removed.is_empty());
        assert_eq!(r.unchanged_count, 3);
    }

    #[test]
    fn fixing_one_reduces_count() {
        // base has 2, head has 1 → 1 removed.
        let base: Vec<_> = (0..2)
            .map(|i| d("lib/x.dart", 10 + i, "lint", "msg"))
            .collect();
        let head = vec![d("lib/x.dart", 10, "lint", "msg")];
        let r = diff(&base, &head);
        assert!(r.added.is_empty());
        assert_eq!(r.removed.len(), 1);
        assert_eq!(r.unchanged_count, 1);
    }

    #[test]
    fn empty_inputs() {
        let r = diff(&[], &[]);
        assert!(r.added.is_empty());
        assert!(r.removed.is_empty());
        assert_eq!(r.unchanged_count, 0);
    }
}
