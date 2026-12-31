# SPEC: Stop a key on uncounted use

## Summary

A token or cost limit of a gateway key or a project counts only what torii can read. A request whose reply reports no usage, or whose model has no price, adds nothing, so a key can go on past its limit. This feature adds a setting for a key and for a project, `uncounted`, which is `allow` (as today) or `refuse`. With `refuse`, one request that cannot be counted toward a token or cost limit stops the key, or the project's keys, until the window of that limit ends or the operator lets them go on.

## Motivation

- A limit such as `day:cost=5` reads as a promise that no more than 5 USD is spent in a day. It is not kept for speech, images and other calls that report no usage, for a stream that ends early, or for a model without a price.
- torii warns of this when a limit is set and shows the number of such requests in `torii usage`, but nothing stops them.
- A limit that cannot be read is already a refusal. Use that cannot be counted should be able to be one too.

## Design

### Approach (US-001, US-002, US-003, US-004, US-005, US-006, US-007)

A request is not refused before its use is known: torii reads the model from the reply, never from the request, so it cannot tell in advance that a request will not be counted. The first such request goes through, as do those already in flight; the next one is refused. No state of its own says that a key is stopped. It follows from the ledger and the setting, as a reached limit does, so it holds after a restart and for every instance on the database.

The setting is kept as the time from which uncounted requests stop the key. No time is `allow`. Setting `refuse` stores the present time, so earlier requests do not matter, and setting it again lets a stopped key go on: the operator has seen it.

A request belongs to the time it arrived, as it does for limits. So one that was in flight when `refuse` was set again, or when a window began, does not stop the key when it ends uncounted. A project's requests are those of the keys that are in it now, as for its limits: a key that is moved takes its uncounted requests along. An instance on PostgreSQL sees the requests of another once they are stored. All of this is intended.

### The setting in the store (US-001, US-002, US-003, US-004, US-005)

One step is added at the end of `MIGRATIONS` in `src/store/sqlite/schema.rs` (step 8) and in `src/store/postgres/schema.rs` (step 6). It adds:

- to `gateway_keys` and to `projects` the column `uncounted_since`, a whole number (milliseconds since 1970) that may be null and is null by default;
- to `ledger` the column `billable`, which may be null and has no default, of the type `completed` has in that database. US-002 fills it. No index is added.

New functions on `Store`, in a new file `src/store/uncounted.rs`, with their SQL in `src/store/sqlite/uncounted.rs` and `src/store/postgres/uncounted.rs`:

- `set_key_uncounted(&self, id: i64, since: Option<SystemTime>) -> Result<bool, StoreError>`: false when there is no such key, or it is deleted.
- `set_project_uncounted(&self, name: &str, since: Option<SystemTime>) -> Result<i64, StoreError>`: the project's id, or `StoreError::NoSuchProject`.

`FoundKey` and `FoundProject` (`src/store/keys.rs`) and `ListedKey` and `ListedProject` (`src/store/listing.rs`) get a field `uncounted_since: Option<SystemTime>`. `GatewayKey` and `Project` stay as they are.

### Going back to an older version (US-001, US-007)

A version that does not know the setting would let a stopped key go on, so it may not use a database in which one is set. A database that never had one stays usable for it. So the schema step leaves `oldest_compatible` as it is, 5 on SQLite and 2 on PostgreSQL, and setting `refuse` raises it, in the same transaction, to the number of the new step, 8 and 6, if it is lower. The value is text and is compared as a number. Nothing is raised when no key or project was changed. It is never lowered again, also not by `allow`. The comments above `MIGRATIONS` in both files, which say that a step raises the mark, are extended by this case: a setting raises it when it is first used. An older instance that runs already does not notice: the README says to replace every instance first.

### Which requests are uncounted (US-002, US-003, US-007)

A ledger row is marked `billable` when all of this holds:

