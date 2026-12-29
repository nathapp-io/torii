# SPEC: ChatGPT sign-in

## Summary

Let a provider's accounts be ChatGPT sign-ins as well as API keys. The operator signs in once with `torii account login`, torii keeps the tokens sealed and refreshes them itself, and callers go on using a gateway key. Several sign-ins form a pool like any other accounts.

## Motivation

- The Codex backend takes no API key, only the access token of a ChatGPT sign-in, so torii cannot stand in front of it today.
- Each tool therefore needs a sign-in of its own on every machine. Tools that share one sign-in break each other: a refresh token works once, and whoever refreshes second is signed out.
- With one owner of the sign-in, every tool uses it through a gateway key, with torii's limits, usage records and account switching.

## Design

### Approach

Applies to: background.

An account of the new kind holds a set of tokens where an API key account holds a key. A provider says with `auth = "chatgpt"` that its accounts are sign-ins, so the two kinds never mix within a provider. The sign-in uses OpenAI's device code flow, which needs no browser on the gateway's machine. torii ships without a client id: the operator sets one, and until then a sign-in is refused. Requests and replies are forwarded unchanged, as for any provider.

### Settings (US-001)

```toml
[chatgpt]
client_id = "example-client-id"          # no default
issuer = "https://auth.openai.com"       # the default

[providers.openai-codex]
base_url = "https://chatgpt.com"
auth = "chatgpt"
```

- `client_id` is 1 to 128 visible ASCII characters without a space. It may be absent.
- `issuer` follows the rules of a provider's `base_url`: http or https, no user name, password, query or fragment, and plain http only to a loopback host. There is no `allow_insecure_http` for it. A trailing slash makes no difference.
- `auth = "chatgpt"` is valid without a `[chatgpt]` table. Such a config loads.
- An error names the setting and never repeats its value.
- `credentialed` in `src/proxy/attempt.rs` disables an account when `apply_credential` fails. Until US-006 it therefore skips every account of a provider with `auth = "chatgpt"` before it calls `apply_credential`: nothing is sent and nothing is disabled.
- The example in `config.example.toml` is commented out, so that file still has three providers.
- `torii reload` takes over a changed `[chatgpt]` table and names it `chatgpt` among the changed settings, after `stop` and `trusted_proxies`.

### Integration: settings (US-001)

Baselines are stated only to locate the code; they are never the interface to implement.

- `AuthStyle` in `src/config.rs`. Baseline: `Mirror`, `Bearer`, `XApiKey`, `Header(String)`, `None`. Target: the same and `ChatGpt`.
- `Config` in `src/config.rs`. Baseline: `listen`, `ui`, `stop`, `trusted_proxies`, `providers`. Target: the same and `chatgpt: ChatGptConfig`, which has `client_id: Option<String>` and `issuer: Url`.
- `changes()` in `src/live.rs` names every field of `Config` without `..`. Target: it compares `chatgpt` too.

### What an account stores (US-002, US-003)

- The kind is stored as `chatgpt` in the column `kind`, beside `api_key`. `AccountKind` gains `ChatGpt`.
- The tokens are one JSON object, sealed with the master key in the column `secret`: `access_token`, `refresh_token`, `account_id`, `expires_at` and `obtained_at`. The two times are seconds since 1970.
- The type that holds them does not implement `Debug`.

### Store (US-002)

Each has a method on `Store` and an implementation for SQLite and for PostgreSQL.

- `sign_in_account(provider, name, sealed, check)` adds a `chatgpt` account after the provider's existing ones. When a `chatgpt` account of that provider and name exists, it gets the new secret, is enabled and keeps its id and position. When an `api_key` account has that name, the result is `StoreError::DuplicateAccount`. `check` is as for `add_account_under_known_key`.
- `refreshed(id, old, new, check)` replaces the secret only while the stored one is still `old`, and says whether it did. It changes nothing else about the account.
- `claim_refresh(id, holder, now, until)` gives the right to refresh the account to one holder, and says whether it did. A claim stands until `until`; after that another holder may take it. That holds for the same holder too. It is one statement, so two holders never both get it.
- `release_refresh(id, holder)` ends the claim if `holder` still has it.

The claims live in a new table `refresh_claims (account_id, holder, until)`, with `account_id` as the primary key. This is step 6 of the SQLite schema and step 4 of the PostgreSQL schema. The step only adds, so `oldest_compatible` stays 5 on SQLite and 2 on PostgreSQL.

`now` and `until` come from the gateway's `Clock`, in milliseconds, as they do for the table `sessions`.

### Talking to the issuer (US-003)

All requests are POST, go to the configured `issuer`, use the gateway's HTTP client, which follows no redirect, and end after a time limit: 10 seconds for a sign-in, 20 seconds for a refresh. A reply's body is read up to 1 MB.

