# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working
with code in **this** repository. Note: `examples/CLAUDE.md` is a
template that users of this MCP copy into *their own* Flutter project —
it is not instructions for this repo.

## What this is

Single-binary Rust MCP server that wraps `flutter build` / `test` /
`analyze` for one Flutter project. Returns typed JSON `Diagnostic` /
`BuildReport` / `TestReport` / `AnalyzeReport` instead of raw stdout.
Exposed to Claude Code as four MCP tools (`fb_info`, `fb_build`,
`fb_test`, `fb_analyze`) over stdio JSON-RPC.

Sibling of code-search-mcp; same per-project config pattern, same
"single binary, no Node/Python" philosophy.

## Commands

```bash
cargo test                                      # unit tests
cargo build --release                           # binary at target/release/flutter-build-mcp
cargo fmt && cargo clippy -- -D warnings        # required before pushing
```

Smoke-testing the actual `flutter` integration requires a Flutter
installation on PATH (or set `[runner].flutter_bin` in the test config)
and a real Flutter project. Use one of the team's apps (e.g.
meditation_timer) by pointing `--config` at a local TOML.

## Architecture

Data flow per tool call:

1. `serve.rs` reads a JSON-RPC line from stdin, parses the
   `tools/call` request, dispatches to `runner::run_*`.
2. `runner.rs` spawns a `flutter` child process with the appropriate
   `--machine` / `--reporter=json` flag, hooked up to a parser in
   `parser/{build,test,analyze}.rs`.
3. The parser converts the child's structured output to `Vec<Diagnostic>`
   (or `TestFailure`), forwarding intermediate progress events to the
   MCP `notifications/progress` channel as they arrive.
4. `categorize.rs` maps each raw diagnostic to our coarse `Category`
   enum (`CompileError` / `TypeError` / `MissingImport` / `Lint` /
   `DependencyResolution` / `PlatformSpecific` / `Other`).
5. `runner.rs` assembles the final report and returns it; `serve.rs`
   serializes it as JSON and writes one MCP response line.

## Hard constraints

- **stdout is reserved for MCP JSON-RPC framing.** Never `println!`
  from anything reachable from `serve`. Use `tracing` (subscriber writes
  to stderr).
- **Code-level failures (compile error, test failure) → successful MCP
  response with `success: false`.** Only infrastructure failures
  (flutter missing, project root absent, timeout) use `isError: true`.
  Conflating these breaks the agent's feedback loop.
- **Whitelist of build targets must hold.** `[targets].allowed` in the
  config is the only thing standing between the MCP boundary and
  arbitrary `flutter build <arg>` execution. Don't bypass.
- **Single-project model.** One MCP instance, one Flutter project. If
  you find yourself adding an `app` parameter to tool inputs, you're
  diverging from the design.

## Adding a tool

If you're wrapping a new `flutter` subcommand:

1. Add a `run_*` stub in `runner.rs` returning a typed report struct
   from `report.rs`.
2. If output is non-trivial, add a parser module under `parser/`.
3. Wire it up in `serve.rs::handle_tools_list` (input schema +
   description) and `handle_tools_call` (dispatch).
4. Add a CLI subcommand in `main.rs` for debugging without the MCP
   transport.
5. Update `examples/CLAUDE.md` so users know the new tool exists.

## Conventions

- `anyhow::Result` with `.context("…")` at every API boundary.
- Comments only for non-obvious *why*; never restate code or reference
  past states.
- Tracing levels: `info` for state transitions, `debug` for per-event
  detail, `warn` for recoverable issues, `error` only for aborts.
- Tool descriptions in `handle_tools_list` should lead with a strong
  "PREFER over Bash(flutter ...)" signal — see code-search-mcp's
  precedent (its `code_search` description starts with "PREFERRED
  first-line search").