- its method was `POST`;
- the last segment of its path, without a trailing `/`, is not `count_tokens` or `input_tokens` and does not end in `:countTokens`: these count tokens and cost nothing;
- it was sent to at least one account;
- its status is from 200 to 299, or 499: the caller left before there was a reply, which the provider may bill all the same.

The wire format plays no part: speech and images are `opaque`, and are what this feature is for. A billable row is uncounted toward tokens when it has none of the four token counts, and uncounted toward cost when it has no cost. A stream that was cut before its usage came is uncounted.

### The mark on a row (US-002, US-003)

`LedgerRow` (`src/store/ledger.rs`) gets a field `billable: bool`, which `Recorder` (`src/proxy/record.rs`) sets when it writes the row, and which both inserts store. `RequestMeta` (`src/proxy/mod.rs`) carries whether the method and the path allow it, worked out by a new function `may_bill(method: &Method, rest: &str) -> bool` in `src/proxy/record.rs`.

### Counting them (US-003, US-004)

New: `Store::uncounted(&self, of: &[(Scope, SystemTime)]) -> Result<Vec<Uncounted>, StoreError>` in `src/store/uncounted.rs`, one result for each pair in its order, with `pub struct Uncounted { pub tokens: u64, pub cost: u64 }`, the numbers of such rows at or after that time. It follows `Store::totals`: rows that wait in the queue are counted, and none is counted twice. A row stored by an older version has no mark and is not uncounted. `Totals`, `Store::totals` and the column `unknown_usage` of the reports stay as they are.

### When requests are refused (US-004, US-005, US-007)

New in `src/limits.rs`:

```rust
/// A scope whose uncounted requests stop it, and its rules.
pub struct Watched<'a> { pub scope: Scope, pub rules: &'a [LimitRule], pub since: SystemTime }

/// For each of `watched`, the rule that stops it at `now`, if one does.
pub async fn stops(store: &Store, watched: &[Watched<'_>], now: SystemTime) -> Result<Vec<Option<LimitRule>>, StoreError>
```

A token rule stops its scope when there is a row uncounted toward tokens, and a cost rule when there is one uncounted toward cost, at or after both the start of the rule's window and `since`. A requests rule never does. When several rules stop a scope, it is the one whose window ends last; of those that end together, tokens come before cost, and then the shorter window. The database is not asked when `watched` holds no token or cost rule.

`over_limit` (`src/proxy/limit.rs`) first checks the limits as today, and answers a reached one as today. Only when none is reached does it ask `stops`, for the key and for its project, each only with its own setting and its own rules: a key set to `refuse` that has no token or cost rule of its own is not stopped by the rules of its project, nor the other way round. When both are stopped, the answer names the one whose window ends last, and the key when they end together. The answer has the kind `LimitExceeded`: status 429, and `retry-after` with the seconds until that window ends. The message is `gateway key stopped: a request could not be counted toward its limit day cost 5` or `project stopped: a request could not be counted toward its limit day cost 5`, with the rule as `LimitRule` prints it. Nothing is recorded for the refused request. A reached limit may so be answered with an earlier `retry-after` than a stop that holds too; this is accepted.

A ledger that cannot be read refuses the request, as it does for limits: 503 when the database is unavailable, 500 for another failure.

### The admin API and the command line (US-005, US-006, US-007)

