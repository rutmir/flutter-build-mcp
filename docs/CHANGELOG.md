# Changelog

## 0.2.0 — first public release (2026-06-14)

### Global / stateless model (2026-06-14)

Architectural shift: the MCP no longer needs to be launched from a
project folder with a config file. It's now **registered once globally
and knows nothing in advance** — every subprocess tool takes an optional
`project_dir` (the absolute path Claude Code already has), defaulting to
the working directory.

Rationale: Claude Code always passes the absolute project path when it
shells out to Flutter, so the MCP can receive the same path as a
parameter instead of inferring it from cwd + a per-project config file.

- **`project_dir` parameter** on `fb_info` / `fb_build` / `fb_test` /
  `fb_analyze` / `fb_pub_get` / `fb_doctor`. Optional; falls back to cwd.
  `fb_errors_diff` stays pure (no project needed).
- **Config file is now optional.** `--config` carries only power-user
  overrides (`[runner].timeout_secs` etc.). With no config, everything
  derives from the resolved project dir. `Config::with_project_dir`
  validates `pubspec.yaml`, canonicalizes the path, derives `name` from
  the basename, and auto-prefers a project-local FVM SDK
  (`<root>/.fvm/flutter_sdk/bin/flutter`).
- **Dropped `[targets].allowed`.** It was redundant — `split_target`
  already maps only a known set of target identifiers and rejects the
  rest, so it *is* the whitelist. iOS/macOS still soft-skip on non-Darwin.
- `examples/mcp.json` is now a user-level (global) registration with no
  `--config`. README rewritten around the global model.
- Verified end-to-end: server launched from `/tmp` (not a Flutter
  project), no config, `fb_info` with `project_dir` pointing at
  meditation_timer resolves correctly; an invalid `project_dir` returns
  a clean `-32602` "not a Flutter project" error.

### v0.2 feature batch (2026-06-14)

Five features extending the tool surface from 4 to 9. All landed with
unit tests + end-to-end smoke against `meditation_timer/app`; 39 unit
tests total, clippy `-D warnings` clean.

- **`--dart-define` support in `fb_build`.** New `dart_defines` object
  parameter (`{ "API_URL": "https://…" }`) → `--dart-define=K=V` flags.
  Keys validated against `[A-Za-z_][A-Za-z0-9_]*` to block arg injection
  through the MCP boundary (`is_valid_dart_define_key`). CLI: `-D K=V`.
- **Richer `TestFailure` messages.** The test parser now captures `print`
  events and reconstructs the real failure from the `EXCEPTION CAUGHT BY
  FLUTTER TEST FRAMEWORK` block — the agent gets the actual `Expected:` /
  `Actual:` assertion lines instead of Flutter's useless bare "Test
  failed. See exception logs above." Prefers assertion-bearing blocks
  over the noisy "Multiple exceptions (N) were detected" meta-block.
- **`fb_pub_get` tool.** Wraps `flutter pub get` / `flutter pub upgrade`
  (`upgrade: true`). Parser (`parser/pub_get.rs`) classifies failures as
  PackageNotFound / ConflictResolution / Network and extracts the
  implicated package from `Because … depends on <pkg> …`. Success path
  reports `outdated_count`. Raw-log fallback on unclassifiable failures.
- **`fb_doctor` tool.** Wraps `flutter doctor`, returns per-check
  `{ name, status: pass|warning|fail|unknown, summary, details[] }`.
  Parser (`parser/doctor.rs`) reads the `[glyph] Name (summary)` block
  format with indented advisory details (capped at 8 lines).
- **`fb_errors_diff` tool.** Pure, synchronous (no subprocess). Multiset
  diff of two diagnostic arrays keyed on `(file, severity, code,
  message)` — ignores line/col so a shifted diagnostic counts as
  unchanged, and handles N identical lints in one file correctly.
  Returns `{ added[], removed[], unchanged_count }`. The bookkeeping an
  LLM does unreliably across dozens of entries, done deterministically.
  CLI: `errors-diff <base.json> <head.json>`.

