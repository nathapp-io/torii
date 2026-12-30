# SPEC: Delete an account

## Summary

Let the operator delete a provider account for good, with `torii account delete <id>` and in the web UI, as keys and projects can be deleted already. The account's secret is erased, its name can be used again, and its usage stays in the reports. The feature also replaces the unmaintained `humantime` crate, which torii uses for one thing, writing a time as text, with a function of its own.

## Motivation

- An account can only be disabled today. A provider key that is no longer used stays in the database, sealed, and its name cannot be given to another account.
- A key and a project can be deleted, so the missing command is a surprise. The README has to say that there is none.
- `cargo audit` reports `humantime` as unmaintained (RUSTSEC-2026-0542). torii calls one of its functions, in two places.

## Design

### Approach (US-001, US-002, US-003)

A deleted account keeps its row, as a deleted key does. The row is marked, its secret is emptied, and its name gets a suffix that no name can be given (`#` and the id), so that the old name is free. The row is not removed, for two reasons: the ledger names accounts by id, so reports need the name; and a request that has already listed the account may still ask for its secret, and must then skip the account, not fail.

An id is never used again: both databases number accounts with a counter that only goes up.

### Integration: the store (US-001)

The tests go into `src/store/accounts/tests/delete.rs`, a module of `src/store/accounts/tests.rs` as `sign_in.rs` is.

New: `Store::delete_account(&self, id: i64) -> Result<(), StoreError>` in `src/store/accounts.rs`, with an implementation in `src/store/sqlite/accounts.rs` and one in `src/store/postgres/accounts.rs`. It follows `Store::delete_key` in `src/store/keys.rs`. It returns `StoreError::NoSuchAccount` for an id that names no account or a deleted one.

In one transaction it sets the row's `deleted` to true, `enabled` to false, `secret` to an empty value, `disabled_reason` to `deleted by operator` and `name` to the name followed by `#` and the id, and it deletes the account's row in `refresh_claims`, if there is one. It writes the account first and the claim after it, the lock order that `fence_refresh` in `src/store/postgres/refreshes.rs` names, so that a deletion and a refresh cannot deadlock.

Whether an account is deleted is part of the condition of each statement that changes it, not a question asked before: a new secret or an enable that runs at the same time as the deletion must not bring the account back.

These functions change what they do for a deleted account. Their signatures stay as they are:

- `Store::list_accounts`: leaves it out.
- `Store::replace_account_secret`: `StoreError::NoSuchAccount`, whatever the kind of the account was.
- `Store::set_account_enabled`: `Ok(false)`, both to enable and to disable.
- `Store::set_account_order`: the names to give are those of the accounts that are not deleted.

These stay as they are, on purpose:

- `Store::account_secret` still answers for a deleted account, with the empty value. A request that listed the account just before the deletion then skips it in `credentialed` (`src/proxy/attempt.rs`), which takes an empty secret as no secret.
- `Store::account_state` still answers for it: not enabled, with an empty secret.
- `Store::sign_in_account` finds no account of the old name, so it adds a new one. This also holds, on purpose, for a sign-in that was started before the deletion and is approved after it.

### The schema step (US-001, US-006)

One step is added at the end of `MIGRATIONS` in `src/store/sqlite/schema.rs` (step 7) and in `src/store/postgres/schema.rs` (step 5): the table `accounts` gets a column `deleted`, not null, false by default, of the type `gateway_keys.deleted` has in that database.

`oldest_compatible` stays 5 on SQLite and 2 on PostgreSQL. A version that does not know the column shows a deleted account as a disabled one without a secret, under its stored name such as `one#1`. It sends no request to it and refuses to enable it. So the operator can go back to such a version, and an older instance may run beside this one during a replacement.

There is one exception, which is accepted and which the README names: on such a version `torii account replace <id>` gives the account a secret, and that version then uses it. Such a version also lists the account after a reset of the master key, and `torii account order` there must name it. This version goes on treating the account as deleted. The comment of the step says why the mark is not raised, and names the exception.

### Reports and the master key (US-002)

- The report by account names a deleted one by its provider, `/`, its stored name and ` (deleted)`: `prov/one#1 (deleted)`. This is the form the report by key has. An account added later under the old name has a row of its own.
- The question whether the database has accounts, `HAS_ACCOUNTS` in `src/store/master.rs` and the `NOT EXISTS` in `replace_master_check` of both databases, does not count deleted ones. A database whose accounts are all deleted holds no secret, so it is treated as one without accounts.
- The reset of the master key, `reset_master_key` of both databases, neither lists nor changes a deleted account.
- A refresh of ChatGPT tokens that is under way when the account is deleted stores nothing. This follows from `refreshed`, `fence_refresh`, `mark_refresh_ended` and `disable_account_holding`, which act only while the stored secret is the one the refresh started from. They need no change; the AC about `Store::refreshed` guards what holds once US-001 is done.