- `PUT /keys/{id}/uncounted` and `PUT /projects/{name}/uncounted` take `{"uncounted": "refuse"}` or `{"uncounted": "allow"}` and answer `{"warnings": [...]}`, as the routes for limits do. Another value is 400, an unknown key or project 404. `refuse` stores the time of the gateway's clock.
- `KeyInfo` and `ProjectInfo` get the fields `uncounted`, which is `allow` or `refuse` and is `allow` when a gateway of an older version does not send it, `stopped_until`, a text or null, and `uncounted_since: Option<SystemTime>`, which is not sent (`#[serde(skip)]`). The functions `keys` and `projects`, which every page of the web UI calls, never read the ledger and leave `stopped_until` null. Only the handlers of `GET /keys` and `GET /projects` fill it.
- `stopped_until` is the end of the window, in RFC 3339, in which the key or project is stopped by its own setting. It says nothing of the other: a key whose project is stopped is not marked. It is given also for one that is disabled. It is null when the limits cannot be read.
- `torii key uncounted <id> <allow|refuse>` and `torii project uncounted <name> <allow|refuse>` print nothing on stdout, print warnings on stderr as `key limit` does, and exit with 0. A refusal by the gateway exits with 1, wrong arguments with 2.
- `KEY_USAGE` in `src/cli/mod.rs` names the new command as `torii key uncounted <id> allow|refuse`, in the style of the others, as wrong arguments of a key command print only that text.
- `torii key list` and `torii project list` get a last column `UNCOUNTED`: `allow`, `refuse`, or `stopped until <time>`, with the time as `stopped_until` has it.
- One line is logged for each change, `key uncounted set` with `key_id` or `project uncounted set` with `project_id`, and `refuse` and `by`. It runs in `finished`, as the other changes do.

The functions `set_key_uncounted` and `set_project_uncounted` go into a new file `src/admin/uncounted.rs`, with the one lookup of what is stopped, which the two handlers and the web UI use:

```rust
/// The end of the window, in RFC 3339, of each key and project that its own setting stops now.
pub(crate) async fn stopped(state: &AppState, keys: &[KeyInfo], projects: &[ProjectInfo]) -> Result<HashMap<Scope, String>, ApiError>
```

It asks `stops` once, for all that are set to `refuse`.

Setting `refuse` warns:

- `there is no token or cost limit here, so nothing will be refused`, when the key or project has none of its own;
- for each provider it can reach that has no prices configured, when it has a cost limit: `provider <id> has no prices configured, so a request to it stops requests here unless its reply says what was billed`. Which providers these are follows `warnings` in `src/admin/rules.rs`.

### The web UI (US-006)

The UI shows the setting and what is stopped; it does not change it. A new file `src/ui/pages/stopped.rs` holds what the pages share. The first page and a project's page call `stopped` of `src/admin/uncounted.rs`, beside their other reads and for at most `WAIT` (`src/ui/numbers.rs`). No other page calls it.

The state of a key on its project's page is the first of these that applies; 1 to 3 are as today:

1. `Disabled`
2. `Limits unreadable, requests fail`
3. its own limit is reached: the words of today
4. it is stopped and its project is disabled: `Stopped: a request could not be counted`
5. it is stopped: `Stopped, refused until <time>: a request could not be counted`, and below it the command `torii key uncounted <id> refuse`, which lets it go on
6. `Enabled`

The time is that of the key's own window, also when its project is stopped for longer.

At the top of a project's page the first of these that applies is shown; 1 and 2 are as today:

1. the project is disabled
2. a shared limit is reached
3. it is stopped: the notice `Requests are stopped.` followed by ` A request could not be counted toward a shared limit. This project's keys are refused until <time>.`, and the command `torii project uncounted <name> refuse`

A key or a project that is set to `refuse`, has a token or cost rule of its own and is not shown as stopped says `Uncounted requests stop it.` beside its limits.

On the first page, "Needs attention" lists each project that is enabled and stopped, and each key that is stopped, enabled and in an enabled project, with a link to the project's page and the words `Stopped, refused until <time>: a request could not be counted`. One whose limits cannot be read, or whose own limit is reached, is listed for that only.

When the lookup fails or takes too long, either page is shown without what is stopped, and says `Usage could not be read, so stopped keys are not shown.`

### Failure Handling

Applies to: US-004, US-005, US-006.

- The ledger cannot be read while a request is checked: the request is not forwarded. It is answered 503 when the database is unavailable, and 500 for another failure.
- The ledger cannot be read for `GET /keys` or `GET /projects` while something that has a token or cost limit is set to `refuse`: the listing fails with the status the admin API gives that failure. It never shows a stopped key as working.
- The ledger cannot be read in time for a page: the page is shown with status 200, and says so.