| Step | Path | Body | Success |
|---|---|---|---|
| Start | `/api/accounts/deviceauth/usercode` | JSON `client_id` | 200 with `device_auth_id`, `user_code` (or `usercode`) and `interval`, a number or a string of digits, 5 when absent |
| Poll | `/api/accounts/deviceauth/token` | JSON `device_auth_id`, `user_code` | 200 with `authorization_code` and `code_verifier` |
| Exchange | `/oauth/token` | form: `grant_type=authorization_code`, `client_id`, `code`, `code_verifier`, `redirect_uri=<issuer>/deviceauth/callback` | 200 with `access_token` and `refresh_token` |
| Refresh | `/oauth/token` | form: `grant_type=refresh_token`, `client_id`, `refresh_token` | 200 with `access_token`, and `refresh_token` when it changed |

- Each path is appended to `issuer`, keeping any path it has, with exactly one `/` between, also in `redirect_uri` and in the address the operator opens.
- The operator opens `<issuer>/codex/device`.
- A poll that gets 403 or 404 is still pending. An error code `slow_down` is pending too, and adds 5 seconds to the interval. An error code is the string `error`, or `error.code` when `error` is an object.
- The access token is a JWT. Its payload is read, and its signature is not checked: it came from the issuer over the connection torii made. `account_id` is the claim `chatgpt_account_id` inside the claim `https://api.openai.com/auth`.
- `expires_at` is the claim `exp`, else `expires_in` seconds from now, else one hour from now, in that order.
- A refresh keeps the account id from the sign-in, and keeps the refresh token when the reply has none.
- A refresh ends in one of three ways: new tokens; **ended**, for a 401 with any error code but `invalid_client`, or none, or a 400 with the error code `invalid_grant`, `refresh_token_expired`, `refresh_token_reused` or `refresh_token_invalidated`; or **failed for now**, for everything else, a time limit and an unreadable success included.
- Any other reply to a start, a poll or an exchange ends the sign-in, with an error that names the step and the status.
- No error and no log line holds a token, a code, or text from a reply's body. A status may be logged.

### CLI Behavior (US-004)

`torii account login <provider> <name>` prints to stdout, then waits:

```
Open https://auth.openai.com/codex/device and enter the code ABCD-EFGH
The code is valid for 15 minutes. Go on only if you started this sign-in yourself.
```

- On success it prints `signed in as account <id>` to stderr and exits 0.
- On a refusal it prints `torii: <message>` to stderr and exits 1. Wrong usage exits 2, as for every command.
- The CLI asks the gateway again after each interval. An interval of 0 is taken as 1 second.
- Stopping the command ends the sign-in: nothing is stored.
- The code is shown to the operator only. The gateway never logs it.

### Admin API (US-004)

- `POST /logins` with `provider` and `name` starts a sign-in and replies with `id`, `url`, `user_code` and `interval_secs`.
- `POST /logins/{id}/poll` asks the issuer once. It replies with `state` of `pending` and the `interval_secs` to wait, or with `state` of `done` and the `account_id`.
- `POST /logins` checks what `add_account` checks before it asks the issuer: the provider is configured and `name` follows `check_name`. It also refuses, with 409, a name that an `api_key` account of the provider has.
- A sign-in under way lives in the gateway's memory, in a new field `chatgpt` of `AppState` that has a `Default`. It ends 15 minutes after its start, by `Clock`. A new one for the same provider and name replaces the earlier one. At most 16 are kept; the oldest goes first.
- `id` is 128 random bits in hex, so that an ended sign-in's id is never used again.
- Storing goes through the same path as `add_account`: `note_added` before the write, and for an account that existed also `note_replaced` before it and `clear` after it.

### What names the command (US-005)

- `account add` for a provider with `auth = "chatgpt"`, and `account replace` of a `chatgpt` account, are refused with a message that names `torii account login`.
- `AccountInfo` gains `kind`, for the web UI only: it is not sent to the CLI, as `enabled` is not. Where the accounts page says to run `torii account replace`, it says `torii account login <provider> <name>` for a `chatgpt` account, and so does its line on adding an account to a provider with `auth = "chatgpt"`.
- `torii master-key reset` prints `torii account login <provider> <name>` for a `chatgpt` account it has emptied. A control character in either name is replaced by `?`, as now.
- The long help of `torii master-key reset` and the hint in `src/reset.rs` name `torii account login` beside `torii account replace`.
- Enabling a `chatgpt` account without a secret is refused with a message that names `torii account login`. For an `api_key` account every text stays as it is.

### Forwarding (US-006)

For a provider with `auth = "chatgpt"`:

- Only a request whose path at the provider, after `base_url` and the caller's path are joined, begins with `/backend-api/codex/` is forwarded. Any other gets 403 before an account is touched or a body is read. The access token opens the whole ChatGPT account, and a gateway key must not.
- The caller's `chatgpt-account-id` is removed. The account's is set, as is `authorization: Bearer <access token>`, whichever header the caller's key came in. Both values are marked sensitive.
- Everything else is forwarded as for other providers, a body with `content-encoding: zstd` included.

