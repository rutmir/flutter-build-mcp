//! `flutter doctor` text output parser.
//!
//! Doctor doesn't have `--machine`. The output is one block per check:
//!
//! ```text
//! [✓] Flutter (Channel stable, 3.38.5, on Fedora Linux 42 …, locale C.UTF-8)
//! [!] Linux toolchain - develop for Linux desktop
//!     ! Unable to access driver information using 'eglinfo'.
//!       It is likely available from your distribution (apt install mesa-utils)
//! [✗] Some failing check (details on the next line)
//! ```
//!
//! Status glyphs at the start of a line:
//!   ✓ — pass; ! — warning; ✗ / × — fail; anything else — unknown.
//!
//! Each `[GLYPH] Name (summary)` line opens a check. Subsequent
//! indented (or non-`[…]`) lines are appended to the current check as
//! `details`. A line starting with `•` ends the check list.

use crate::report::{DoctorCheck, DoctorStatus};

const MAX_DETAILS_LINES: usize = 8;

pub fn parse(text: &str) -> Vec<DoctorCheck> {
    let mut out: Vec<DoctorCheck> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_end();
        let trimmed_start = line.trim_start();
        if let Some((status, rest)) = parse_status_prefix(trimmed_start) {
            let (name, summary) = split_name_and_summary(rest);
            out.push(DoctorCheck {
                name,
                status,
                summary,
                details: Vec::new(),
            });
        } else if let Some(current) = out.last_mut() {
            // Belongs to the current check unless it's the trailing
            // "• No issues found!" / "• X issues found." summary.
            if trimmed_start.starts_with('•') {
                break;
            }
            if trimmed_start.is_empty() {
                continue;
            }
            if current.details.len() < MAX_DETAILS_LINES {
                current.details.push(trimmed_start.to_string());
            } else if current.details.last().map(|s| s.as_str()) != Some("…") {
                current.details.push("…".to_string());
            }
        }
    }
    out
}

fn parse_status_prefix(s: &str) -> Option<(DoctorStatus, &str)> {
    // `[X]` where X is one Unicode scalar (✓ / ! / ✗ / etc.) followed by `]`.
    let bytes = s.as_bytes();
    if bytes.first()? != &b'[' {
        return None;
    }
    let rest = &s[1..];
    let mut chars = rest.chars();
    let glyph = chars.next()?;
    let glyph_len = glyph.len_utf8();
    if rest[glyph_len..].chars().next()? != ']' {
        return None;
    }
    let status = match glyph {
        '✓' => DoctorStatus::Pass,
        '!' => DoctorStatus::Warning,
        '✗' | '×' => DoctorStatus::Fail,
        ' ' => DoctorStatus::Unknown,
        _ => DoctorStatus::Unknown,
    };
    let after_close = &rest[glyph_len + 1..];
    Some((status, after_close.trim_start()))
}

fn split_name_and_summary(s: &str) -> (String, String) {
    // The first `(` opens the parenthesized summary. The summary can
    // contain commas and additional parens, so we take the LAST `)` as
    // the end. Names without a parenthesized summary still parse.
    if let Some(open) = s.find('(') {
        let head = s[..open].trim_end();
        let tail = &s[open + 1..];
        let body = if let Some(close) = tail.rfind(')') {
            &tail[..close]
        } else {
            tail
        };
        (head.to_string(), body.trim().to_string())
    } else {
        (s.trim().to_string(), String::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_doctor_output() {
        let raw = "Doctor summary (to see all details, run flutter doctor -v):\n\
                   [✓] Flutter (Channel stable, 3.38.5, on Fedora Linux 42, locale C.UTF-8)\n\
                   [✓] Android toolchain - develop for Android devices (Android SDK version 36.0.0)\n\
                   [!] Linux toolchain - develop for Linux desktop\n    \
                       ! Unable to access driver information using 'eglinfo'.\n      \
                         It is likely available from your distribution\n\
                   [✓] Connected device (2 available)\n\n\
                   • No issues found!\n";
        let checks = parse(raw);
        assert_eq!(checks.len(), 4);
        assert!(matches!(checks[0].status, DoctorStatus::Pass));
        assert_eq!(checks[0].name, "Flutter");
        assert!(checks[0].summary.contains("Channel stable"));
        assert!(matches!(checks[2].status, DoctorStatus::Warning));
        assert_eq!(
            checks[2].name,
            "Linux toolchain - develop for Linux desktop"
        );
        assert!(checks[2].details.iter().any(|d| d.contains("eglinfo")));
    }

    #[test]
    fn no_summary_when_no_parens() {
        let raw = "[✓] Bare check name\n";
        let checks = parse(raw);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].name, "Bare check name");
        assert_eq!(checks[0].summary, "");
    }

    #[test]
    fn truncates_excessive_details() {
        let mut lines = vec!["[!] Lots of details".to_string()];
        for i in 0..20 {
            lines.push(format!("    detail line {}", i));
        }
        let raw = lines.join("\n");
        let checks = parse(&raw);
        assert_eq!(checks.len(), 1);
        assert!(checks[0].details.len() <= MAX_DETAILS_LINES + 1);
        assert_eq!(checks[0].details.last().map(|s| s.as_str()), Some("…"));
    }
}