## Out of Scope

- Refusing a request before it is sent because its model has no price is not done: torii does not read the model of a request.
- Counting an uncounted request with an assumed amount is not done.
- The web UI has no control that changes the setting.
- `torii key create` and `torii project create` get no option for the setting; it is set afterwards.
- A request that no account answered, with 502 or 503, is not treated as uncounted, also when the provider may have worked on it. The same holds for a first account that did not answer in time before another one did.
- A caller that leaves while its request is still being sent, and a reply with status 200 that holds only an error, may be treated as uncounted, although the provider may not bill them.
- Other requests by POST that cost nothing and report no usage, such as moderation or a file upload, are treated as uncounted; a list of paths in the config is not added.
- Requests already in flight when a key is stopped are not ended.
- Changing the parsing of usage is not part of this feature.
- Bumping the version of torii or publishing a release is not part of this feature.

## Stories

### US-001: Keep the setting in the store

No dependencies.

The schema step, the two functions that change the setting, and the setting where a key or project is read, on SQLite and on PostgreSQL.

### US-002: Mark the requests that may be billed

Depends on US-001.

The mark on a ledger row, from the request to the database.

### US-003: Count uncounted requests

Depends on US-002.

`Store::uncounted`, on SQLite and on PostgreSQL.

### US-004: Refuse the requests of a stopped key

Depends on US-001, US-003.

`stops`, and its use in `over_limit`. The ACs that a request is answered 200 without the setting, that a key without a rule of its own is not stopped by its project's, that a reached limit keeps its message, and that a request is refused when the table `ledger` is gone, guard what holds already.

### US-005: Set and list it from the command line

Depends on US-004.

The admin routes, the warnings, the two commands and the listings.

### US-006: Show it in the web UI

Depends on US-005.

What is stopped, on the first page and on a project's page. The ACs about a reached limit, about keys that the first page does not list or lists once, and about the accounts page guard what holds already.

### US-007: Describe it

Depends on US-004, US-005, US-006.

**No-test:** documentation only; no code reads these files.

### Context Files

**US-001**

- `src/store/keys.rs` — `FoundKey`, `FoundProject`, and `set_key_limits`, the function to follow
- `src/store/listing.rs` — `ListedKey` and `ListedProject`
- `src/store/sqlite/keys.rs` — the SQL that reads a key with its project; `src/store/postgres/keys.rs` has the other
- `src/store/sqlite/schema.rs` — the steps and `OLDEST_COMPATIBLE`
- `src/store/postgres/schema.rs` — the steps, and the rules for adding one

**US-002**

- `src/proxy/record.rs` — `Recorder`, and when its row is written
- `src/proxy/mod.rs` — `RequestMeta` and `relay`
- `src/store/ledger.rs` — `LedgerRow`
- `src/store/sqlite/ledger.rs` — the insert; `src/store/postgres/ledger.rs` has the other
- `tests/ledger.rs` — tests of rows from end to end

**US-003**

- `src/store/ledger.rs` — `Counted` and `Store::totals`, the function to follow
- `src/store/queue.rs` — `waiting_for`
- `src/store/sqlite/ledger.rs` — `totals`
- `src/store/postgres/ledger.rs` — `totals`
- `src/store/uncounted.rs` — created by US-001, extended here

**US-004**

- `src/limits.rs` — `check`, `window_start` and `window_end`
- `src/proxy/limit.rs` — `over_limit`
- `src/store/uncounted.rs` — created by US-001, extended by US-003
- `src/proxy/mod.rs` — `handle`, which calls `over_limit`
- `tests/limits.rs` — tests of limits from end to end

**US-005**

- `src/admin/keys.rs` — `set_key_limits`, the function to follow, and `keys`; `src/admin/projects.rs` has the same for projects
- `src/admin/mod.rs` — `KeyInfo`, `finished` and the routes
- `src/admin/rules.rs` — `warnings`; `src/limits.rs` has `stops`, made by US-004
- `src/cli/key.rs` — `KeyCommand` and `list`; `src/cli/project.rs` has the others
- `src/cli/mod.rs` — `KEY_USAGE` and `parse`