An account whose kind does not fit its provider's `auth`, which a changed config can bring about, is skipped as if it had no secret. It is not disabled. Its listing has the state `disabled` and the reason ``the provider's `auth` does not fit this account``. In the order `info` judges an account, this comes after an account without a secret and before `unreadable`. This holds both ways: the sealed tokens of a `chatgpt` account are never sent as an API key.

### Refreshing (US-007, US-008, US-009)

Before a request uses a `chatgpt` account, its tokens are judged: with more than 5 minutes of life left they are used, otherwise they are refreshed first.

There is one refresh per account in an instance at a time, whatever asked for it: tokens near their end or a 401. A request that needs one while it runs joins it and gets its outcome; one whose secret is not the one the refresh started from judges the stored tokens again instead. A refresh goes through these steps:

1. It claims the account for 90 seconds, under a holder of 128 random bits made for this refresh.
2. With the claim, it reads the secret again. If that is no longer the sealed value the refresh started from, or the account is disabled, the refresh is over and the issuer is not asked.
3. Without the claim, because another instance has it, it reads the secret every 250 ms for at most 30 seconds. It is over once the secret has changed or the account is disabled, and it tries the claim at each read; once it gets it, it goes on from step 2. A wait that runs out **failed for now**.
4. It asks the issuer.
5. It stores new tokens with `refreshed` before any request uses them. A write that fails is tried again every second for at most 30 seconds, but not after `StoreError::MasterKeyChanged`. A write that is given up **failed for now**, and its tokens are dropped.
6. It releases the claim, however it ended.

A claim that the database refuses to make, and a read that fails inside a refresh, **failed for now** as well. `claim_refresh` is false also for a holder that already has the claim, and its `now` and `until` are `Clock` time in milliseconds.

When a refresh is over, however it ended, the request reads the account and its secret again and goes by what is stored:

| Stored now | The request |
|---|---|
| No secret, or the account is disabled | goes on to the next account |
| Another secret than the request had | judges the new tokens from the start, at most twice per account; after that the refresh counts as failed for now |
| The same secret | goes by the outcome, ended or failed for now (US-008, US-009) |

So a new sign-in always wins, also over a refresh that ended. Every secret that is read again passes the check `secret_is_for_elsewhere`, as the first one does, so that tokens for a new destination never go to the old one after a reload.

- A refresh runs in a task of its own, so a caller who leaves does not end it.
- What an instance remembers about refreshes lives in the field `chatgpt` of `AppState`, which US-004 adds.
- The life of tokens, the claim and the 30 seconds without a new try (US-008) go by `Clock`. The waits inside a refresh and the time limits of requests go by real time.
- The end of `torii serve` waits at most 5 seconds for a refresh that has asked the issuer, because a refresh token that was used and not replaced is lost. It waits beside `store.flush`, not before or after it, so a stop takes no longer than today and the launchd service's `ExitTimeOut` stays right. A second signal does not cut it short, as it does not cut the flush. Once that end has begun, no refresh asks the issuer any more.
- Until US-008, a request whose refresh ended or failed for now goes on to the next account, and nothing is recorded about the account.

### When a refresh does not succeed (US-008, US-009)

- **Ended**: the account is disabled with `disable_account_holding` and the reason ``the sign-in has ended; run `torii account login` ``. The refresh task does this before it releases the claim, so that no other instance sends the ended token again. If its secret has changed meanwhile it stays enabled. The request goes on as the table above says.
- **Failed for now**, a missing `client_id` included: tokens that have not expired are used as they are. With expired ones the account rests 30 seconds, as after a connection error, and the request goes on to the next account. When no account gave a reply, the caller gets the 502 of a provider that could not be reached.
- For 30 seconds after a refresh that failed for now, this instance tries no other refresh of that secret; a request that would need one goes on as if it had failed for now again. A new secret is not held back.
- US-008 may change `tests/chatgpt_refresh.rs`, which US-007 creates, where a test there pins what a request got before this section applied: the next account, or 503 without one, with nothing recorded about the account. Such a test then expects what this section says. No other expectation in that file changes.

### A 401 from the provider (US-009)

A 401 for a request on a `chatgpt` account may mean that its access token was revoked early. Then, once per request and account:

1. If the account has no secret or is disabled by now, it is skipped. If the stored secret is no longer the one that was used, the request is sent again with the stored tokens; when `secret_is_for_elsewhere` refuses them, the 401 stands.
2. Otherwise, if the tokens were obtained at least 10 minutes ago, they are refreshed, however long they still have. With new tokens stored, the request is sent again.
3. Otherwise the 401 stands, so that a caller cannot make torii refresh over and over.

