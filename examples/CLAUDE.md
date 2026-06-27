# Project instructions for Claude Code

> Drop a copy of this file at your project root as `CLAUDE.md` and adjust
> the "Project-specific notes" section. The rule below lifts `fb_*` MCP
> tools above Claude Code's habitual `Bash(flutter ...)` pattern — without
> a project-level instruction, the MCP gets ignored because tool
> descriptions alone don't outweigh ingrained shell habits.

## Flutter operations → use `fb_*` MCP tools

For **any** Flutter CLI operation in this project, use the MCP tools
**before** Bash:

- `fb_build` instead of `Bash(flutter build ...)` — supports `target`,
  `mode`, and `dart_defines` (compile-time `--dart-define=K=V` constants)
- `fb_test` instead of `Bash(flutter test ...)` — failures carry the real
  `Expected:` / `Actual:` assertion message, not just "test failed"
- `fb_analyze` instead of `Bash(flutter analyze ...)`
- `fb_pub_get` instead of `Bash(flutter pub get ...)` — resolver failures
  come back classified (PackageNotFound / ConflictResolution / Network)
- `fb_doctor` instead of `Bash(flutter doctor)` — per-check Pass/Warning/Fail
- `fb_info` to discover what target identifiers are available
- `fb_errors_diff` to compare two diagnostic sets (e.g. "did my edit add
  new analyzer errors?") — line-shift-tolerant, deterministic

### Why this rule

`flutter build` and friends print 500-5000 tokens of mixed
progress / ANSI-colored / stack-trace output per invocation. The MCP
parses that into a typed report (`{ file, line, severity, category,
message }`) and returns 50-500 tokens of the same information — a
10-50× reduction that pays for itself within the first fix→build→fix
loop.

The structured form is also easier to act on: instead of regex-extracting
file paths from `lib/foo.dart:42:13: Error: ...`, the agent gets
`{ file: "lib/foo.dart", line: 42, col: 13, severity: "error",
category: "type_error", ... }` directly.

### When raw `flutter` via Bash is still right

- `flutter --version`, `flutter pub outdated`, and other one-shot tooling
  commands the MCP doesn't wrap
- Inspecting build/output artifacts (`ls build/...`, `unzip -l app.apk`)
- Anything not currently exposed as an `fb_*` tool

### Workflow pattern

```
1. Got a build failure or feature change touching Dart code
2. fb_build { target?: "apk-debug" } — get errors as Diagnostic[]
3. For each error, code_search "<3-10 word symptom>"
   or Read the file:line directly from the diagnostic
4. Edit the fix
5. fb_build again → if errors > 0, repeat
6. fb_test to confirm nothing else broke
```

`fb_analyze` is the cheapest of the three (~5-30 s); run it before
`fb_build` (30 s - 5 min) when you want a quick lint/type check
without a full compile.

## Project-specific notes

<!-- Replace this section with notes about your specific Flutter project:
     directory layout, key files, important state-management patterns,
     anything Claude Code should know before touching the codebase. -->

- Project root: `<your-project>`
- Main entry: `lib/main.dart`
- Tests live in: `test/`
- Build flavors: `<list-here>`