**US-006**

- `src/ui/pages/project.rs` — `intro`, `key_state` and `own`; `src/ui/pages/figures.rs` has `time` and `stamp`, and `src/ui/pages/layout.rs` has `View`
- `src/ui/pages/attention.rs` — `of_limits`
- `src/ui/pages/projects.rs` — the first page, and what it reads side by side
- `src/admin/uncounted.rs` — created by US-005: what is stopped
- `tests/ui_pages/browser.rs` — the helpers of the tests of pages; `tests/ui_pages/attention.rs` uses them for the first page

**US-007**

- `README.md` — "Limits", "Going back to an older version", "Adding accounts and keys" and "Refused requests"
- `CHANGELOG.md` — the section "Unreleased"

### Creates

**US-001**

- `src/store/uncounted.rs` — the functions of the setting
- `src/store/sqlite/uncounted.rs` — their SQL on SQLite
- `src/store/postgres/uncounted.rs` — their SQL on PostgreSQL
- `src/store/uncounted/tests.rs` — their tests

**US-002**

- `src/proxy/record/tests.rs` — tests of `may_bill`

**US-004**

- `tests/uncounted.rs` — tests of stopped keys from end to end

**US-005**

- `src/admin/uncounted.rs` — the change, its warnings, and what is stopped
- `tests/admin_cli/uncounted.rs` — tests of the commands from end to end

**US-006**

- `src/ui/pages/stopped.rs` — what the pages share
- `tests/ui_pages/stopped.rs` — tests of the pages

### Modifies

**US-001**

- `src/store/sqlite/schema/tests.rs` — the tests pin the number of steps. `a_version_3_database_keeps_its_data_and_gains_the_later_steps` and `a_version_5_database_keeps_its_accounts_and_takes_claims` expect `user_version` 7; it becomes 8. The tests of a newer database stamp and expect version 8, which is no longer newer than this build; they stamp and expect 9, also in `NewerSchema(8)` and in the mark `8`. The mark `5` stays in every test.
- `tests/postgres.rs` — the tests pin the number of steps. `the_schema_is_at_version_five_and_version_two_may_go_on_using_it` expects `schema_version` 5; it becomes 6, with the test's name, and `oldest_compatible` stays 2. `a_newer_database_opens_while_marked_compatible` marks and expects 6 three times; it uses 7. `a_database_before_the_claims_keeps_its_accounts_and_takes_claims` sets the version back by hand, so the new step runs again on tables that have its columns; it also drops `uncounted_since` of `gateway_keys` and `projects` and `billable` of `ledger` before it sets the version.
- `src/store/accounts/tests/delete.rs` — `a_database_of_the_previous_version_lists_its_enabled_account` sets the version back by hand to the one before accounts could be deleted, so the new step runs again too; it also drops `uncounted_since` of `gateway_keys` and `projects` and `billable` of `ledger`, on both databases.

**US-002**

- `src/store/ledger/tests.rs` — builds a `LedgerRow` with every field named; the new field `billable` is added, `false`. No expectation changes.
- `src/store/queue/tests.rs` — the same: `billable: false` is added to the row it builds.
- `src/store/reports/tests.rs` — the same, in each place that names every field.
- `src/store/keys/tests/projects.rs` — the same: `billable: false` is added to the row it builds.
- `src/store/postgres/tests.rs` — the same: `billable: false` is added to the row it builds.
- `src/limits/tests.rs` — the same: `billable: false` is added to `ledger_row`.
- `src/ui/tests.rs` — the same: `billable: false` is added to `row`.
- `tests/postgres.rs` — the same: `billable: false` is added to `row`.
- `tests/ui_pages/browser.rs` — the same: `billable: false` is added to `Browser::row`.

**US-005**