- When a request is sent again, only what comes of that counts for or against the account. The first 401 does not.
- When a request that is sent again gets no reply, the account rests as after any connection error, and the 401 is still the latest reply there is.
- After a refresh that ended, or when the account has no secret any more, the request goes on to the next account. When none answers, the caller gets the 401.
- After a refresh that failed for now, the refused tokens are not sent again and the account does not rest for that failure. The 401 stands and is handled as any 401 is today.
- A body too large to keep is not sent again, and causes no refresh. A second 401 is handled as any 401 is today.

### Failure Handling (US-002, US-003, US-004, US-007, US-008)

| Failure | What happens |
|---|---|
| `client_id` is not set | A sign-in is refused, naming `chatgpt.client_id` (US-004) |
| The issuer cannot be reached during a sign-in | The command fails, nothing is stored (US-004) |
| The code runs out | The command fails, saying so (US-004) |
| The access token names no account | The sign-in fails, nothing is stored (US-003) |
| The issuer refuses a refresh for good | The account is disabled with a reason (US-008) |
| The issuer cannot be reached for a refresh | Tokens still valid are used; else the account rests (US-008) |
| The database fails while new tokens are stored | The write is tried again (US-007) |
| An instance dies while it has the claim | Another takes over when the claim ends (US-002) |

## Out of Scope

- Signing in through a browser with a callback on a local port.
- Forwarding WebSocket connections: torii serves the Codex backend over plain HTTP requests and streamed replies only.
- Signing in, or replacing a sign-in, through the web UI.
- Importing tokens from another tool's credential file.
- Shipping a client id: no code, test, example or document in this repository holds a real one.
- Converting between API formats, or making API key callers of other formats work with the Codex backend.
- Reading the quota that the Codex backend reports in its own headers or bodies; 429 and `retry-after` are read as for every provider.
- Revoking a sign-in at the issuer, and a command to delete an account.
- Refreshing tokens of an account that no request uses.
- Checking the signature of an access token.
- Letting a version of torii that is older than this feature start on a database that holds a `chatgpt` account; the README says what to do.
- Correcting clocks that differ between instances: a claim is judged by each instance's own clock.
- US-009 only: stopping a caller who can provoke a 401 from causing one refresh of an account every 10 minutes, or every 30 seconds while refreshes fail.
- US-007 only: keeping new tokens when the database fails for more than 30 seconds, or when the process is killed in between; the operator signs in again.

## Stories

1. **US-001: Settings for ChatGPT accounts** — no dependencies. The `[chatgpt]` table and `auth = "chatgpt"` are read, checked and reloaded. The README's config reference and `config.example.toml` describe them, and say that no client id is shipped and that OpenAI may restrict this sign-in to its own tools.
2. **US-002: Sign-ins and refresh claims in the store** — no dependencies. The new kind, the four store methods and the schema step, on both databases. The README's section on going back to an older version says that an older version does not start on a database that holds a `chatgpt` account, that one without such an account still works for it, and that the way back is the copy made before the upgrade.
3. **US-003: Issuer client** — depends on US-001. The four requests to the issuer and the tokens they bring.
4. **US-004: Signing in** — depends on US-001, US-002 and US-003. The command and the admin routes. The README's section on accounts describes a sign-in, and says to give torii a sign-in of its own.
5. **US-005: Commands and pages name the sign-in** — depends on US-004. What `add`, `replace`, `enable`, `master-key reset` and the accounts page say about these accounts. The README's section on a lost master key describes it.
6. **US-006: Forwarding with a sign-in** — depends on US-004. The path rule, the two headers and accounts that do not fit. The README describes how a tool is pointed at such a provider.
7. **US-007: Refreshing before the end** — depends on US-006. One refresh at a time per account, across instances too. The README's section on account switching describes it.
8. **US-008: Refreshes that fail** — depends on US-007. An ended sign-in and an issuer that cannot be reached. The README's section on account switching describes it.
9. **US-009: One retry after a 401** — depends on US-008. The README's section on account switching describes it.

### Context Files

**US-001**

- `src/config.rs` — how settings are parsed and refused without repeating a value
- `src/proxy/attempt.rs` — `credentialed`, which disables an account whose secret cannot be applied
- `src/live.rs` — `changes()`, which names every field
- `src/auth.rs` — `apply_credential`, which matches every `AuthStyle`
- `tests/reload.rs` — tests of a reload from end to end

**US-002**

- `src/store/accounts.rs` — the store's side of accounts
- `src/store/sqlite/accounts.rs` — their SQL on SQLite
- `src/store/postgres/accounts.rs` — their SQL on PostgreSQL
- `src/store/sqlite/schema.rs` — the rules for a new step
- `src/store/postgres/schema.rs` — the rules for a new step

**US-003**