Tool surface is now: `fb_info`, `fb_build`, `fb_test`, `fb_analyze`,
`fb_pub_get`, `fb_doctor`, `fb_errors_diff`.

### Initial scaffold (2026-06-14)

- Locked v0.1.0 design — see `docs/design.md`
- Project layout mirrors code-search-mcp: single Cargo crate, single binary
- Stubs in place for `config`, `report`, `runner`, `parser/{build,test,analyze}`,
  `categorize`, `serve`
- MCP stdio loop scaffolded (handshake + tools/list); tool calls return
  "not implemented" pending parser work
- Public-facing template in `examples/CLAUDE.md` instructing Claude Code to
  prefer `fb_*` MCP tools over `Bash(flutter ...)`
- Tool naming: `fb_info`, `fb_build`, `fb_test`, `fb_analyze` (single-project model)

### Build parser + runner landed (2026-06-14)

- `src/parser/build.rs`: regex-free Dart compiler diagnostic parser
  (`<path>:<line>:<col>: <severity>: <message>` form). 9 unit tests
  cover Error/Warning/Info severities, YAML configs, gradle-line
  rejection, non-dart-path rejection, internal-colon preservation,
  artifact `Built <path>` extraction with and without status glyphs.
- `src/runner.rs::run_build` now actually spawns flutter:
  - `--no-color` if `[runner].no_color` is true
  - Hard timeout via `tokio::time::timeout`; kills child on expiry
  - Concurrent stdout/stderr line readers
  - **iOS / macOS soft-skip** on non-Darwin: target identifier triggers
    a `BuildReport { success: false, errors: [{ category:
    PlatformSpecific, source: Runtime }] }` instead of `isError: true`
  - **Raw-log fallback**: when flutter exits non-zero but no diagnostics
    were parsed (infra failures like a stalled gradle wrapper download),
    captured stdout+stderr is written to a tmp file and `raw_log_path`
    points the agent at it. Keeps the loop unblocked even when the
    parser sees nothing structured.
  - `success` is true iff exit was zero, no errors parsed, AND an
    artifact path was extracted.
- `Config::load` resolution matches code-search-mcp pattern: `root` is
  resolved relative to the process working directory (not config-file
  dir), then canonicalized to an absolute symlink-resolved path.
- `target` identifier system: hyphenated `apk-debug` / `apk-release` /
  `web-debug` etc. mapped via `split_target` to `flutter build <sub>
  --<mode>`. iOS/macOS/windows allowed in mapping; gated by the
  per-config `[targets].allowed` whitelist for arg-injection defense.
- End-to-end smoke against `meditation_timer/app` confirmed:
  - `check` walks config → probes flutter 3.38.5 → validates pubspec.yaml
  - `build` spawns and streams correctly; gradle wrapper failure in the
    sandbox surfaces as `success: false` with raw_log_path set.

Streaming `notifications/progress` and the test/analyze parsers still
pending — those land in subsequent iterations.

### Test parser + runner landed (2026-06-14)

- `src/parser/test.rs`: stateful `TestAggregator` parsing
  `flutter test --reporter=json` event streams. Handles `testStart`,
  `error`, `testDone`, `done`; filters out hidden internal "loading"
  tests; counts passed/skipped; collects `TestFailure { name, file,
  line, message, stack_trace }` for failed and errored tests.
- Stack-trace truncation at 30 lines / 2 KB so a single Flutter
  exception (which routinely runs 80+ frames) doesn't dominate the
  token budget.
- 8 unit tests covering passing, skipped, failure, hidden-loader,
  empty-stack→None, non-JSON-line resilience, long-stack truncation,
  and a real-world widget_test.dart fixture (in
  `tests/fixtures/flutter_test_widget_failure.jsonl`) captured from
  meditation_timer/app.
