//! `flutter pub get` / `flutter pub upgrade` output parser.
//!
//! Pub doesn't have a `--machine` mode. Its human-readable output is
//! reasonably stable across Flutter 3.x though, so we recognize a few
//! shapes and otherwise pass the raw text through `raw_log_path`.

use crate::report::{PubError, PubErrorKind};

/// Result of scanning one pub-get run's stdout/stderr.
#[derive(Default, Debug)]
pub struct PubScan {
    pub outdated_count: Option<u32>,
    pub errors: Vec<PubError>,
}

pub fn scan(lines: &[String]) -> PubScan {
    let mut out = PubScan::default();
    let joined = lines.join("\n");

    // Success-side: `N packages have newer versions incompatible with
    // dependency constraints.`
    for line in lines {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_suffix(" packages have newer versions incompatible with dependency constraints.")
        {
            if let Ok(n) = rest.trim().parse::<u32>() {
                out.outdated_count = Some(n);
            }
        }
    }

    // Failure-side: `Because <root> depends on <pkg> ... version solving failed.`
    // Pub emits this whole message on a single line (sometimes wrapped),
    // so we scan the joined buffer rather than individual lines.
    if let Some(start) = joined.find("Because ") {
        if let Some(end_rel) = joined[start..].find("version solving failed.") {
            let block =
                joined[start..start + end_rel + "version solving failed.".len()].replace('\n', " ");
            let package = extract_dependent_pkg(&block);
            // PackageNotFound is a more useful tag when pub explicitly says so.
            let kind = if block.contains("could not find package") {
                PubErrorKind::PackageNotFound
            } else {
                PubErrorKind::ConflictResolution
            };
            out.errors.push(PubError {
                kind,
                package,
                message: block,
            });
        }
    }

    // Network: pub prints lines like `Failed to fetch ... Got socket error:` or
    // `Got TLS error trying to find package`. Coarse keyword scan; refine
    // once we see real failures in the wild.
    if joined.contains("SocketException") || joined.contains("Got TLS error") {
        out.errors.push(PubError {
            kind: PubErrorKind::Network,
            package: None,
            message: "network failure during pub get — see raw_log_path".to_string(),
        });
    }

    out
}

/// Best-effort: from `Because <root> depends on <child> ...` grab `<child>`.
/// That's the package whose constraint pub couldn't satisfy.
fn extract_dependent_pkg(block: &str) -> Option<String> {
    let after_depends = block.split_once(" depends on ")?.1;
    let token: String = after_depends
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(*c, '_' | '-'))
        .collect();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(str::to_string).collect()
    }

    #[test]
    fn parses_outdated_count() {
        let r = scan(&lines(
            "Got dependencies!\n49 packages have newer versions incompatible with dependency constraints.\nTry `flutter pub outdated` for more information.",
        ));
        assert_eq!(r.outdated_count, Some(49));
        assert!(r.errors.is_empty());
    }

    #[test]
    fn parses_package_not_found() {
        let r = scan(&lines(
            "Resolving dependencies...\nBecause meditimer depends on nonexistent_pkg_zxqwerty any which doesn't exist (could not find package nonexistent_pkg_zxqwerty at https://pub.dev), version solving failed.\nFailed to update packages.",
        ));
        assert_eq!(r.errors.len(), 1);
        let e = &r.errors[0];
        assert!(matches!(e.kind, PubErrorKind::PackageNotFound));
        assert_eq!(e.package.as_deref(), Some("nonexistent_pkg_zxqwerty"));
        assert!(e.message.contains("could not find package"));
    }

    #[test]
    fn parses_conflict_resolution() {
        // The package we extract is the one *after* "depends on" — that's
        // the dependency with the unsatisfiable constraint, which is the
        // more useful target for the agent than the consumer package.
        let r = scan(&lines(
            "Because foo depends on bar ^1.0.0 and bar ^2.0.0 is required, version solving failed.",
        ));
        assert_eq!(r.errors.len(), 1);
        assert!(matches!(r.errors[0].kind, PubErrorKind::ConflictResolution));
        assert_eq!(r.errors[0].package.as_deref(), Some("bar"));
    }

    #[test]
    fn skips_unrelated_output() {
        let r = scan(&lines("Resolving dependencies...\nGot dependencies!"));
        assert!(r.errors.is_empty());
        assert_eq!(r.outdated_count, None);
    }
}