- `tests/admin_cli.rs` — it names each file of its directory as a module; the new one, `uncounted`, is added. The test `key_list_prints_limits_as_key_limit_takes_them` takes the cells of a row of `torii key list` from the limits up to the last one, which was the project; it takes them up to the last two, as `UNCOUNTED` is the last now.
- `tests/admin_cli/keys.rs` — the header and a row of `torii key list` and the JSON of the admin API's key listing are compared as a whole. The header gains `UNCOUNTED` and the row `allow` at the end; the JSON gains `"uncounted": "allow"` and `"stopped_until": null`.
- `tests/admin_cli/projects.rs` — the header and rows of `torii project list` and `torii key list` are compared as a whole. The headers gain `UNCOUNTED` and every such row `allow` at the end.
- `tests/admin_cli/api.rs` — the JSON of a project in the admin API's listing is compared as a whole; it gains `"uncounted": "allow"` and `"stopped_until": null`.

**US-006**

- `tests/ui_pages.rs` — it names each file of its directory as a module; the new one, `stopped`, is added.

### Seams

- US-004 calls `Store::uncounted` of US-003 and reads `uncounted_since` of US-001: its ACs enter through a request to `/p/{provider}/...`.
- US-005 calls `set_key_uncounted` and `set_project_uncounted` of US-001 and `stops` of US-004: its ACs enter through the command line and the admin socket.
- US-006 calls `stopped` of US-005: its ACs enter through the pages.

## Acceptance Criteria

### US-001

- [unit] `Store::find_key` returns `uncounted_since` `None` for a new key.
- [unit] After `Store::set_key_uncounted(id, Some(t))`, `Store::find_key` returns `uncounted_since` `Some(t)` for that key, for a `t` of whole milliseconds.
- [unit] After `Store::set_key_uncounted(id, None)` on a key that had a time, `Store::find_key` returns `uncounted_since` `None`.
- [unit] `Store::set_key_uncounted` returns `Ok(false)` for a deleted key.
- [unit] After `Store::set_project_uncounted("app", Some(t))`, `Store::find_key` of a key in `app` returns `project.uncounted_since` `Some(t)`.
- [unit] `Store::set_project_uncounted` returns `StoreError::NoSuchProject` for an unknown name.
- [unit] `Store::key_listing` holds the `uncounted_since` of each key.
- [unit] `Store::project_listing` holds the `uncounted_since` of each project.
- [unit] After `Store::replace_key(id)`, the new key has the `uncounted_since` the old one had.
- [unit] After `Store::set_key_uncounted(id, Some(t))`, `oldest_compatible` in `meta` is the number of the new step (8 on SQLite, 6 on PostgreSQL).
- [unit] After `Store::set_project_uncounted(name, Some(t))`, `oldest_compatible` in `meta` is the number of the new step (8 on SQLite, 6 on PostgreSQL).
- [unit] When `oldest_compatible` in `meta` is `10`, `Store::set_key_uncounted(id, Some(t))` leaves it at `10`.
- [unit] In a new database, `Store::set_key_uncounted(id, None)` leaves `oldest_compatible` in `meta` as it was.
- [unit] `Store::set_key_uncounted(id, Some(t))` for a deleted key leaves `oldest_compatible` in `meta` as it was.
- [unit] After a time was set and then taken away, `oldest_compatible` in `meta` is still the number of the new step (8 on SQLite, 6 on PostgreSQL).

### US-002

- [unit] `may_bill` returns true for `POST` of `v1/messages`.
- [unit] `may_bill` returns false for `GET` of `v1/models`.
- [unit] `may_bill` returns false for `POST` of `v1/messages/count_tokens/`.
- [unit] `may_bill` returns false for `POST` of `v1/responses/input_tokens`.
- [unit] `may_bill` returns false for `POST` of `v1beta/models/x:countTokens`.
- [integration] A `POST` to `v1/audio/speech` that is answered 200 leaves a ledger row with `billable` true.
- [integration] A `POST` to `v1/messages` that the provider answers 400 leaves a ledger row with `billable` false.
- [integration] A `POST` whose caller leaves after the provider received it and before it replied leaves a ledger row with `billable` true.
- [integration] A `POST` that is answered 502 because the provider cannot be reached leaves a ledger row with `billable` false.