### CLI Behavior (US-003)

`torii account delete <id>` asks nothing first, as `torii key delete` does not.

- Exit 0: the account is deleted. Nothing is printed on stdout or stderr.
- Exit 1: the gateway refused, for example for an unknown id. stderr holds the gateway's message, `no such account`.
- Exit 2: wrong arguments. What was typed is not repeated, as it may be a secret: `parse` in `src/cli/mod.rs` prints the line `torii: usage: torii account delete <id>` on stderr in place of the parser's message, as it prints a line of its own for `account replace`. Today `parse` does this for `account add`, `account replace` and the key commands only. `--help` still gives the help.

Its line in the help is `Delete an account for good`.

### Integration: the admin API (US-003, US-004)

New route: `DELETE /accounts/{id}` in `build_admin_app` (`src/admin/mod.rs`). It answers 200 with `{}`, or 404 with `no such account`, also for an id that is not a number. New function: `delete_account(state: &AppState, id: i64, by: &'static str) -> Result<(), ApiError>` in `src/admin/accounts.rs`, exported from `src/admin/mod.rs` beside `disable_account`. It follows `delete_key` in `src/admin/keys.rs`: it runs in `finished`, and it logs `account deleted` with `account_id` and `by`.

The provider of the account need not be in the config any more. The last account of a provider can be deleted. An enabled account can be deleted without being disabled first.

A request that was already sent to the provider goes on to its end. One that was not sent yet may go to the next account.

### Web UI (US-004)

New route: `/s/{path}/accounts/{id}/delete` in `src/ui/pages/forms.rs`. GET asks, POST deletes, as for `/s/{path}/keys/{id}/delete`. The functions `ask_delete` and `delete` go into `src/ui/pages/forms/accounts.rs`, beside `ask_disable` and `disable`.

The accounts page has a link `Delete` for every account, in every state, after the other actions. The question:

- Title: `Delete the account <name>?`
- Lines: `It is an account of the provider <provider>.`, `This cannot be undone. Its usage stays in the reports.` and `Its key or sign-in stays valid at the provider until you revoke it there.`
- Button: `Delete the account`. Cancel leads back to the accounts page.

After the deletion the accounts page opens with the notice `The account <name> is deleted.`

### Writing a time (US-005)

New module `src/calendar.rs` with `pub(crate) fn rfc3339(time: SystemTime) -> String`: UTC, to the second, in the form `2026-12-30T10:00:05Z`. A part of a second is dropped. A time before 1970 is written as `1970-01-01T00:00:00Z`, as `days_since_epoch` in `src/limits.rs` already counts it.

`rfc3339` in `src/admin/accounts.rs` and `stamp` in `src/ui/pages/figures.rs` use it in place of `humantime::format_rfc3339_seconds`. The date is worked out in one place: the calculation in `day_of_month` (`src/limits.rs`) moves to the new module, gives the year and the month too, and `src/limits.rs` uses it from there. `humantime` leaves `Cargo.toml` and `Cargo.lock`. No crate is added.

### Failure Handling

Applies to: US-001, US-003, US-004.

- An unknown id, or an account that is already deleted: `no such account`, and nothing changes.
- Two deletions of one account at the same time: one succeeds, the other gets `no such account`.
- The operator's connection ends during the deletion: the deletion is finished and logged.

## Out of Scope

- Restoring a deleted account is not possible; the operator adds a new one.
- Deleting usage rows from the ledger is not part of this feature.
- Revoking the key or the ChatGPT sign-in at the provider is not done; torii only forgets it.
- Overwriting old copies of the secret in free database pages, the write-ahead log or backups is not done, as it is not done by `torii account replace`; what remains there is sealed with the master key.
- No confirmation prompt and no `--yes` option is added to `torii account delete`.
- Deleting an account by provider and name instead of by id is not added.
- Bumping the version of torii or publishing a release is not part of this feature.
- US-005 only: times after the year 9999 are not considered.
- US-002 only: a gateway that started without a check value, because its key opened none of the stored secrets, still has none after those accounts are deleted, and may need a restart before it takes more than one new account; this is not changed.
- Session rows and rests of a deleted account are not cleaned up; they expire by themselves and no listing shows them.

## Stories

### US-001: Delete an account in the store

No dependencies.

The schema step, `Store::delete_account`, and what the other account functions do for a deleted account, on SQLite and on PostgreSQL. The AC about a database of the previous schema version guards what holds already.

