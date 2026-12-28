# torii constitution

## What torii promises

- **Pass-through.** A request and its reply are forwarded unchanged, apart from the caller's gateway key, which is replaced by an account's secret. torii never converts between API formats.
- **No request is lost by an operator's change.** A reload, a key change or a stop never cuts a request in flight before its time is up.
- **Usage is never lost silently.** Queued usage rows are stored before exit, or their number is logged.
- **Fail closed.** A key, project or limit that cannot be read is a refusal, not a pass.
- **An upgrade changes nothing by itself.** New behaviour is off, or keeps today's values, until the config asks for it.

## Security

- Never log, print or return a gateway key, an account secret, the master key, a sign-in code, a cookie, a database address or password, a path, a query string, a header or a body. An error message never repeats a configured value.
- The address a caller claims in a header is not trusted unless the config names the proxy that sent it.
- Secrets are read from stdin or a file, never from the command line.
- No `unsafe`, except a single system call with a `SAFETY` comment.

## Code

- Rust stable, edition 2024. Clippy warnings are errors.
- Files stay under 400 lines. Unit tests live in `src/<module>/tests.rs`, not in the module.
- A comment says why, in plain and short sentences. No emojis.
- A new dependency needs a reason in the commit message.
- SQLite and PostgreSQL behave the same. A store change has a method on `Store` and an implementation for each, and its tests run on both.

## Tests

- Write the failing test first.
- Tests use the fake provider in `tests/common`. They never call a real provider and never touch `~/.torii`.
- Every wait in a test has a limit, and no test depends on a fixed port or on how fast the machine is.

## This repository is public

- Use neutral example names and documentation addresses (`192.0.2.0/24`, `example.test`). No private project names, machine paths, user names or local addresses, in code, tests, docs or commit messages.