### US-003

- [unit] For a billable row without token counts and without a cost, `Store::uncounted` returns `tokens` 1 and `cost` 1.
- [unit] For a billable row with token counts and without a cost, `Store::uncounted` returns `tokens` 0 and `cost` 1.
- [unit] For a billable row with a cost and without token counts, `Store::uncounted` returns `tokens` 1 and `cost` 0.
- [unit] For a row that is not billable, `Store::uncounted` returns `tokens` 0 and `cost` 0.
- [unit] `Store::uncounted` counts no row from before the time given with its scope.
- [unit] `Store::uncounted` counts a row whose time is the time given with its scope.
- [unit] `Store::uncounted` counts a row that still waits in the queue.
- [unit] `Store::uncounted` counts a row once after `Store::flush` has stored it.
- [unit] `Store::uncounted` for `Scope::Project` counts the rows of every key in the project.
- [unit] `Store::uncounted` for two pairs returns the result of the first pair first.
- [unit] `Store::uncounted` counts no row whose `billable` is null in the database.

### US-004

- [integration] A key with the rule `day:tokens=1000` and `uncounted_since` set gets 429 for the request after a `POST` to `v1/audio/speech` that was answered 200.
- [integration] That refusal has the message `gateway key stopped: a request could not be counted toward its limit day tokens 1000`.
- [integration] That refusal has a `retry-after` of the seconds until the next midnight UTC.
- [integration] A key with the rule `day:cost=5` and `uncounted_since` set gets 429 after a reply with token counts whose model has no price.
- [integration] A key with the rule `day:tokens=1000` and no `uncounted_since` gets 200 after a reply without usage.
- [integration] A key with `uncounted_since` set and no rule of its own gets 200 after a reply without usage, in a project with the rule `day:tokens=1000` and no `uncounted_since`.
- [integration] After a key of a project that has `uncounted_since` and the rule `day:cost=5` made an uncounted request, another key of the project gets the message `project stopped: a request could not be counted toward its limit day cost 5`.
- [integration] A stopped key gets 200 once the window of the rule has ended.
- [integration] A stopped key gets 200 after `Store::set_key_uncounted` with a time after its uncounted request.
- [integration] A key with the rules `day:requests=1` and `day:tokens=1000` that is stopped too gets the message `gateway key limit reached: day requests 1`.
- [unit] For a scope that both `day:tokens=1000` and `month:tokens=9000` stop, `stops` returns `month:tokens=9000`.
- [unit] For a scope that both `day:cost=5` and `day:tokens=1000` stop, `stops` returns `day:tokens=1000`.
- [integration] The refusal of a stopped key leaves no row in the ledger.
- [integration] A key that its own `day:tokens=1000` stops, in a project that `month:tokens=9000` stops, gets the message `project stopped: a request could not be counted toward its limit month tokens 9000`.
- [integration] When the table `ledger` is gone, a request with a key that has `uncounted_since` and a token rule does not reach the provider.

### US-005