- `src/config/chatgpt.rs` — created by US-001, the settings it uses
- `src/lib.rs` — `http_client`
- `src/proxy/attempt.rs` — how errors are logged without a URL
- `src/clock.rs` — how time is read
- `tests/common/upstream.rs` — `FakeUpstream`, which can stand in for the issuer

**US-004**

- `src/admin/accounts.rs` — `add_account` and `replace_secret`, whose order of steps a sign-in follows
- `src/admin/mod.rs` — the routes, the types and `finished`
- `src/cli/account.rs` — the account commands
- `src/chatgpt/issuer.rs` — created by US-003
- `src/store/accounts.rs` — `sign_in_account`, extended by US-002

**US-005**

- `src/ui/pages/accounts.rs` — where `torii account add` and `torii account replace` are suggested
- `src/cli/master_key.rs` — `report_done`, which prints a command per account
- `src/reset.rs` — the outcome it prints from
- `src/admin/accounts.rs` — `add_account`, `replace_secret` and `enable_account`
- `src/store/mod.rs` — the text of `StoreError::NoSecret`

**US-006**

- `src/proxy/mod.rs` — `handle`, which refuses requests before an account is touched
- `src/proxy/attempt.rs` — `credentialed` and `forwarded_headers`
- `src/auth.rs` — `apply_credential`
- `src/chatgpt/tokens.rs` — created by US-003
- `src/admin/accounts.rs` — `info`, which says what state an account is in

**US-007**

- `src/proxy/attempt.rs` — `credentialed`, where tokens are taken
- `src/chatgpt/issuer.rs` — created by US-003, the refresh request
- `src/store/accounts.rs` — the claims and `refreshed`, extended by US-002
- `src/lib.rs` — the end of `serve_with`
- `tests/two_instances.rs` — two gateways on one database

**US-008**

- `src/chatgpt/refresh.rs` — created by US-007
- `src/proxy/attempt.rs` — `run`, the loop over accounts
- `src/pool.rs` — `report`, rests and `Clock`
- `src/store/accounts.rs` — `disable_account_holding`
- `tests/chatgpt_refresh.rs` — created by US-007, the tests this story may change

**US-009**

- `src/chatgpt/refresh.rs` — created by US-007
- `src/proxy/attempt.rs` — `run`, and the list `rejected` it confirms
- `src/pool.rs` — `confirm_rejected`
- `src/proxy/body.rs` — which bodies can be sent again
- `tests/chatgpt_refused.rs` — created by US-008

### Creates

**US-001**

- `src/config/chatgpt.rs` — `ChatGptConfig` and its rules

**US-002**

- `src/store/refreshes.rs` — the store's side of the claims
- `src/store/sqlite/refreshes.rs` — their SQL on SQLite
- `src/store/postgres/refreshes.rs` — their SQL on PostgreSQL

**US-003**

- `src/chatgpt/mod.rs` — the module
- `src/chatgpt/tokens.rs` — the tokens, their JSON form and what is read from a JWT
- `src/chatgpt/issuer.rs` — the requests to the issuer
- `src/chatgpt/issuer/tests.rs` — their tests; `src/lib.rs` includes `tests/common/upstream.rs` for them, as it does `db.rs`

**US-004**

- `src/chatgpt/logins.rs` — the sign-ins under way
- `src/admin/logins.rs` — the two routes
- `src/cli/login.rs` — the command
- `tests/chatgpt_login.rs` — a sign-in from end to end

**US-005**

- `tests/chatgpt_named.rs` — what the commands and the accounts page say

**US-006**

- `tests/chatgpt_forwarding.rs` — requests on a sign-in

**US-007**

- `src/chatgpt/refresh.rs` — when and how tokens are refreshed
- `tests/chatgpt_refresh.rs` — refreshes from end to end

**US-008**

- `tests/chatgpt_refused.rs` — refreshes that fail

**US-009**

- `tests/chatgpt_unauthorized.rs` — a 401 and the retry

### Modifies

**US-002**

- `src/store/sqlite/schema/tests.rs` — `a_version_3_database_keeps_its_data_and_gains_the_later_steps` expects `user_version` 5, and the tests of a newer database stamp version 6 to stand for a later torii; 6 is now this version. New invariant: the first expects 6. Every test that stamps 6 stamps 7 and keeps the result it expects, with 7 in place of 6 in `NewerSchema` and in `user_version`: the compatible one still opens and the damaged one is still a database error. A mark of 6 for an incompatible database becomes 7; a mark of 5 stays.
- `tests/postgres.rs` — `a_newer_database_opens_while_marked_compatible` uses schema version 4 to stand for a later torii, and `the_schema_is_at_version_three_and_version_two_may_go_on_using_it` expects version 3. New invariant: in the first both marks become 5, and it expects `NewerSchema(5)`; the second expects version 4 with `oldest_compatible` still 2, and its name says four.

**US-004**