**Verification note:** both databases are tested by `cargo test --locked` and `scripts/test-postgres.sh --locked`.

### US-002: Deleted accounts in reports and master key checks

Depends on US-001.

The name in the report by account, the question whether there are accounts, the reset, and a refresh under way. The ACs about `StoreError::MasterKeyUnknown` beside an account that is not deleted, and about `Store::refreshed`, guard what holds already.

### US-003: Delete an account from the command line

Depends on US-001.

The admin route, `delete_account` and `torii account delete`.

### US-004: Delete an account in the web UI

Depends on US-003.

The link, the question and the deletion.

### US-005: Write times without humantime

No dependencies.

The new module `src/calendar.rs`, and its use in the two places that wrote times and in the limit windows. What torii shows stays the same: the ACs about the month window, `torii account list` and the accounts page hold before the change too, and guard it.

**Verification note:** that `humantime` is gone is verified by the build: `cargo build --locked` and `cargo clippy --locked --all-targets -- -D warnings` pass with the crate absent from `Cargo.toml` and `Cargo.lock`.

### US-006: Describe the deletion

Depends on US-002, US-003, US-004, US-005.

**No-test:** documentation only; no code reads these files.

The README is the operator's guide, and the changelog names what an operator can notice.

### Context Files

**US-001**

- `src/store/keys.rs` — `delete_key`, the function to follow
- `src/store/sqlite/keys.rs` — its SQL on SQLite; `src/store/postgres/keys.rs` has the other
- `src/store/accounts.rs` — the account functions that change
- `src/store/postgres/refreshes.rs` — `fence_refresh`, and the lock order
- `src/store/postgres/schema.rs` — the steps, and the rules for adding one

**US-002**

- `src/store/sqlite/ledger.rs` — `report`, and how a deleted key is named
- `src/store/postgres/ledger.rs` — the same, with its `GROUP BY`
- `src/store/master.rs` — `HAS_ACCOUNTS` and `Under::allow`
- `src/store/sqlite/reset.rs` — `reset_master_key`; `src/store/postgres/reset.rs` has the other
- `src/store/reports/tests.rs` — tests of the reports with deleted keys

**US-003**

- `src/admin/keys.rs` — `delete` and `delete_key`, the functions to follow
- `src/admin/accounts.rs` — `disable_account`, its neighbour
- `src/cli/mod.rs` — `parse`, and the usage lines that repeat nothing
- `src/admin/tests/leaving.rs` — a change is finished for a caller that leaves
- `tests/admin_cli/replace.rs` — tests of an account command from end to end

**US-004**

- `src/ui/pages/forms/accounts.rs` — `ask_disable` and `disable`
- `src/ui/pages/forms/keys.rs` — the words of the question that deletes a key
- `src/ui/pages/accounts.rs` — `actions`, the links of an account
- `tests/ui_changes/refused.rs` — the list of routes that change something
- `tests/ui_changes/forms.rs` — tests of the questions

**US-005**

- `src/limits.rs` — `day_of_month` and `days_since_epoch`
- `src/admin/accounts.rs` — `rfc3339`
- `src/ui/pages/figures.rs` — `stamp`
- `src/limits/tests.rs` — tests of the windows

**US-006**

- `README.md` — "Going back to an older version", "Adding accounts and keys" and the table of the web UI's pages
- `CHANGELOG.md` — the form of an entry

### Creates

**US-001**

- `src/store/accounts/tests/delete.rs` — the store's tests of a deletion

**US-003**

- `tests/admin_cli/delete.rs` — the tests of `torii account delete` from end to end

**US-005**

- `src/calendar.rs` — `rfc3339` and the calculation of a date
- `src/calendar/tests.rs` — its tests

### Modifies

**US-001**

- `src/store/sqlite/schema/tests.rs` — the tests pin the number of steps. `a_version_3_database_keeps_its_data_and_gains_the_later_steps` and `a_version_5_database_keeps_its_accounts_and_takes_claims` expect `user_version` 6; it becomes 7. The tests of a newer database stamp and expect version 7, which is no longer newer than this build; they stamp and expect 8, also in `NewerSchema(7)` and in the mark `7`. The mark `oldest_compatible` stays `5` in every test.
- `tests/postgres.rs` — the tests pin the number of steps. `the_schema_is_at_version_four_and_version_two_may_go_on_using_it` expects `schema_version` 4; it becomes 5, with the test's name, and `oldest_compatible` stays 2. `a_newer_database_opens_while_marked_compatible` marks and expects version 5, which is no longer newer; it marks `schema_version` 6, then `oldest_compatible` 6, and expects `NewerSchema(6)`. `a_database_before_the_claims_keeps_its_accounts_and_takes_claims` sets the version back to 3 by hand, so the new step runs again on a table that has the column; it also drops the column `deleted` of `accounts` before it sets the version.

