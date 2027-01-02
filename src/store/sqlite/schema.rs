//! The SQLite schema, its steps and the mark of which versions can use it.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use crate::store::StoreError;

/// The mark a database carries: the oldest schema version whose builds can
/// still use it.
const OLDEST_COMPATIBLE: i64 = 5;
// A build must be able to use what it writes itself.
const _: () = assert!(OLDEST_COMPATIBLE as usize <= MIGRATIONS.len());

/// Schema changes in order; entry `n` brings the database to `user_version` n+1.
/// Append only: released entries never change. Steps only add, so that an older
/// version can go on using the database; a step that adds a restriction an older
/// version would ignore must also raise `oldest_compatible`. A setting that an
/// older version would ignore raises the mark when it is first used, not here,
/// as step 8's does: a database that never had one stays usable for it.
pub(in crate::store) const MIGRATIONS: &[&str] = &[
    // 1: gateway keys and provider accounts
    "CREATE TABLE gateway_keys (
        id        INTEGER PRIMARY KEY AUTOINCREMENT,
        label     TEXT    NOT NULL UNIQUE,
        hash      BLOB    NOT NULL UNIQUE,
        providers TEXT,
        enabled   INTEGER NOT NULL DEFAULT 1
    );
    CREATE TABLE accounts (
        id              INTEGER PRIMARY KEY AUTOINCREMENT,
        provider        TEXT    NOT NULL,
        name            TEXT    NOT NULL,
        kind            TEXT    NOT NULL,
        secret          BLOB    NOT NULL,
        position        INTEGER NOT NULL,
        enabled         INTEGER NOT NULL DEFAULT 1,
        disabled_reason TEXT,
        UNIQUE (provider, name)
    );",
    // 2: the usage ledger
    "CREATE TABLE ledger (
        id                 INTEGER PRIMARY KEY AUTOINCREMENT,
        at                 INTEGER NOT NULL,
        key_id             INTEGER NOT NULL,
        tag                TEXT,
        provider           TEXT    NOT NULL,
        account_id         INTEGER,
        wire               TEXT    NOT NULL,
        model              TEXT,
        status             INTEGER NOT NULL,
        latency_ms         INTEGER NOT NULL,
        completed          INTEGER NOT NULL,
        input_tokens       INTEGER,
        output_tokens      INTEGER,
        cache_read_tokens  INTEGER,
        cache_write_tokens INTEGER,
        cost_usd           REAL
    );
    CREATE INDEX ledger_by_key ON ledger (key_id, at);
    CREATE INDEX ledger_by_time ON ledger (at);",
    // 3: each key's limit rules, as JSON; NULL when it has none. The limit
    // check reads the ledger through `ledger_by_key` (key_id, at) of step 2.
    "ALTER TABLE gateway_keys ADD COLUMN limits TEXT;",
    // 4: a name for each ledger row that no other row has, and the mark of
    // which versions can use the database
    "ALTER TABLE ledger ADD COLUMN uid TEXT;
    CREATE UNIQUE INDEX ledger_by_uid ON ledger (uid);
    CREATE TABLE meta (name TEXT PRIMARY KEY, value TEXT NOT NULL);
    INSERT INTO meta (name, value) VALUES ('oldest_compatible', '4');",
    // 5: projects. An older version would ignore what a project restricts and
    // that a key is deleted, so it may not use the database.
    "CREATE TABLE projects (
        id        INTEGER PRIMARY KEY AUTOINCREMENT,
        name      TEXT    NOT NULL UNIQUE,
        providers TEXT,
        limits    TEXT,
        enabled   INTEGER NOT NULL DEFAULT 1,
        deleted   INTEGER NOT NULL DEFAULT 0
    );
    INSERT INTO projects (name) VALUES ('default');
    ALTER TABLE gateway_keys ADD COLUMN project_id INTEGER NOT NULL DEFAULT 1;
    ALTER TABLE gateway_keys ADD COLUMN deleted INTEGER NOT NULL DEFAULT 0;
    CREATE INDEX gateway_keys_by_project ON gateway_keys (project_id);
    UPDATE meta SET value = '5' WHERE name = 'oldest_compatible';",
    // 6: who may refresh an account's tokens now, and until when (ms). Only
    // adds, so `oldest_compatible` stays 5.
    "CREATE TABLE refresh_claims (
        account_id INTEGER PRIMARY KEY,
        holder     TEXT    NOT NULL,
        until      INTEGER NOT NULL
    );",
    // 7: a deleted account keeps its row, marked, its secret emptied and its
    // name suffixed with `#` and its id, as a deleted key does. A version that
    // does not know the column shows it as a disabled account without a
    // secret, under that name: it sends no request to it and refuses to enable
    // it. One exception is accepted and named in the README: on such a version
    // `torii account replace <id>` gives it a secret and that version then uses
    // it; it also lists the account after a reset of the master key, and
    // `torii account order` there must name it. This version goes on treating
    // it as deleted. So the mark is not raised.
    "ALTER TABLE accounts ADD COLUMN deleted INTEGER NOT NULL DEFAULT 0;",
    // 8: the time from which a request that is not counted stops a key or a
    // project (ms since 1970), and the mark of a ledger row that may be
    // billed. Only adds, so `oldest_compatible` stays 5 here: a version from
    // before the setting would let a stopped key go on, so setting it raises
    // the mark then.
    "ALTER TABLE gateway_keys ADD COLUMN uncounted_since INTEGER;
    ALTER TABLE projects ADD COLUMN uncounted_since INTEGER;
    ALTER TABLE ledger ADD COLUMN billable INTEGER;",
    // 9: when a key was made and until when it works (ms since 1970), a cap of
    // a key's or project's own on requests under way, and how many requests
    // were refused, by hour (ms), key (0 for none) and reason. Only adds, so
    // `oldest_compatible` stays 5 here: a version from before would ignore an
    // expiry and a cap, so setting one raises the mark then.
    "ALTER TABLE gateway_keys ADD COLUMN created_at INTEGER;
    ALTER TABLE gateway_keys ADD COLUMN expires_at INTEGER;
    ALTER TABLE gateway_keys ADD COLUMN parallel INTEGER;
    ALTER TABLE projects ADD COLUMN parallel INTEGER;
    CREATE TABLE refusals (
        hour   INTEGER NOT NULL,
        key_id INTEGER NOT NULL,
        reason TEXT    NOT NULL,
        count  INTEGER NOT NULL,
        PRIMARY KEY (hour, key_id, reason)
    );",
    // 10: changes no table. From this step on a version knows secrets that are
    // tied to their accounts; the mark is raised to it when they first are.
    "",
    // 11: what came of the attempts of each account, by hour (ms) and by the
    // step of the time to the reply (0 for none). Only adds, so an older
    // version goes on using the database.
    "CREATE TABLE attempts (
        hour       INTEGER NOT NULL,
        account_id INTEGER NOT NULL,
        came       TEXT NOT NULL,
        step       INTEGER NOT NULL,
        count      INTEGER NOT NULL,
        PRIMARY KEY (hour, account_id, came, step)
    ) WITHOUT ROWID;",
    // 12: the sums of each key's ledger rows by UTC day (days since 1970), which
    // limits are checked against, filled from the rows there are. The trigger
    // keeps them for an older version too, so that they stay right when it
    // stores rows; so `oldest_compatible` stays 5. Nothing takes a row off
    // again: those that are deleted are of days that no limit asks about.
    "CREATE TABLE key_days (
        key_id           INTEGER NOT NULL,
        day              INTEGER NOT NULL,
        requests         INTEGER NOT NULL,
        tokens           REAL    NOT NULL,
        cost_usd         REAL    NOT NULL,
        uncounted_tokens INTEGER NOT NULL,
        uncounted_cost   INTEGER NOT NULL,
        unpriced         INTEGER NOT NULL,
        PRIMARY KEY (key_id, day)
    ) WITHOUT ROWID;
    INSERT INTO key_days
    SELECT key_id, at / 86400000, COUNT(*),
        TOTAL(input_tokens) + TOTAL(output_tokens)
            + TOTAL(cache_read_tokens) + TOTAL(cache_write_tokens),
        TOTAL(cost_usd),
        COUNT(*) FILTER (WHERE billable = 1 AND COALESCE(input_tokens, output_tokens,
            cache_read_tokens, cache_write_tokens) IS NULL),
        COUNT(*) FILTER (WHERE billable = 1 AND cost_usd IS NULL),
        COUNT(*) FILTER (WHERE billable = 1 AND cost_usd IS NULL
            AND COALESCE(input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens) IS NOT NULL)
    FROM ledger GROUP BY key_id, at / 86400000;
    CREATE TRIGGER ledger_to_key_days AFTER INSERT ON ledger BEGIN
        INSERT INTO key_days
        VALUES (NEW.key_id, NEW.at / 86400000, 1,
            0.0 + COALESCE(NEW.input_tokens, 0) + COALESCE(NEW.output_tokens, 0)
                + COALESCE(NEW.cache_read_tokens, 0) + COALESCE(NEW.cache_write_tokens, 0),
            COALESCE(NEW.cost_usd, 0.0),
            NEW.billable IS 1 AND COALESCE(NEW.input_tokens, NEW.output_tokens,
                NEW.cache_read_tokens, NEW.cache_write_tokens) IS NULL,
            NEW.billable IS 1 AND NEW.cost_usd IS NULL,
            NEW.billable IS 1 AND NEW.cost_usd IS NULL
                AND COALESCE(NEW.input_tokens, NEW.output_tokens,
                    NEW.cache_read_tokens, NEW.cache_write_tokens) IS NOT NULL)
        ON CONFLICT (key_id, day) DO UPDATE SET
            requests = requests + excluded.requests,
            tokens = tokens + excluded.tokens,
            cost_usd = cost_usd + excluded.cost_usd,
            uncounted_tokens = uncounted_tokens + excluded.uncounted_tokens,
            uncounted_cost = uncounted_cost + excluded.uncounted_cost,
            unpriced = unpriced + excluded.unpriced;
    END;",
    // Preserve cost_usd for older readers. Limit checks sum picodollars.
    "CREATE INDEX key_days_by_day ON key_days(day, key_id);
    CREATE TABLE hourly_batches (uid TEXT PRIMARY KEY, hour BIGINT NOT NULL);
    CREATE INDEX hourly_batches_by_hour ON hourly_batches(hour);
    ALTER TABLE key_days ADD COLUMN cost_picos INTEGER NOT NULL DEFAULT 0;
    UPDATE key_days SET cost_picos = (
        SELECT TOTAL(ROUND(cost_usd * 1e12)) FROM ledger l
        WHERE l.key_id = key_days.key_id AND l.at >= key_days.day * 86400000
            AND l.at < (key_days.day + 1) * 86400000
    );
    DROP TRIGGER ledger_to_key_days;
    CREATE TRIGGER ledger_to_key_days AFTER INSERT ON ledger BEGIN
        INSERT INTO key_days
        VALUES (NEW.key_id, NEW.at / 86400000, 1,
            0.0 + COALESCE(NEW.input_tokens, 0) + COALESCE(NEW.output_tokens, 0)
                + COALESCE(NEW.cache_read_tokens, 0) + COALESCE(NEW.cache_write_tokens, 0),
            COALESCE(NEW.cost_usd, 0.0),
            NEW.billable IS 1 AND COALESCE(NEW.input_tokens, NEW.output_tokens,
                NEW.cache_read_tokens, NEW.cache_write_tokens) IS NULL,
            NEW.billable IS 1 AND NEW.cost_usd IS NULL,
            NEW.billable IS 1 AND NEW.cost_usd IS NULL
                AND COALESCE(NEW.input_tokens, NEW.output_tokens,
                    NEW.cache_read_tokens, NEW.cache_write_tokens) IS NOT NULL,
            ROUND(COALESCE(NEW.cost_usd, 0.0) * 1e12))
        ON CONFLICT (key_id, day) DO UPDATE SET
            requests = requests + excluded.requests,
            tokens = tokens + excluded.tokens,
            cost_usd = cost_usd + excluded.cost_usd,
            uncounted_tokens = uncounted_tokens + excluded.uncounted_tokens,
            uncounted_cost = uncounted_cost + excluded.uncounted_cost,
            unpriced = unpriced + excluded.unpriced,
            cost_picos = cost_picos + excluded.cost_picos;
    END;",
    // 14: what the provider calls a request. Only adds, so an older version goes
    // on using the database.
    "ALTER TABLE ledger ADD COLUMN provider_request_id TEXT;",
];