- `tests/common/gateway.rs` — builds an `AppState`, which no longer compiles once it has the field `chatgpt`. New invariant: the same literal with `chatgpt: Default::default()`.
- `src/ui/tests.rs` — builds an `AppState`. New invariant: the same literal with `chatgpt: Default::default()`.
- `src/admin/tests/leaving.rs` — builds an `AppState`. New invariant: the same literal with `chatgpt: Default::default()`.
- `src/admin/accounts/tests.rs` — builds an `AppState` three times. New invariant: the same literals with `chatgpt: Default::default()`.

### Seams

- US-001 to US-004: `chatgpt.client_id` and `chatgpt.issuer` in the config file decide what `torii account login` sends and where (US-004, criterion 1).
- US-002 and US-003 to US-004: a sign-in through the CLI stores an account whose sealed tokens open (US-004, criterion 2).
- US-004 to US-006: a request with a gateway key uses the account that a sign-in through the admin API stored (US-006, criterion 1).
- US-002 to US-007: two gateways on one database refresh once (US-007, criterion 5).

## Acceptance Criteria

### US-001: Settings for ChatGPT accounts

- [unit] `Config::parse` of an empty file gives a `chatgpt.client_id` of `None`.
- [unit] `Config::parse` of an empty file gives a `chatgpt.issuer` of `https://auth.openai.com/`.
- [unit] `Config::parse` reads `auth = "chatgpt"` as `AuthStyle::ChatGpt`, in a file without a `[chatgpt]` table.
- [unit] `Config::parse` refuses a `client_id` that is empty, has 129 characters or holds a space, each with an error that names `chatgpt.client_id` and does not repeat the value.
- [unit] `Config::parse` refuses `issuer = "http://issuer.example.test"`, with an error that names `chatgpt.issuer` and does not repeat the value.
- [unit] `Config::parse` accepts `issuer = "http://127.0.0.1:9000"`.
- [unit] `Config::parse` refuses an `issuer` with a user name, with a query and with a fragment, each with an error that names `chatgpt.issuer`.
- [unit] The error for an unknown `auth` value lists `chatgpt` among the allowed ones.
- [integration] A request to a provider with `auth = "chatgpt"` that has one `api_key` account gets 503; the provider receives no request and the account stays enabled.
- [integration] `torii reload` after only `chatgpt.client_id` changed prints exactly `settings: chatgpt` and a line end.
- [integration] After that reload, `Live::current()` returns the new `chatgpt.client_id`.

### US-002: Sign-ins and refresh claims in the store

- [unit] `Store::sign_in_account` for a new name returns an enabled account of `AccountKind::ChatGpt`, placed after the provider's existing accounts.
- [unit] `Store::sign_in_account` for the name of a disabled `chatgpt` account returns the same id and position, with the account enabled and no `disabled_reason`.
- [unit] `Store::sign_in_account` for the name of an `api_key` account fails with `StoreError::DuplicateAccount`, and `Store::account_secret` still returns the old secret.
- [unit] `Store::sign_in_account` with a `check` that is not the stored one fails with `StoreError::MasterKeyChanged`.
- [unit] `Store::refreshed` returns true when the stored secret is `old`, and `Store::account_secret` then returns `new`.
- [unit] `Store::refreshed` returns false when the stored secret is no longer `old`, and `Store::account_secret` still returns the stored one.
- [unit] `Store::refreshed` leaves a disabled account disabled.
- [unit] `Store::claim_refresh` returns false for a second holder while the first one's claim stands.
- [unit] `Store::claim_refresh` returns true for a second holder when `now` is at or after the first one's `until`.
- [unit] `Store::claim_refresh` returns true for a second holder after `Store::release_refresh` by the first.
- [unit] `Store::release_refresh` by a holder without the claim leaves the claim: `Store::claim_refresh` for a third holder returns false.
- [integration] Of 8 calls of `Store::claim_refresh` made at once by different holders for one account, exactly one returns true.
- [integration] A database of the schema version before this one keeps its accounts when `Store` opens it, and `Store::claim_refresh` works on it.
- [unit] After the schema step, `oldest_compatible` is 5 on SQLite and 2 on PostgreSQL.

### US-003: Issuer client