- [cli] After `torii key uncounted 1 refuse`, `torii key list` shows `refuse` in the column `UNCOUNTED` for key 1.
- [cli] `torii key list` shows `stopped until 2027-01-16T00:00:00Z` for a key that a day rule stops on 2027-01-15.
- [cli] `torii project list` shows `stopped until 2027-01-16T00:00:00Z` for a project that a day rule stops on 2027-01-15.
- [cli] After `torii key uncounted 1 allow` on a stopped key, a request with that key is answered 200.
- [cli] After the gateway's clock has moved on and `torii key uncounted 1 refuse` was run on a stopped key, a request with that key is answered 200.
- [cli] After `torii project uncounted app refuse`, `torii project list` shows `refuse` in the column `UNCOUNTED` for `app`.
- [cli] `torii key uncounted 99 refuse` prints `no such key`, and `torii project uncounted nobody refuse` prints `no such project`, on stderr.
- [cli] `torii key uncounted 1 maybe` prints a usage text that names `torii key uncounted <id> allow|refuse`.
- [cli] `torii key uncounted 1 refuse` prints `there is no token or cost limit here, so nothing will be refused` on stderr for a key without limits.
- [cli] `torii key uncounted 1 refuse` prints the warning that names provider `other` for a key with a cost limit when `other` has no prices.
- [unit] `KeyInfo` read from JSON without the field `uncounted` has `uncounted` `allow`.
- [integration] `GET /keys` gives a stopped key whose stored limits cannot be read a null `stopped_until`.
- [integration] `GET /keys` gives a key whose project is stopped, and that is not stopped itself, a null `stopped_until`.
- [integration] `PUT /keys/1/uncounted` with `{"uncounted": "refuse"}` writes the log line `key uncounted set`, and the same for a project `project uncounted set`, each with `refuse=true`.
- [integration] When the table `ledger` is gone, `GET /keys` is answered 500 while a key with a token limit is set to `refuse`.

### US-006

- [integration] The page of a project shows `Stopped, refused until 2027-01-16 00:00 UTC: a request could not be counted` as the state of a key that a day rule stops on 2027-01-15.
- [integration] The page of a project shows `torii key uncounted 1 refuse` for the stopped key 1.
- [integration] The page of a disabled project shows `Stopped: a request could not be counted` as the state of a stopped key.
- [integration] The page of a stopped project shows the notice `Requests are stopped.`
- [integration] The page of a stopped project shows `torii project uncounted app refuse` for the project `app`.
- [integration] The page of a project shows `Uncounted requests stop it.` for a key with a token limit that is set to `refuse` and not stopped.
- [integration] The page of a project shows `Limit reached, refused until` as the state of a key that is stopped and whose own limit is reached.
- [integration] The first page lists a stopped key under "Needs attention" with a link to the page of its project.
- [integration] The first page lists a stopped project under "Needs attention".
- [integration] The first page does not list a stopped key that is disabled.
- [integration] The first page does not list a stopped key of a disabled project.
- [integration] The first page lists a key that is stopped and whose own limit is reached once.
- [integration] When the table `ledger` is gone and a key with a token limit is set to `refuse`, the first page shows `Usage could not be read, so stopped keys are not shown.`
- [integration] When the table `ledger` is gone and a key with a token limit is set to `refuse`, the page of its project shows `Usage could not be read, so stopped keys are not shown.`
- [integration] When the table `ledger` is gone and a key with a token limit is set to `refuse`, the accounts page is answered 200.

### US-007

- [review] `README.md`, section "Limits", describes `torii key uncounted` and `torii project uncounted` with `allow` as the default.
- [review] `README.md`, section "Limits", says which requests are uncounted, and that listing models and counting tokens never are.
- [review] `README.md`, section "Limits", says that a stream the caller cuts before its usage came, and an OpenAI chat stream that was not asked for usage, stop the key.
- [review] `README.md`, section "Limits", says that the first uncounted request, and those in flight, still go through.
- [review] `README.md`, section "Limits", says that a stopped key goes on when the window ends or when `refuse` is set again.
- [review] `README.md`, section "Limits", advises a requests limit in place of `refuse` for a key used for calls that never report usage, such as speech.
- [review] `README.md`, section "Refused requests", lists a stopped key with 429.
- [review] `README.md`, section "Going back to an older version", says that a version from before this one does not start on a database in which `refuse` was ever set, and that every instance is to be replaced before it is set.
- [review] `README.md`, section "Adding accounts and keys", shows `torii key uncounted` in its list of commands.
- [review] `CHANGELOG.md`, section "Unreleased", names the setting for keys and projects.
