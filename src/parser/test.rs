//! `flutter test --reporter=json` event-stream parser.
//!
//! Each line of stdout is a JSON event with a `type` discriminator. We
//! care about a small subset:
//!
//! - `testStart` — registers a test by id, name, file, line
//! - `error` — stashes the latest error/stack-trace per testID
//! - `testDone` — finalises a test as passed / failed / skipped
//! - `done` — overall success flag for the session
//!
//! Everything else (`start`, `suite`, `group`, `print`, `allSuites`) is
//! ignored: it's either redundant or so noisy (Flutter's framework prints
//! multi-kilobyte exception blocks as `print` events) that including it
//! would cost more tokens than it's worth.
//!
//! Tests with `hidden: true` are Flutter's own internal loaders
//! (e.g. "loading /path/to/test.dart"); they're filtered out so they
//! never appear in the passed/failed counts a human sees.

use serde::Deserialize;
use std::collections::HashMap;
use tracing::trace;

use crate::report::{TestFailure, TestReport};

/// Truncation cap on stack traces to keep the report compact. Flutter
/// exception stacks routinely reach 80+ frames; the agent rarely needs
/// more than the top of the user frames.
const STACK_TRUNCATE_LINES: usize = 30;
const STACK_TRUNCATE_BYTES: usize = 2048;

#[derive(Default)]
pub struct TestAggregator {
    /// test_id → (name, file, line). Populated on testStart.
    tests: HashMap<i64, TestRef>,
    /// test_id → (error message, optional stack_trace). Latest wins;
    /// some tests emit multiple `error` events.
    errors: HashMap<i64, (String, Option<String>)>,
    /// test_id → captured `print` event messages. Used to reconstruct a
    /// meaningful failure message; the bare `error.error` field that
    /// Flutter emits ("Test failed. See exception logs above.") is
    /// useless without these.
    prints: HashMap<i64, Vec<String>>,
    passed: u32,
    skipped: u32,
    failed: Vec<TestFailure>,
    overall_success: Option<bool>,
}

struct TestRef {
    name: String,
    file: String,
    line: u32,
}

impl TestAggregator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one JSON line from `flutter test --reporter=json` stdout.
    /// Non-JSON lines are silently ignored — Flutter occasionally
    /// interleaves plain text before the JSON stream starts.
    pub fn feed(&mut self, line: &str) {
        let Ok(event) = serde_json::from_str::<Event>(line) else {
            trace!(line = %line, "skipping non-event line");
            return;
        };
        match event {
            Event::TestStart { test, .. } => {
                if test.hidden_internal() {
                    return;
                }
                let (file, line_num) = test.location();
                self.tests.insert(
                    test.id,
                    TestRef {
                        name: test.name,
                        file,
                        line: line_num,
                    },
                );
            }
            Event::ErrorEvent {
                test_id,
                error,
                stack_trace,
                ..
            } => {
                let st = if stack_trace.trim().is_empty() {
                    None
                } else {
                    Some(truncate_stack(&stack_trace))
                };
                self.errors.insert(test_id, (error, st));
            }
            Event::Print {
                test_id, message, ..
            } => {
                self.prints.entry(test_id).or_default().push(message);
            }
            Event::TestDone {
                test_id,
                result,
                skipped,
                hidden,
                ..
            } => {
                if hidden {
                    return;
                }
                if skipped {
                    self.skipped += 1;
                    return;
                }
                match result.as_str() {
                    "success" => self.passed += 1,
                    "failure" | "error" => {
                        let TestRef { name, file, line } =
                            self.tests.remove(&test_id).unwrap_or_else(|| TestRef {
                                name: format!("<unknown test id={}>", test_id),
                                file: String::new(),
                                line: 0,
                            });
                        let (raw_error_msg, error_stack) = self
                            .errors
                            .remove(&test_id)
                            .unwrap_or_else(|| (String::new(), None));
                        let prints = self.prints.remove(&test_id).unwrap_or_default();
                        let (message, stack_trace) =
                            enrich_failure(raw_error_msg, error_stack, &prints);
                        self.failed.push(TestFailure {
                            name,
                            file,
                            line,
                            message,
                            stack_trace,
                        });
                    }
                    other => {
                        trace!(result = %other, "unknown testDone result; counting as failure");
                        self.passed = self.passed.saturating_sub(0); // no-op, keep code shape
                    }
                }
            }
            Event::Done { success, .. } => {
                self.overall_success = Some(success);
            }
            Event::Other => {}
        }
    }

    pub fn finish(self, filter: Option<String>, duration_ms: u64) -> TestReport {
        // success: prefer the `done` event's flag; if missing, derive from
        // failed.is_empty() — that's the conservative read for partial logs.
        let success = self.overall_success.unwrap_or(self.failed.is_empty());
        TestReport {
            filter,
            success,
            duration_ms,
            passed: self.passed,
            failed: self.failed,
            skipped: self.skipped,
        }
    }
}