- `src/runner.rs::run_test` actually spawns flutter:
  - `--reporter=json` + optional `--no-color`
  - `--plain-name <pattern>` when caller passes `name_pattern`
  - Positional `filter` arg for path/glob filtering
  - Same timeout discipline as `run_build`
  - Relativizes failure file paths against the project root before
    returning, so reports stay portable
- End-to-end smoke against `meditation_timer/app` confirmed: the
  failing `Counter increments smoke test` is correctly identified at
  `test/widget_test.dart:13` with the assertion message preserved.

17 unit tests total (9 build parser, 8 test parser).

### Analyze parser + runner landed (2026-06-14)

- `src/parser/analyze.rs`: bullet-separated text parser for
  `flutter analyze --machine` output (which, despite the flag name, is
  NOT JSON — Flutter emits `<severity> • <message> • <file>:<line>:<col>
  • <code>` lines). 7 unit tests cover warning/info/error severities,
  summary/header line rejection, malformed-input rejection, and
  defensive behavior on bullets embedded in messages.
- `analyze_category` overlay: maps the analyzer's canonical codes
  (`unused_import`, `deprecated_member_use`, `undefined_identifier`,
  `argument_type_not_assignable`, `uri_does_not_exist`, …) to specific
  `Category` buckets directly, falling back to the generic heuristic in
  `categorize::classify` for unrecognized codes.
- `src/runner.rs::run_analyze` actually spawns flutter:
  - `--machine --no-pub` + optional `--no-color`
  - Sorts diagnostics into errors/warnings/infos vectors by severity
  - `success` ↔ `errors.is_empty()` (warnings/infos never fail the report)
  - Same timeout discipline as `run_build` / `run_test`
- End-to-end smoke against `meditation_timer/app` confirmed:
  - 11.7 s, 0 errors, 1 warning (`unused_import` in
    `lib/infrastructure/locator.dart:5:8`), 38 infos (mostly
    `deprecated_member_use` for `withOpacity`)
  - Each diagnostic carries `code`, `category: lint`, exact `file:line:col`

24 unit tests total (9 build, 8 test, 7 analyze).

### Concurrent serve loop + streaming progress + clean cancellation (2026-06-14)

Big refactor of `src/serve.rs` to mirror code-search-mcp's per-call
task model. The previous serve loop ran tool calls synchronously on
the main loop, which meant a long `fb_build` blocked all other MCP
traffic and `notifications/cancelled` had nowhere to land. Now:

- Dedicated stdin reader task pumps lines into an mpsc channel.
- Main loop selects on (incoming line, outgoing message).
- `tools/call` spawns its own tokio task, registered in an
  `Arc<Mutex<HashMap<id_key, oneshot::Sender>>>` map. The task races
  the runner future against the cancel oneshot in `tokio::select!`.
- `notifications/cancelled` looks the request id up in the in-flight
  map and fires the oneshot, preempting the runner.
- **Kill-on-stdin-close**: on EOF the loop drains the in-flight map
  and fires every cancel oneshot before returning. Combined with the
  new `cmd.kill_on_drop(true)` on all `flutter` subprocesses (build,
  test, analyze), a Claude Code session ending mid-build SIGKILLs the
  gradle / dart-compile children immediately — no zombies.
- **Streaming progress**: new public `serve::ProgressSink` carrying
  the client's `_meta.progressToken` plus an `mpsc::UnboundedSender`
  back to the outgoing wire. `run_build` / `run_test` / `run_analyze`
  take `Option<ProgressSink>` and emit `notifications/progress`
  messages at key transitions (start, per-diagnostic, per-artifact,
  end-of-run summary). Progress notifications go directly to Claude
  Code's UI status line — zero token cost in the model's context.
- End-to-end MCP smoke against `meditation_timer/app` confirmed:
  `tools/call fb_analyze` with `progressToken: "tok-abc"` delivers
  two interleaved `notifications/progress` (start + summary) before
  the final response, all keyed to the same token.

v0.1.0 scope checklist is now fully green.