### Seams

- US-003 calls `Store::delete_account` of US-001: the ACs of US-003 enter through `torii account delete` and `DELETE /accounts/{id}`.
- US-004 calls `delete_account` of US-003: the ACs of US-004 enter through the form's POST.
- `rfc3339` of US-005 is reached from `torii account list` and from the accounts page.

## Acceptance Criteria

### US-001

- [unit] After `Store::delete_account(id)` of a disabled account without a secret, `Store::list_accounts(None)` does not hold the account with that id.
- [unit] After `Store::delete_account(id)`, `Store::account_secret(id)` returns `Ok` with an empty value.
- [unit] `Store::delete_account` returns `StoreError::NoSuchAccount` for an id that names no account.
- [unit] When `Store::delete_account` is called twice at the same time for one account, one call returns `Ok(())` and the other `StoreError::NoSuchAccount`.
- [unit] With a check value stored by `Store::keep_master_check` and given as `check`, after the account `one` of `prov` is deleted, `Store::add_account_under_known_key` for `prov` and `one` returns an account with another id.
- [unit] With a check value stored by `Store::keep_master_check` and given as `check`, after a ChatGPT account is deleted, `Store::sign_in_account` with its provider and name returns an account with another id.
- [unit] `Store::replace_account_secret` returns `StoreError::NoSuchAccount` for a deleted account.
- [unit] When `Store::delete_account` and `Store::replace_account_secret` run at the same time for one account, `Store::account_secret` returns an empty value after both have returned.
- [unit] `Store::replace_account_secret` returns `StoreError::NoSuchAccount` for a deleted ChatGPT account.
- [unit] `Store::set_account_enabled(id, true, None)` returns `Ok(false)` for a deleted account.
- [unit] `Store::set_account_enabled(id, false, None)` returns `Ok(false)` for a deleted account.
- [unit] After one of three accounts of a provider is deleted, `Store::set_account_order` with the names of the other two returns `Ok(())`.
- [unit] After `Store::delete_account(id)` of an account that has a refresh claim until `i64::MAX`, `Store::claim_refresh` for that id returns `Ok(true)`.
- [unit] A database that the previous schema version left with an enabled account lists that account from `Store::list_accounts(None)` once this version has opened it.
- [unit] After `Store::delete_account(1)` of the enabled account `one`, its row in `accounts` holds the name `one#1`, `enabled` false, `deleted` true and the `disabled_reason` `deleted by operator`.

### US-002

- [unit] `Store::report(GroupBy::Account, ..)` names the usage of the deleted account `one` of `prov` with id 1 `prov/one#1 (deleted)`.
- [unit] When an account is added under the name of a deleted one and both have usage, `Store::report(GroupBy::Account, ..)` returns a row for each.
- [unit] When all accounts are deleted and no check value is stored, `Store::add_account_under_known_key` with `check` `None` returns `Ok`, not `StoreError::MasterKeyUnknown`.
- [unit] When an account that is not deleted exists beside a deleted one and no check value is stored, `Store::add_account_under_known_key` with `check` `None` returns `StoreError::MasterKeyUnknown`.
- [unit] When all accounts are deleted, `Store::replace_master_check` replaces the stored check value.
- [integration] After an account is deleted, `torii master-key reset --discard-secrets` with a new key does not name the deleted account in its output.
- [integration] After `torii master-key reset --discard-secrets`, the deleted account's row still has the `disabled_reason` `deleted by operator`.
- [unit] `Store::refreshed` returns `Ok(false)` for an account that was deleted after the refresh read its secret.

### US-003

- [cli] `torii account delete 1` exits with 0 for an enabled account.
- [cli] `torii account delete 1` prints nothing on stdout and nothing on stderr when it succeeds.
- [cli] After `torii account delete 1`, `torii account list` does not show the account.
- [cli] `torii account delete 99` exits with 1 and prints `no such account` on stderr when there is no account 99.
- [cli] `torii account delete sk-marker` exits with 2 and prints `sk-marker` neither on stdout nor on stderr.
- [cli] `torii account delete 1 sk-marker` exits with 2 and prints `usage: torii account delete <id>` on stderr in place of what was typed.
- [cli] `torii account delete --help` exits with 0 and prints `Delete an account for good`.
- [integration] `DELETE /accounts/x` on the admin socket answers 404 with the error `no such account`.
- [integration] `DELETE /accounts/1` on the admin socket answers 200 for an account whose provider is no longer in the config.
- [integration] After `DELETE /accounts/1`, the next request to the provider is sent with the secret of its other account.
- [integration] After the only account of a provider is deleted, a request to that provider is refused with `no account is available for this provider`.
- [integration] After the account that a conversation is bound to is deleted, the next request of that conversation is answered by another account of the provider.
- [integration] A request that the provider has received and not yet answered when `DELETE /accounts/1` succeeds still returns the provider's reply to its caller.
- [integration] `DELETE /accounts/1` writes one log line `account deleted` with `account_id=1` and `by="cli"`.
- [unit] `delete_account` in `src/admin/accounts.rs` is finished and logged when its caller leaves before it ends.

