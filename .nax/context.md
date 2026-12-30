# torii

A pass-through LLM gateway: one gateway key in front of pooled provider accounts. One Rust binary, `torii`, that is both the server (`torii serve`) and the operator's CLI.

## Commands

| What | Command |
|---|---|
| Tests on SQLite | `cargo test --locked` |
| Tests on PostgreSQL (needs Docker) | `scripts/test-postgres.sh --locked` |
| Format | `cargo fmt --check` |
| Lint | `cargo clippy --locked --all-targets -- -D warnings` |

`cargo` must be on `PATH`. With Homebrew's rustup that is `/opt/homebrew/opt/rustup/bin`.

## Where things are

| Path | What |
|---|---|
| `src/lib.rs` | `AppState`, `build_app`, `serve_with`: the start, the listeners and the stop |
| `src/server.rs` | The accept loop, connection limits, graceful stop |
| `src/proxy/` | One request: key, limits, account choice, forwarding, usage; the bad-key slowdown |
| `src/pool.rs` | Which account a request uses: rests, order, sticky sessions |
| `src/store/` | `Store`, with `sqlite/` and `postgres/`; the usage queue |
| `src/config.rs`, `src/live.rs` | The config file; `torii reload` |
| `src/admin/` | The operator's API on `admin.sock`; the CLI in `src/cli/` calls it |
| `src/ui/` | The web UI on its own port |
| `tests/common/` | `TestGateway`, `FakeUpstream`, `TestDb`, `Served` (a real `torii serve` process) |
| `build.rs` | The version that `torii --version` names, with the commit |
| `deploy/` | The launchd service |
| `README.md` | The operator's guide. A change an operator can notice is described there |

## Things to know

- Callers use one port, the operator a Unix socket, the web UI a third, loopback port.
- PostgreSQL is chosen with `TORII_DATABASE_URL` or its file form; without it, SQLite in the home directory.
- `TORII_TEST_DATABASE_URL` sends the same tests to PostgreSQL. `scripts/test-postgres.sh` sets it.
- Time is read through `clock::Clock`, so that tests can move it.
