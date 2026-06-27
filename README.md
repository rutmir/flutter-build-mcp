# flutter-build-mcp

A single-binary [MCP](https://modelcontextprotocol.io) server that wraps
`flutter build` / `test` / `analyze` / `pub get` / `doctor` and returns
**structured JSON diagnostics** instead of raw stdout/stderr.

It exists for one reason: when a coding agent runs `flutter build`
inside a fix→build→fix loop, raw Flutter output burns 500-5000 tokens
of mixed progress, ANSI color codes, and stack traces *per call*.
`flutter-build-mcp` parses that into 50-500 tokens of typed `{ file,
line, severity, category, message }` records that drop straight into
the next step of the loop. 10-50× smaller, easier to act on, no regex.

It's **global and stateless**: register it once, and every tool call
takes a `project_dir` (the absolute path Claude Code already has),
defaulting to the working directory. No per-project config, no
launching from a specific folder.

This is a sibling project of
[code-search-mcp](../code-search-mcp/) — same author, same single-binary
Rust philosophy.

## Tools

`fb_info`, `fb_build`, `fb_test`, `fb_analyze`, `fb_pub_get`,
`fb_doctor`, `fb_errors_diff`. All subprocess tools accept an optional
`project_dir`; `fb_errors_diff` is a pure deterministic diagnostic diff.

## Quick start

```bash
cargo build --release    # binary at target/release/flutter-build-mcp

# One-shot from the CLI (defaults to the current directory):
./target/release/flutter-build-mcp build --target apk-debug
./target/release/flutter-build-mcp --project-dir /path/to/app analyze
```

Wire it into Claude Code by adding [`examples/mcp.json`](examples/mcp.json)
to your **user-level** `~/.claude.json` (global) — it then works in any
Flutter project without per-project setup. A project-level `.mcp.json`
works too if you prefer.

## Config (optional)

The server needs **no config file**. Project identity comes from the
`project_dir` tool parameter (or `--project-dir` / cwd on the CLI). The
Flutter binary is `flutter` on PATH, or a project-local FVM SDK
(`<root>/.fvm/flutter_sdk/bin/flutter`) when present.

A TOML file is only for power-user overrides (custom `timeout_secs`):

```bash
flutter-build-mcp --config /path/to/flutter-build.toml serve
```

See [`examples/flutter-build.toml`](examples/flutter-build.toml).

## Make Claude Code prefer `fb_*` over `Bash(flutter)`

Tool descriptions alone don't always override Claude Code's habitual
patterns. To make `fb_*` the default for Flutter operations, drop a
project-level `CLAUDE.md` at the project root:

```bash
cp examples/CLAUDE.md /path/to/your/project/CLAUDE.md
```

Then edit the bottom section to describe your project specifically.

## License

Dual-licensed under either of [MIT](LICENSE-MIT) or
[Apache-2.0](LICENSE-APACHE), at your option. Same terms as
code-search-mcp.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).