- [integration] Starting a sign-in sends `POST /api/accounts/deviceauth/usercode` to the issuer with a JSON body whose `client_id` is the configured one.
- [integration] A start reply with `interval` as the string `"7"` gives an interval of 7 seconds, and one with the number `7` gives the same.
- [integration] A poll that gets 403 and a poll that gets 404 are both pending.
- [integration] A poll that gets 400 with the error code `slow_down` is pending, with an interval 5 seconds longer.
- [integration] The exchange sends a form whose `redirect_uri` is `<issuer>/deviceauth/callback` and whose `code_verifier` is the one the poll brought.
- [unit] Tokens whose JWT has the claim `exp` expire then, also when the reply has an `expires_in`.
- [unit] Tokens whose JWT has no `exp` expire `expires_in` seconds from now, and one hour from now when the reply has none.
- [integration] An exchange whose access token has no `chatgpt_account_id` fails, with an error that does not contain the token.
- [integration] A refresh whose reply has no `refresh_token` returns tokens with the refresh token that was sent.
- [integration] A refresh that gets 401 with no error code, or with any error code but `invalid_client`, is ended, and so is one that gets 400 with the error code `refresh_token_reused`, given as the string `error` or as `error.code`.
- [integration] A refresh that gets 401 with the error code `invalid_client`, one that gets 400 with `invalid_request`, one that gets 503 and one that gets 200 with a body that is not JSON each failed for now.
- [integration] A refresh to an issuer that never answers failed for now within 25 seconds.
- [integration] A redirect from the issuer is not followed: the address it names receives no request.
- [unit] The JSON form of tokens, read back, gives the same access token, refresh token, account id, `expires_at` and `obtained_at`.

### US-004: Signing in

- [cli] `torii account login codex first`, with an issuer that is pending once and then grants, prints to stdout the line `Open <issuer>/codex/device and enter the code <user_code>`.
- [cli] After that command `torii account list` shows the account `first` as `active`, and the master key opens its secret to the tokens the issuer gave.
- [cli] That command exits 0 and its stderr ends with `signed in as account <id>`.
- [cli] `torii account login` for a disabled `chatgpt` account keeps its id and enables it.
- [cli] `torii account login` without a `chatgpt.client_id` in the config exits 1, its stderr names `chatgpt.client_id`, and the issuer receives no request.
- [cli] `torii account login` for a provider whose `auth` is not `chatgpt` exits 1, and its stderr says to use `torii account add`.
- [cli] `torii account login` with an issuer that cannot be reached exits 1, and `torii account list` shows no account.
- [integration] `POST /logins/{id}/poll` more than 15 minutes after the start, by `Clock`, is refused with a message that says the code has run out.
- [integration] `POST /logins/{id}/poll` for a sign-in that a newer one for the same provider and name has replaced gets 404.
- [integration] `POST /logins/{id}/poll` for the oldest of 17 sign-ins under way gets 404.
- [integration] `POST /logins` with a provider that is not configured gets 404, and with a `name` that breaks the rule of account names gets 400; the issuer receives no request.
- [integration] `POST /logins` with the name of an `api_key` account of that provider gets 409, and the issuer receives no request.
- [integration] `POST /logins/{id}/poll` that gets 500 from the issuer is refused with a message that names the status 500, and a later poll of that `id` gets 404.
- [integration] The log of a gateway that completed a sign-in holds neither the user code, the authorization code, the access token nor the refresh token.

### US-005: Commands and pages name the sign-in

- [integration] `POST /accounts` for a provider with `auth = "chatgpt"` gets 400 with a message that names `torii account login`.
- [integration] `PUT /accounts/{id}/secret` for a `chatgpt` account gets 400 with a message that names `torii account login`, and the stored secret is unchanged.
- [integration] The accounts page of the web UI, for a `chatgpt` account whose secret cannot be opened, says `torii account login <provider> <name>`.
- [integration] The accounts page says `torii account login <provider> <name>` for adding an account to a provider with `auth = "chatgpt"`, and `torii account add <provider> <name>` for one without.
- [cli] `torii master-key reset --discard-secrets` prints `torii account login <provider> <name>` for a `chatgpt` account it emptied, and `torii account replace <id>` with its comment for an `api_key` one.
- [cli] `torii account enable` for a `chatgpt` account without a secret exits 1 with a message that names `torii account login`.
- [cli] `torii account login` for a `chatgpt` account that a reset emptied keeps its id and enables it.

### US-006: Forwarding with a sign-in

- [integration] After a sign-in through `POST /logins`, `POST /p/codex/backend-api/codex/responses` with a gateway key reaches the provider with `authorization` of `Bearer <access token>`.
- [integration] That request reaches the provider with one `chatgpt-account-id`, the account's, also when the caller sent another value.
- [integration] A caller whose gateway key came in `x-api-key` reaches the provider with `authorization` set and without `x-api-key`.
- [integration] A body sent with `content-encoding: zstd` reaches the provider with the same bytes and that header.
- [integration] A streamed reply of `/backend-api/codex/responses` with a `response.completed` event is recorded in the ledger with its input and output tokens.
- [integration] `GET /p/codex/backend-api/conversations` gets 403, and the provider receives no request.
- [integration] `GET /p/codex/backend-api/codex` gets 403, and so does `GET /p/codex/backend-api/codexes/x`.
- [integration] With a `base_url` that ends in `/backend-api`, `POST /p/codex/codex/responses` is forwarded.
- [integration] A 429 from the provider on the first of two `chatgpt` accounts sends the request to the second, with the second one's `chatgpt-account-id`.
- [integration] After a reload changed a provider from `auth = "chatgpt"` to `bearer`, a request for `/backend-api/codex/responses` gets 503, and the provider receives no request.
- [integration] After a reload changed a provider from `auth = "bearer"` to `chatgpt`, a request for `/backend-api/codex/responses` gets 503, and `torii account list` shows the account as `disabled` with the reason ``the provider's `auth` does not fit this account``.
- [integration] An account that does not fit its provider's `auth` and whose secret cannot be opened is listed as `disabled`, not `unreadable`.
- [integration] After the reload back, the same account serves a request again.