### US-004

- [integration] The accounts page links to `accounts/<id>/delete` for an enabled account.
- [integration] The accounts page links to `accounts/<id>/delete` for a disabled account.
- [integration] GET of `accounts/<id>/delete` shows the title `Delete the account first?` for the account `first`.
- [integration] GET of `accounts/<id>/delete` shows one button, `Delete the account`.
- [integration] GET of `accounts/<id>/delete` shows a link `Cancel` that leads to the accounts page.
- [integration] GET of `accounts/<id>/delete` shows `It is an account of the provider prov.` for an account of `prov`.
- [integration] GET of `accounts/<id>/delete` shows `This cannot be undone. Its usage stays in the reports.`
- [integration] GET of `accounts/<id>/delete` shows `Its key or sign-in stays valid at the provider until you revoke it there.`
- [integration] GET of `accounts/<id>/delete` leaves the account listed and enabled.
- [integration] POST of `accounts/<id>/delete` leads to the accounts page, which shows `The account first is deleted.`
- [integration] After POST of `accounts/<id>/delete`, the admin API's `GET /accounts` does not list the account.
- [integration] POST of `accounts/<id>/delete` writes one log line `account deleted` with `by="ui"`.
- [integration] POST of `accounts/<id>/delete` without the page's token is refused and leaves the account listed.
- [integration] POST of `accounts/<id>/delete` for an account that is already deleted answers 404 with `This account no longer exists.`

### US-005

- [unit] `rfc3339` returns `1970-01-01T00:00:00Z` for the Unix epoch.
- [unit] `rfc3339` returns `2000-02-29T23:59:59Z` for 951868799 seconds after the epoch.
- [unit] `rfc3339` returns `2024-12-31T23:59:59Z` for 1735689599 seconds after the epoch.
- [unit] `rfc3339` returns `2100-03-01T00:00:00Z` for 4107542400 seconds after the epoch, as 2100 is no leap year.
- [unit] `rfc3339` returns `2026-12-30T10:00:05Z` for 1798624805 seconds and 999 milliseconds after the epoch.
- [unit] `rfc3339` returns `1970-01-01T00:00:00Z` for a time one second before the epoch.
- [unit] `window_start(Window::Month, ..)` returns 2100-03-01 00:00 UTC for a time on 2100-03-15.
- [cli] `torii account list` shows a resting account's `UNTIL` as `2027-01-15T08:05:00Z` when the rest ends at that time.
- [integration] The accounts page carries `data-utc="2027-01-15T09:00:00Z"` for an account whose rest ends at that time.

### US-006

- [review] `README.md`, section "Adding accounts and keys", shows `torii account delete` in its list of commands.
- [review] `README.md`, section "Adding accounts and keys", says that an account can be deleted for good, in place of the sentence that there is no command to delete one.
- [review] `README.md`, the row "Accounts" of the table of the web UI's pages, says that the page deletes accounts too.
- [review] `README.md`, section "Adding accounts and keys", says that a deleted account's name can be used again and that its usage stays in the reports as `prov/one#1 (deleted)`.
- [review] `README.md`, section "Adding accounts and keys", says that the key or sign-in stays valid at the provider until it is revoked there.
- [review] `README.md`, section "Going back to an older version", says that a version from before this one lists a deleted account as disabled, under its name followed by `#` and its id.
- [review] `README.md`, section "Going back to an older version", says that such an account must not be given a secret with `torii account replace` there, also when the reset of the master key lists it, as it would be used again.
- [review] `README.md`, section "Going back to an older version", says that `torii account order` there must name such an account too.
- [review] `README.md`, section "Going back to an older version", says that deleting a ChatGPT account does not let a version from before ChatGPT sign-ins start on the database again.
- [review] `README.md`, section "Going back", says that an account deleted since the copy was made works again after going back to the copy.
- [review] `CHANGELOG.md` has a section `Unreleased` above 0.2.0 that names the deletion of an account on the command line and in the web UI.
