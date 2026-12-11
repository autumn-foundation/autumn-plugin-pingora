# CLAUDE.md — autumn-plugin-pingora

Pingora reverse proxy plugin for Autumn 0.11, on Pingora 0.9. One crate.

## Commands

CI runs each gate through `cargo xtask <task>` (`xtask/src/repo.rs`). `cargo xtask list` shows the commands. `cargo xtask ci` runs all CI tasks in order. A new CI step is a task plus one `run: cargo xtask <task>` line. Do not put logic in the YAML.

- Format: `cargo fmt --all` (CI: `--check`)
- Lint: `cargo clippy --all-targets -- -D warnings` (pedantic + nursery)
- Test: `cargo test`
- Docs: `RUSTDOCFLAGS=-D warnings cargo doc --no-deps`
- Coverage: `cargo llvm-cov --fail-under-lines 85`
- Examples: `cargo run --example gateway` (runs until Ctrl-C);
  `cargo run --example fleet` and `cargo run --example cluster` check
  themselves and exit, and CI runs them
- Pre-commit hook: `git config core.hooksPath .githooks`

## Layout

`plugin.rs` (builder, `Plugin`, launch, fallback checks), `config.rs`,
`server.rs` (accept loop, drain, health and DNS loops, `PingoraHandle`),
`proxy.rs` (`ProxyHttp`), `upstream.rs` (pools, discovery, health checks;
ADR 0005), `router.rs` and
`forwarded.rs` (pure), `lifecycle.rs`, `metrics.rs`, `health.rs`,
`error.rs`.

## Rules

- README Rust snippets are doctests. Make them compile; use `no_run`, not `ignore`.
  `tests/doc_snippets.rs` checks the TOML snippets and the version pins in the docs.
- **Do not use Pingora's `Server` or listening `Service`** (ADR 0001).
  Autumn owns the process and the runtime.
- **State changes only through `LifecycleCell::apply`.** Change the spec
  table in `tests/lifecycle.rs` first.
- **Drain work runs in a spawned task**, not in the caller (ADR 0003).
- **Pingora `max_retries` counts all attempts.** Connect retries are
  capped in `fail_to_connect`; `ServerConf.max_retries` adds room for
  stale-connection retries.
- **A new upstream address starts disabled.** It gets traffic after it
  passes `healthy_threshold` checks. A failed lookup never empties a pool.
- **Examples check themselves.** `examples/support` starts child
  processes; a driver returns `Result`, so `?` drops (kills) them.
- **Trust forwarded headers by peer only** (`trusted_proxies`, ADR 0004).
  Never add a switch that trusts all clients.
- **Paths:** `router::unsafe_path` guards every request. Add a test case
  for each new bypass.
- **Metric labels stay bounded:** route names, `fallback`, `unmatched`,
  status classes. Names start with `pingora_proxy_`, never `autumn_`.
- **Config:** a new key goes in `config.rs` with a safe default, a doc
  comment, validation, and a line in the README TOML block. Use `0`/`""`
  for "unset".
- **Startup errors abort boot.** Return `PingoraError`. Never fall back
  silently.
- **Tests:** pin `.development(..)`. Wait with `common::eventually`, not
  a fixed sleep. Tests use real upstreams on port 0.
- No `unwrap`/`expect`/`panic!` in library code.
- No behavior without a test. Work RED → GREEN → REFACTOR.
- Docs and comments: short, ASD-STE100 (simple words, active voice).

## Autumn API notes (0.8.0 on crates.io)

- `TestApp` runs startup hooks, not shutdown hooks. Tests call
  `PingoraHandle::shutdown`. A failed hook panics in `build()`.
- `Plugin::contract` exists in 0.8.0 (returns `Option<PluginContract>`). This plugin does not use it yet.
- `AppState::shutdown_token` needs the `ws` feature.
- Health details show only with `[health] detailed = true`.