### US-007: Refreshing before the end

- [integration] A request on tokens with 6 minutes left is forwarded with them, and the issuer receives no request.
- [integration] A request on tokens with 4 minutes left is forwarded with the refreshed access token.
- [integration] After a refresh the stored secret opens to the new access token and the new refresh token, and a gateway restarted on the same database uses them without another refresh.
- [integration] Of 10 requests sent at once on expired tokens, each reaches the provider with the refreshed access token, and the issuer receives one refresh.
- [integration] Two gateways on one PostgreSQL database that get a request each at once on expired tokens send one refresh between them, and both requests reach the provider with the refreshed access token.
- [integration] A gateway that finds the refresh claimed by a holder that never ends it refreshes once the claim has run out, by `Clock`.
- [integration] A caller who leaves while the issuer has not answered yet does not end the refresh: the stored secret then opens to the new tokens.
- [integration] A sign-in stored while a refresh is under way stays: the stored secret opens to the tokens of the sign-in, and the waiting request uses them.
- [integration] When the database refuses the first write of the new tokens and takes a later one within 30 seconds, the stored secret opens to the new tokens.
- [integration] A `torii serve` process with `finish_secs = 1`, whose only caller has left, gets SIGTERM while the issuer takes 3 seconds to answer a refresh, and has stored the new tokens when it exits.
- [integration] The same process with an issuer that never answers exits 0 within 9 seconds of SIGTERM.
- [integration] After a refresh that got 503 from the issuer, `Store::claim_refresh` for that account by another holder returns true.
- [integration] A refresh whose stored secret a master key reset has emptied meanwhile leaves it empty, and the request gets 503 when there is no other account.
- [integration] When `Store::refreshed` fails with `StoreError::MasterKeyChanged`, the issuer has received one refresh and the provider receives no request with the new access token.
- [integration] The log of a gateway that refreshed holds neither the old nor the new access token or refresh token.

### US-008: Refreshes that fail

- [integration] A refresh that ended disables the account, and `torii account list` shows a reason that names `torii account login`.
- [integration] After a refresh that ended, the same request is answered through the provider's next account.
- [integration] A refresh that ended while a new sign-in was stored leaves the account enabled, and the waiting request is answered with the tokens of the sign-in.
- [integration] A refresh that failed for now with 4 minutes left on the tokens forwards the request with the tokens there are.
- [integration] A refresh that failed for now on expired tokens rests the account as `transient`, and the request is answered through the next account.
- [integration] A refresh that failed for now on the only account, with expired tokens, gets the caller a 502, and the account stays enabled.
- [integration] Of two requests within 30 seconds after a refresh that failed for now, neither makes the issuer receive another refresh.
- [integration] A request more than 30 seconds, by `Clock`, after a refresh that failed for now makes the issuer receive another one.
- [integration] With no `chatgpt.client_id` in the config, a request on expired tokens gets 502, and the account stays enabled.

### US-009: One retry after a 401

- [integration] A 401 on tokens obtained 11 minutes ago makes one refresh, and the caller gets the reply to the request sent again with the new access token.
- [integration] Of 10 requests under way at once that all get 401 on tokens obtained 11 minutes ago, each is sent again with the refreshed access token, the issuer receives one refresh, and the account is `active`.
- [integration] A request that gets 401 on tokens with 4 minutes left that were obtained 11 minutes ago, while another request's refresh of them is under way, is sent again with the refreshed access token, and the issuer receives one refresh.
- [integration] After a reload changed the provider's `base_url` and a new sign-in was stored while a request was held, a 401 to that request stands, and the old address receives no request with the new access token.
- [integration] A 401 on tokens obtained 9 minutes ago makes no refresh, and the caller gets the 401.
- [integration] A 401 on tokens that another gateway has replaced since they were read is sent again with the stored tokens, without a refresh.
- [integration] After a 401 and a retry that got 200, `torii account list` shows the account as `active`, also when it is one of two.
- [integration] A 401 whose refresh ended disables the account, and with no other account the caller gets the 401.
- [integration] A 401 whose refresh failed for now gets the caller the 401; the issuer has received one refresh, the provider one request, and the account is `active`.
- [integration] A second 401 after a refresh is given to the caller, and the issuer has received one refresh.
- [integration] A 401 for a body over 32 MB is given to the caller, and the issuer receives no refresh.
