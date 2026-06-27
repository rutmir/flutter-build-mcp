# flutter-build-mcp v0.1.0 design

Locked design for the first working release. All major decisions agreed
on 2026-06-13/14. This document is the source of truth for v0.1.0; later
versions get their own design notes appended at the bottom.

## What this is

A single-binary Rust MCP server that wraps a Flutter project's CLI
operations — `flutter build`, `flutter test`, `flutter analyze` — and
returns **structured JSON diagnostics** instead of raw stdout/stderr.

The point is token economy and reliability inside Claude Code sessions:
a typical `Bash(flutter build)` returns 500-5000 tokens of ANSI-colored
noise that the LLM has to parse with regex; this MCP returns 50-500
tokens of typed `{file, line, message, category}` records that drop
straight into the agent's fix→build→fix loop.

## Locked decisions

> **SUPERSEDED 2026-06-14 — global / stateless model.** The
> "single-project, config-per-project" decision below was replaced after
> realizing Claude Code already hands every shell-out the absolute
> project path. The MCP is now registered once globally and takes an
> optional `project_dir` on each tool (default cwd); the config file is
> optional (power-user `[runner]` overrides only). `Config::with_project_dir`
> resolves/validates the project per call; `[targets].allowed` was dropped
> (`split_target` is the whitelist). The sections below are kept for
> history — read them as "how we first shipped v0.1.0", not current truth.
> See CHANGELOG → "Global / stateless model".

### Model: single-project (superseded → global)

One MCP instance serves **one** Flutter project. No multi-app dispatch,
no `app` parameter on tools. Mirrors the per-project pattern of
code-search-mcp (one config → one project identity).

Implication: a workspace with three Flutter apps (like ROEX) gets three
separate `.claude/flutter-build.toml` configs and three MCP server
entries in `.mcp.json`.

### Config: code-search-mcp pattern

- `--config` arg on the CLI; if omitted, default to `.claude/flutter-build.toml`
  relative to the working directory (i.e. project root when Claude Code
  launches the server)
- Same shape philosophy as code-search-mcp: `[project]` block declares
  identity, peer blocks configure subsystems
- See `examples/flutter-build.toml` for the annotated reference

### Tools

Four MCP tools, all operating on the single configured project:

| Name | Input | Output |
|---|---|---|
| `fb_info` | `{}` | project name + root + default_target + available_targets + flutter_version |
| `fb_build` | `{ target?: string, mode?: "debug"\|"release"\|"profile" }` | `BuildReport` |
| `fb_test` | `{ filter?: string, name_pattern?: string }` | `TestReport` |
| `fb_analyze` | `{}` | `AnalyzeReport` |

No `fb_list_apps` (only one app). No `errors_diff` in v0.1.0 (deferred).

### Error semantics — critical to get right

- **Code-level failures** (compile error, test failure, lint warning) →
  successful MCP response with `success: false` in the report body. The
  agent reads structured diagnostics and continues its loop.
