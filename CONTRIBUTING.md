# Contributing

Thanks for reading. This project is small and opinionated; before
opening a large PR, please open an issue so we can agree the shape of
the change first.

## Development

```bash
cargo build                     # debug build
cargo test                      # unit tests
cargo fmt && cargo clippy -- -D warnings   # required before pushing
cargo build --release           # release binary at target/release/flutter-build-mcp
```

CI runs the same four checks (fmt, clippy with `-D warnings`, test,
release build); a green tree is the bar.

## What's in scope

- New `flutter` subcommands worth wrapping (e.g. `flutter pub get` with
  parsed dependency-resolution errors)
- Improvements to diagnostic categorization — better mapping from
  analyzer codes to the [`Category`](src/report.rs) enum
- Robustness against Flutter version drift in `--machine` / `--reporter=json`
  output

## What's not in scope (right now)

- Multi-app dispatch: one MCP instance still serves one project. If you
  have N apps, run N configs.
- Daemon mode for the `flutter` subprocess: each tool call spawns fresh.
  Cold-start cost is acceptable; bring data if you disagree.
- Persistent caching of past reports server-side: the conversation
  history is the cache.

See [docs/design.md](docs/design.md) for the full rationale.

## Style

- `anyhow::Result` with `.context("…")` at every API boundary
- `tracing` for logs; **never `println!` from anything reachable from
  `serve` mode** — stdout is reserved for MCP JSON-RPC framing
- Comments only for non-obvious *why* (hidden constraints, invariants);
  don't restate what well-named code already says
- Async via tokio; `tokio::time::timeout` for per-op timeouts

## Code review

PRs go through one human reviewer (the maintainer). Expect feedback on:
naming, error semantics (especially the "code-level failure" vs
"infrastructure failure" split), and whether new TOML fields are truly
necessary.