/// The step from which a version knows secrets tied to their accounts.
pub(super) const TIED_STEP: i64 = 10;

/// The step that added the expiry of a key and the caps of its own.
pub(super) const TIMES_STEP: i64 = 9;

pub(super) fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    // Immediate, so two processes opening at once cannot both apply a step.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let applied = usize::try_from(version).map_err(|_| StoreError::NewerSchema(version))?;
    let Some(pending) = MIGRATIONS.get(applied..) else {
        // A newer version's database: use it as it is, or not at all.
        return if usable_by_this_build(&tx)? {
            Ok(())
        } else {
            Err(StoreError::NewerSchema(version))
        };
    };
    for (sql, next) in pending.iter().zip(version + 1..) {
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", next)?;
    }
    tx.commit()?;
    Ok(())
}

/// Whether a newer database's mark allows this build. A mark that is missing
/// or cannot be read does not; a database that fails is its own error.
fn usable_by_this_build(conn: &Connection) -> Result<bool, StoreError> {
    let marked: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
        [],
        |row| row.get(0),
    )?;
    if !marked {
        return Ok(false);
    }
    let known = MIGRATIONS.len() as i64;
    Ok(oldest_compatible(conn)?.is_some_and(|oldest| (0..=known).contains(&oldest)))
}

/// The mark, if it is there and can be read.
pub(super) fn oldest_compatible(conn: &Connection) -> Result<Option<i64>, StoreError> {
    let found = conn.query_row(
        "SELECT value FROM meta WHERE name = 'oldest_compatible'",
        [],
        |row| {
            let text = row.get_ref(0)?.as_str().ok();
            Ok(text.and_then(|text| text.parse().ok()))
        },
    );
    Ok(found.optional()?.flatten())
}

/// Raises the mark to `step`, the one that added a setting which an older
/// version would ignore, when it is lower: nothing is lowered, and a mark that cannot be read is left as it
/// is, as no build uses a database whose mark it cannot read.
pub(super) fn raise_mark(conn: &Connection, step: i64) -> Result<(), StoreError> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE name = 'oldest_compatible'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let value = stored.as_deref().and_then(|text| text.parse::<i64>().ok());
    if !value.is_some_and(|value| value < step) {
        return Ok(());
    }
    conn.execute(
        "UPDATE meta SET value = ?1 WHERE name = 'oldest_compatible'",
        rusqlite::params![step.to_string()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