- **Infrastructure failures** (flutter binary missing, project root
  doesn't exist, timeout, sandbox EACCES) → MCP error response with
  `isError: true`. The agent should escalate or stop.

Conflating these breaks the feedback loop: the agent treats "build
failed because of a type error" as fatal and gives up.

### iOS / macOS targets on non-Darwin host

Soft-skip: if config's `[targets].allowed` contains an Apple target and
the host is Linux, `fb_build(target="ios")` returns a successful response
with `BuildReport { success: false, errors: [{ category: PlatformSpecific,
message: "ios target requires Darwin host", source: Runtime }] }`.

The agent learns "this won't work here" structurally and switches
target without a system-level escalation.

### Streaming progress

`fb_build` and `fb_analyze` can take 30-300s and 5-30s respectively.
Both stream `notifications/progress` over the MCP channel as the parser
sees `--machine` events from Flutter.

Progress notifications **do not enter the LLM's conversation context** —
Claude Code surfaces them in its UI status line. Token-wise they cost
zero; UX-wise they prevent the user from staring at a frozen prompt.

The final response is still a single `BuildReport` / `AnalyzeReport`
delivered when the child process exits.

### Stateless

No persistent state between calls. Each `fb_build` invocation is
self-contained:
- No "last build" cache
- No diff-vs-previous reporting
- No on-disk artifacts beyond what Flutter itself writes to `build/`

Justification: the conversation history already serves as the agent's
cache. If `fb_build` returned 5 errors at step N and 3 at step N+1, both
reports are in the agent's context and the diff is computable by the
LLM. A server-side cache would add complexity (invalidation, partial
reports, sync between sessions) for marginal token benefit.

### Cancellation: kill on stdin close

When the MCP stdin closes (Claude Code session ends, parent process
killed), any in-flight `flutter` child gets SIGTERM, then SIGKILL after
a short grace period. Leaving zombie flutter processes is mess the user
has to clean up by hand.

In-flight builds also cancel on `notifications/cancelled` from the
client, same as code-search-mcp.

### Process isolation

Each tool call spawns a fresh `flutter` subprocess. No daemon mode, no
`flutter pub run`-style persistent JIT VM. Cold-start cost is real
(~200ms for `flutter --version`, ~1-3s for build context setup) but
trades for predictability and simpler crash semantics.

If profiling later shows this is the bottleneck, an opt-in daemon mode
can be added in v0.2.

## Flutter CLI capabilities (verified 2026-06-14)

A `flutter build apk --help -v` audit produced a few facts that change
parser design from initial assumptions:

- **`flutter build <target>` does NOT support `--machine`.** That flag
  only applies to `flutter --version --machine`. Build output is plain
  text from a chain of sub-tools (`pub`, `dart compile`, gradle, etc.).
- **`flutter analyze --machine`** outputs documented machine-readable
  JSON. This is the *only* command in the chain with a clean structured
  feed. Parse straight from JSON events.
- **`flutter test --reporter=json`** emits one JSON event per test
  lifecycle transition. Documented and stable across the 3.x line.
- `--no-color` is supported on all three commands (`--[no-]color`).
  Always pass it for predictable text parsing.

Consequence: the **build parser is regex-driven, not JSON-driven**. It
recognizes the Dart compiler diagnostic pattern
(`<path>:<line>:<col>: <severity>: <message>`), the gradle/pub error
patterns, and a "Built X" success line for artifact extraction. Anything
the parser fails to classify gets dumped to `raw_log_path` for the
agent to fall back on.

## Out of scope for v0.1.0

- iOS / macOS / Windows target execution (config-allowed, runtime soft-skipped)
- `errors_diff` tool (cross-build comparison)
- Auto-discovery of Flutter projects (was discussed; not needed in the
  single-project model)
- Daemon mode for `flutter` subprocesses
- Persistent caching of last build report
- `flutter pub get` / dependency management tools
- Multi-flavor / multi-architecture matrix builds beyond the configured `default_target`
- Custom `--dart-define` flag passing (v0.2 addition once we see the use case)

## v0.1.0 scope checklist

The MVP shipping bar:

- [x] `cargo build --release` produces a working binary
- [x] `flutter-build-mcp check` validates a config and probes `flutter --version` on the target's PATH
- [x] `fb_info` returns project metadata via MCP
- [x] `fb_build` runs `flutter build apk --debug` on `meditation_timer/app` (our debug target) and returns a parsed `BuildReport`
- [x] `fb_test` runs `flutter test --reporter=json` and returns a parsed `TestReport`
- [x] `fb_analyze` runs `flutter analyze --machine` and returns parsed diagnostics
- [x] Progress notifications stream during long-running tool calls
- [x] iOS target on Linux returns a soft-skip `BuildReport`
- [x] Kill-on-stdin-close works end-to-end (manual smoke test)
- [x] `examples/flutter-build.toml`, `examples/mcp.json`, `examples/CLAUDE.md` are accurate
- [x] README explains setup in <5 minutes

Bonus delivered in build-parser iteration:
- [x] Raw-log fallback when parser finds nothing structured on a failed build

## v0.2 scope (delivered 2026-06-14)

Closing the main "still have to drop to Bash" gaps. Tool surface 4 → 9.

- [x] `--dart-define` support in `fb_build` (`dart_defines` object param,
      key validation against arg injection)
- [x] Richer `TestFailure` messages — capture `print` events, extract the
      real `Expected:` / `Actual:` assertion from the framework exception
      block instead of the bare "Test failed." string
- [x] `fb_pub_get` tool with classified resolver errors
      (PackageNotFound / ConflictResolution / Network) + `outdated_count`
- [x] `fb_doctor` tool with per-check Pass/Warning/Fail/Unknown status
- [x] `fb_errors_diff` tool — deterministic line-shift-tolerant multiset
      diff of two diagnostic sets

### Still deferred (v0.3+)

- Daemon mode for `flutter` subprocesses (cold-start ~200ms isn't biting)
- Persistent server-side caching of reports (conversation history is the cache)
- Auto-discovery of Flutter projects (single-project model makes it moot)
- Multi-flavor / multi-architecture matrix builds
- `fb_codegen` wrapper for `build_runner`
- Git-baseline variant of `fb_errors_diff` (run analyze on a git ref via
  worktree and diff automatically, instead of the agent passing both sets)

## Resolved implementation questions

- Flutter `--machine`: confirmed `build` has NO `--machine` (text parser);
  `test --reporter=json` and `analyze --machine` are structured. Doctor and
  pub are plain text. Parsers handle each format's real shape (see commit
  history / parser module docs).
- Diagnostic category mapping: shipped a coarse 7-bucket enum; analyzer
  codes get an explicit overlay (`analyze_category`), everything else falls
  back to the keyword heuristic in `categorize::classify`.
- `fb_test --plain-name`: yes, wired via the `name_pattern` argument.
- `TestFailure.stack_trace` truncation: 30 lines / 2 KB, whichever first.
  Failure message body capped at 10 lines / 1 KB.