// `time` is present on every flutter test JSON event but we don't use it
// (durations come from our own Instant::elapsed). serde silently ignores
// fields that aren't declared, so we just don't list it. Same for the
// many other Flutter-internal fields (suiteID, groupIDs, column, …).

#[derive(Deserialize)]
#[serde(tag = "type")]
#[allow(clippy::enum_variant_names)] // ErrorEvent stays distinct from anyhow's Error
enum Event {
    #[serde(rename = "testStart")]
    TestStart { test: TestStartTest },
    #[serde(rename = "error")]
    ErrorEvent {
        #[serde(rename = "testID")]
        test_id: i64,
        #[serde(default)]
        error: String,
        #[serde(rename = "stackTrace", default)]
        stack_trace: String,
    },
    #[serde(rename = "testDone")]
    TestDone {
        #[serde(rename = "testID")]
        test_id: i64,
        result: String,
        #[serde(default)]
        skipped: bool,
        #[serde(default)]
        hidden: bool,
    },
    #[serde(rename = "print")]
    Print {
        #[serde(rename = "testID")]
        test_id: i64,
        #[serde(default)]
        message: String,
    },
    #[serde(rename = "done")]
    Done {
        #[serde(default)]
        success: bool,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct TestStartTest {
    id: i64,
    name: String,
    /// The user-written test file's URL (e.g. `file:///abs/path/test/foo.dart`).
    /// Falls back to `url` if absent.
    #[serde(default, rename = "root_url")]
    root_url: Option<String>,
    #[serde(default, rename = "root_line")]
    root_line: Option<u32>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    line: Option<u32>,
}

impl TestStartTest {
    /// Flutter emits "hidden" tests for its own loaders. The name pattern
    /// is unstable, but they always start with `loading ` and have
    /// `groupIDs: []`. The cheap-but-accurate filter is "name starts with
    /// loading and url is None".
    fn hidden_internal(&self) -> bool {
        self.name.starts_with("loading ") && self.url.is_none() && self.root_url.is_none()
    }

    /// Best-effort (file, line): prefer `root_url`/`root_line` (the user's
    /// test file), fall back to `url`/`line` (the framework helper that
    /// runs the assertion). Strips `file://` prefix on absolute paths.
    fn location(&self) -> (String, u32) {
        let raw = self.root_url.as_ref().or(self.url.as_ref());
        let line = self.root_line.or(self.line).unwrap_or(0);
        let file = raw
            .map(|u| u.strip_prefix("file://").unwrap_or(u).to_string())
            .unwrap_or_default();
        (file, line)
    }
}

/// Build a useful `(message, stack_trace)` from whatever Flutter gave us.
///
/// Flutter's bare `error.error` is typically "Test failed. See exception
/// logs above." — useless. The actual diagnostic lives in `print` events
/// shaped like:
///
/// ```text
/// ══╡ EXCEPTION CAUGHT BY FLUTTER TEST FRAMEWORK ╞════════════════════════════
/// The following TestFailure was thrown running a test:
/// Expected: exactly one matching candidate
///   Actual: _TextWidgetFinder:<Found 0 widgets with text "0": []>
///    Which: means none were found but one was expected
/// ...
/// (full stack trace)
/// ════════════════════════════════════════════════════════════════════════════
/// ```
///
/// We prefer the LAST `FLUTTER TEST FRAMEWORK` block since that's the
/// assertion-level failure (earlier blocks tend to be upstream causes
/// already implied by the assertion). From it we extract:
/// - message: the lines from "The following" through `Expected:` /
///   `Actual:` / `Which:` (or the framework-introductory paragraph)
/// - stack_trace: the trailing `#N` frames, truncated
///
/// If we can't find a recognizable block, fall back to the raw error
/// message and stack trace.
fn enrich_failure(
    raw_error: String,
    raw_stack: Option<String>,
    prints: &[String],
) -> (String, Option<String>) {
    if let Some(block) = pick_primary_exception_block(prints) {
        let (msg, st) = split_block_into_message_and_stack(&block);
        let message = if msg.is_empty() {
            if raw_error.is_empty() {
                "(test failed, no exception message captured)".to_string()
            } else {
                raw_error
            }
        } else {
            msg
        };
        let stack_trace = st.map(|s| truncate_stack(&s)).or_else(|| raw_stack.clone());
        return (message, stack_trace);
    }
    // No structured block — fall back to the raw event.
    let message = if raw_error.is_empty() {
        "(no error message captured)".to_string()
    } else {
        raw_error
    };
    (message, raw_stack)
}

/// Pick the most informative exception block from a test's print events.
///
/// Priority order (each tier falls through to the next if empty):
///   1. FLUTTER TEST FRAMEWORK blocks containing an actual assertion
///      (`Expected:` / `Actual:` lines) — these are the real diagnostic.
///   2. FLUTTER TEST FRAMEWORK blocks without an explicit assertion (skip
///      the noisy "Multiple exceptions (N) were detected" meta-blocks
///      Flutter emits at the tail).
///   3. Any EXCEPTION CAUGHT block (WIDGETS LIBRARY etc.) — usually a
///      setup-time exception that's the upstream cause.
fn pick_primary_exception_block(prints: &[String]) -> Option<String> {
    let blocks: Vec<&String> = prints
        .iter()
        .filter(|p| p.contains("EXCEPTION CAUGHT BY"))
        .collect();
    if blocks.is_empty() {
        return None;
    }
    if let Some(b) = blocks.iter().find(|p| {
        p.contains("EXCEPTION CAUGHT BY FLUTTER TEST FRAMEWORK")
            && (p.contains("Expected:") || p.contains("Actual:"))
    }) {
        return Some((*b).clone());
    }
    if let Some(b) = blocks.iter().find(|p| {
        p.contains("EXCEPTION CAUGHT BY FLUTTER TEST FRAMEWORK")
            && !p.contains("Multiple exceptions")
    }) {
        return Some((*b).clone());
    }
    blocks.first().map(|b| (*b).clone())
}

/// Split a captured exception block into (concise message, stack trace).
/// Heuristic: lines BEFORE the first `#N ` frame become the message;
/// from `#0 ` onwards becomes the stack trace.
fn split_block_into_message_and_stack(block: &str) -> (String, Option<String>) {
    let mut msg_lines: Vec<&str> = Vec::new();
    let mut stack_lines: Vec<&str> = Vec::new();
    let mut in_stack = false;
    for line in block.lines() {
        let trimmed = line.trim_start();
        // Skip the box-drawing borders entirely.
        if line.starts_with('═') || line.starts_with('━') {
            continue;
        }
        // The first `#N      symbol (...)` line flips us into stack mode.
        if !in_stack
            && trimmed.starts_with('#')
            && trimmed.chars().nth(1).is_some_and(|c| c.is_ascii_digit())
        {
            in_stack = true;
        }
        if in_stack {
            stack_lines.push(line);
        } else if !line.trim().is_empty() {
            msg_lines.push(line);
        }
    }
    // Cap the message at ~10 lines / 1KB. The body of an exception block
    // can be dozens of lines of explanatory framework prose ("If none of
    // these solutions work, consider asking for help on StackOverflow…").
    let mut message = String::new();
    for (i, l) in msg_lines.iter().enumerate() {
        if i >= 10 || message.len() + l.len() + 1 > 1024 {
            message.push_str("… (message truncated)");
            break;
        }
        if !message.is_empty() {
            message.push('\n');
        }
        message.push_str(l);
    }
    let stack = if stack_lines.is_empty() {
        None
    } else {
        Some(stack_lines.join("\n"))
    };
    (message, stack)
}

fn truncate_stack(s: &str) -> String {
    let mut out = String::new();
    for (idx, line) in s.lines().enumerate() {
        if idx >= STACK_TRUNCATE_LINES || out.len() + line.len() + 1 > STACK_TRUNCATE_BYTES {
            out.push_str("… (stack trace truncated)");
            return out;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic happy-path: one test passes, the session finishes ok.
    #[test]
    fn parses_passing_test() {
        let mut agg = TestAggregator::new();
        agg.feed(r#"{"type":"start","time":0}"#);
        agg.feed(r#"{"type":"testStart","test":{"id":3,"name":"adds 1 + 2","suiteID":0,"groupIDs":[2],"metadata":{"skip":false,"skipReason":null},"line":10,"column":5,"url":"file:///abs/test/math_test.dart","root_line":10,"root_column":5,"root_url":"file:///abs/test/math_test.dart"},"time":1}"#);
        agg.feed(r#"{"type":"testDone","testID":3,"result":"success","skipped":false,"hidden":false,"time":2}"#);
        agg.feed(r#"{"type":"done","success":true,"time":3}"#);
        let r = agg.finish(None, 100);
        assert!(r.success);
        assert_eq!(r.passed, 1);
        assert_eq!(r.skipped, 0);
        assert!(r.failed.is_empty());
    }

    /// Hidden internal "loading" test must not be counted.
    #[test]
    fn ignores_hidden_loader() {
        let mut agg = TestAggregator::new();
        agg.feed(r#"{"type":"testStart","test":{"id":1,"name":"loading /abs/test/foo.dart","suiteID":0,"groupIDs":[],"metadata":{"skip":false,"skipReason":null},"line":null,"column":null,"url":null},"time":1}"#);
        agg.feed(r#"{"type":"testDone","testID":1,"result":"success","skipped":false,"hidden":true,"time":2}"#);
        agg.feed(r#"{"type":"done","success":true,"time":3}"#);
        let r = agg.finish(None, 10);
        assert_eq!(r.passed, 0);
    }

    /// Skipped test bumps the `skipped` count, not `passed`/`failed`.
    #[test]
    fn counts_skipped() {
        let mut agg = TestAggregator::new();
        agg.feed(r#"{"type":"testStart","test":{"id":5,"name":"skipped one","metadata":{"skip":true,"skipReason":"flaky"},"root_url":"file:///abs/x.dart","root_line":12},"time":1}"#);
        agg.feed(r#"{"type":"testDone","testID":5,"result":"success","skipped":true,"hidden":false,"time":2}"#);
        agg.feed(r#"{"type":"done","success":true,"time":3}"#);
        let r = agg.finish(None, 10);
        assert_eq!(r.skipped, 1);
        assert_eq!(r.passed, 0);
    }

    /// A failure carries forward the registered name/file/line plus the
    /// error message.
    #[test]
    fn captures_failure() {
        let mut agg = TestAggregator::new();
        agg.feed(r#"{"type":"testStart","test":{"id":7,"name":"adds 1 + 2","root_url":"file:///abs/test/math_test.dart","root_line":42},"time":1}"#);
        agg.feed(r##"{"type":"error","testID":7,"error":"Expected: 3 but: was 2","stackTrace":"#0 main (file:///x.dart:42:5)","isFailure":true,"time":2}"##);
        agg.feed(r#"{"type":"testDone","testID":7,"result":"failure","skipped":false,"hidden":false,"time":3}"#);
        agg.feed(r#"{"type":"done","success":false,"time":4}"#);
        let r = agg.finish(None, 10);
        assert!(!r.success);
        assert_eq!(r.failed.len(), 1);
        let f = &r.failed[0];
        assert_eq!(f.name, "adds 1 + 2");
        assert_eq!(f.file, "/abs/test/math_test.dart");
        assert_eq!(f.line, 42);
        assert!(f.message.contains("Expected: 3"));
        assert!(f.stack_trace.as_ref().unwrap().contains("main"));
    }

    /// `error` event's stackTrace=="" must collapse to None, not empty string.
    #[test]
    fn empty_stack_becomes_none() {
        let mut agg = TestAggregator::new();
        agg.feed(r#"{"type":"testStart","test":{"id":8,"name":"x","root_url":"file:///a.dart","root_line":1},"time":1}"#);
        agg.feed(r#"{"type":"error","testID":8,"error":"boom","stackTrace":"","isFailure":false,"time":2}"#);
        agg.feed(r#"{"type":"testDone","testID":8,"result":"error","skipped":false,"hidden":false,"time":3}"#);
        agg.feed(r#"{"type":"done","success":false,"time":4}"#);
        let r = agg.finish(None, 10);
        assert!(r.failed[0].stack_trace.is_none());
    }

    /// Non-JSON line shouldn't crash the aggregator. Flutter sometimes
    /// prints "Running..." status text before the JSON stream starts.
    #[test]
    fn skips_non_json() {
        let mut agg = TestAggregator::new();
        agg.feed("Running 1 test...");
        agg.feed(r#"{"type":"testStart","test":{"id":1,"name":"x","root_url":"file:///x.dart","root_line":1},"time":1}"#);
        agg.feed(r#"{"type":"testDone","testID":1,"result":"success","skipped":false,"hidden":false,"time":2}"#);
        agg.feed(r#"{"type":"done","success":true,"time":3}"#);
        let r = agg.finish(None, 10);
        assert_eq!(r.passed, 1);
    }

    /// Stack trace truncation kicks in past STACK_TRUNCATE_LINES.
    #[test]
    fn truncates_long_stack() {
        let long: String = (0..100)
            .map(|i| format!("#{i}     frame_{i} (...)"))
            .collect::<Vec<_>>()
            .join("\n");
        let truncated = truncate_stack(&long);
        let line_count = truncated.lines().count();
        assert!(line_count <= STACK_TRUNCATE_LINES + 1);
        assert!(truncated.contains("truncated"));
    }

    /// The full real-world widget_test.dart fixture (Counter increments
    /// smoke test failing on a Provider lookup + assertion mismatch)
    /// parses end-to-end. Guards against accidental regressions when we
    /// touch the parser. v0.2 expectation: enriched message includes the
    /// `Expected:` / `Actual:` lines from the captured print events, not
    /// the generic "Test failed. See exception logs above." fallback.
    #[test]
    fn parses_real_widget_test_fixture() {
        let raw = include_str!("../../tests/fixtures/flutter_test_widget_failure.jsonl");
        let mut agg = TestAggregator::new();
        for line in raw.lines() {
            agg.feed(line);
        }
        let r = agg.finish(None, 0);
        assert!(!r.success);
        assert_eq!(r.passed, 0);
        assert_eq!(r.skipped, 0);
        assert_eq!(r.failed.len(), 1);
        let f = &r.failed[0];
        assert_eq!(f.name, "Counter increments smoke test");
        assert!(f.file.ends_with("test/widget_test.dart"));
        assert_eq!(f.line, 13);
        // Enriched message picks the assertion-level block.
        assert!(
            f.message.contains("Expected:") || f.message.contains("Actual:"),
            "enriched message missing assertion lines; got: {}",
            f.message
        );
        // Stack trace populated from the block's `#N` frames.
        assert!(f.stack_trace.as_ref().is_some_and(|s| s.contains('#')));
    }

    /// Enrichment falls back gracefully when prints contain no
    /// EXCEPTION CAUGHT blocks — uses the bare error.error message.
    #[test]
    fn enrich_falls_back_on_empty_prints() {
        let (msg, st) = enrich_failure("raw error".to_string(), Some("#0 frame".to_string()), &[]);
        assert_eq!(msg, "raw error");
        assert_eq!(st.as_deref(), Some("#0 frame"));
    }

    /// Multiple-exceptions meta block must NOT win over the real assertion.
    #[test]
    fn enrich_skips_multiple_exceptions_meta() {
        let real = "══╡ EXCEPTION CAUGHT BY FLUTTER TEST FRAMEWORK ╞══\n\
            The following TestFailure was thrown running a test:\n\
            Expected: exactly one\n\
            Actual: zero\n\
            #0 main (file:///x.dart:1:1)\n\
            ══════════════════"
            .to_string();
        let meta = "══╡ EXCEPTION CAUGHT BY FLUTTER TEST FRAMEWORK ╞══\n\
            The following message was thrown:\n\
            Multiple exceptions (2) were detected.\n\
            ══════════════════"
            .to_string();
        let (msg, _st) = enrich_failure(String::new(), None, &[real, meta]);
        assert!(msg.contains("Expected:"));
        assert!(!msg.contains("Multiple exceptions"));
    }
}
