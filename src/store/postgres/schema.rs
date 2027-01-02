//! The PostgreSQL schema, its steps and the mark of which versions can use it.

use sqlx::PgConnection;

use crate::store::StoreError;

/// Held while the steps are applied: "torii" in ASCII, so that it is not taken
/// for another application's lock.
pub(super) const SCHEMA_LOCK: i64 = 0x74_6f72_6969;

/// Schema changes in order; entry `n` brings the database to `schema_version`
/// n+1. Append only: released entries never change. Steps only add, so that an
/// older version can go on using the database; a step that adds a restriction
/// an older version would ignore must also raise `oldest_compatible`. A setting
/// that an older version would ignore raises the mark when it is first used,
/// not here, as step 6's does: a database that never had one stays usable for
/// it. A later index on `ledger`, which can be large, must be built
/// `CONCURRENTLY`, outside the transaction the steps run in, and the runner must
/// be extended when the first one arrives.
pub(in crate::store) const MIGRATIONS: &[&str] = &[
    // 1: what the SQLite schema holds after its step 4
    r#"CREATE TABLE gateway_keys (
        id        BIGINT  GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        label     TEXT    COLLATE "C" NOT NULL UNIQUE,
        hash      BYTEA   NOT NULL UNIQUE,
        providers TEXT,
        enabled   BOOLEAN NOT NULL DEFAULT TRUE,
        limits    TEXT
    );
    CREATE TABLE accounts (
        id              BIGINT  GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        provider        TEXT    COLLATE "C" NOT NULL,
        name            TEXT    COLLATE "C" NOT NULL,
        kind            TEXT    NOT NULL,
        secret          BYTEA   NOT NULL,
        position        BIGINT  NOT NULL,
        enabled         BOOLEAN NOT NULL DEFAULT TRUE,
        disabled_reason TEXT,
        UNIQUE (provider, name)
    );
    CREATE TABLE ledger (
        id                 BIGINT  GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        at                 BIGINT  NOT NULL,
        key_id             BIGINT  NOT NULL,
        tag                TEXT,
        provider           TEXT    COLLATE "C" NOT NULL,
        account_id         BIGINT,
        wire               TEXT    NOT NULL,
        model              TEXT,
        status             INTEGER NOT NULL,
        latency_ms         BIGINT  NOT NULL,
        completed          BOOLEAN NOT NULL,
        input_tokens       BIGINT,
        output_tokens      BIGINT,
        cache_read_tokens  BIGINT,
        cache_write_tokens BIGINT,
        cost_usd           DOUBLE PRECISION,
        uid                TEXT    NOT NULL UNIQUE
    );
    -- Holds all that the totals of a key read, so that the check of a limit
    -- can answer from the index for most rows. It may still have to visit the
    -- table for the newest ones.
    CREATE INDEX ledger_by_key ON ledger (key_id, at) INCLUDE (input_tokens,
        output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, status, wire, uid);
    CREATE INDEX ledger_by_time ON ledger (at);
    CREATE TABLE meta (name TEXT PRIMARY KEY, value TEXT NOT NULL);
    INSERT INTO meta (name, value)
    VALUES ('schema_version', '1'), ('oldest_compatible', '1');"#,
    // 2: projects. An older version would ignore what a project restricts and
    // that a key is deleted, so it may not use the database. The keys are few,
    // so their index is built here.
    r#"CREATE TABLE projects (
        id        BIGINT  GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        name      TEXT    COLLATE "C" NOT NULL UNIQUE,
        providers TEXT,
        limits    TEXT,
        enabled   BOOLEAN NOT NULL DEFAULT TRUE,
        deleted   BOOLEAN NOT NULL DEFAULT FALSE
    );
    INSERT INTO projects (name) VALUES ('default');
    ALTER TABLE gateway_keys ADD COLUMN project_id BIGINT NOT NULL DEFAULT 1;
    ALTER TABLE gateway_keys ADD COLUMN deleted BOOLEAN NOT NULL DEFAULT FALSE;
    CREATE INDEX gateway_keys_by_project ON gateway_keys (project_id);
    UPDATE meta SET value = '2' WHERE name = 'oldest_compatible';"#,
    // 3: the conversations bound to an account, for every instance of the
    // gateway to read. Only adds, so a version that does not know the table
    // goes on working beside this one and `oldest_compatible` stays 2.
    r#"CREATE TABLE sessions (
        provider   TEXT   COLLATE "C" NOT NULL,
        session    BYTEA  NOT NULL,
        account_id BIGINT NOT NULL,
        used_at    BIGINT NOT NULL,
        PRIMARY KEY (provider, session)
    );
    CREATE INDEX sessions_by_use ON sessions (used_at);"#,
    // 4: who may refresh an account's tokens now, and until when (ms). Only
    // adds, so `oldest_compatible` stays 2.
    r#"CREATE TABLE refresh_claims (
        account_id BIGINT PRIMARY KEY,
        holder     TEXT   NOT NULL,
        until      BIGINT NOT NULL
    );"#,
    // 5: a deleted account keeps its row, marked, its secret emptied and its
    // name suffixed with `#` and its id, as a deleted key does. A version that
    // does not know the column shows it as a disabled account without a
    // secret, under that name: it sends no request to it and refuses to enable
    // it. One exception is accepted and named in the README: on such a version
    // `torii account replace <id>` gives it a secret and that version then uses
    // it; it also lists the account after a reset of the master key, and
    // `torii account order` there must name it. This version goes on treating
    // it as deleted. So the mark is not raised.
    r#"ALTER TABLE accounts ADD COLUMN deleted BOOLEAN NOT NULL DEFAULT FALSE;"#,
    // 6: the time from which a request that is not counted stops a key or a
    // project (ms since 1970), and the mark of a ledger row that may be
    // billed. Only adds, so `oldest_compatible` stays 2 here: a version from
    // before the setting would let a stopped key go on, so setting it raises
    // the mark then.
    r#"ALTER TABLE gateway_keys ADD COLUMN uncounted_since BIGINT;
    ALTER TABLE projects ADD COLUMN uncounted_since BIGINT;
    ALTER TABLE ledger ADD COLUMN billable BOOLEAN;"#,
    // 7: when a key was made and until when it works (ms since 1970), a cap of
    // a key's or project's own on requests under way, and how many requests
    // were refused, by hour (ms), key (0 for none) and reason. Only adds, so
    // `oldest_compatible` stays 2 here: a version from before would ignore an
    // expiry and a cap, so setting one raises the mark then.
    r#"ALTER TABLE gateway_keys ADD COLUMN created_at BIGINT;
    ALTER TABLE gateway_keys ADD COLUMN expires_at BIGINT;
    ALTER TABLE gateway_keys ADD COLUMN parallel BIGINT;
    ALTER TABLE projects ADD COLUMN parallel BIGINT;
    CREATE TABLE refusals (
        hour   BIGINT NOT NULL,
        key_id BIGINT NOT NULL,
        reason TEXT   COLLATE "C" NOT NULL,
        count  BIGINT NOT NULL,
        PRIMARY KEY (hour, key_id, reason)
    );"#,
    // 8: changes no table. From this step on a version knows secrets that are
    // tied to their accounts; the mark is raised to it when they first are.
    "",
    // 9: what came of the attempts of each account, by hour (ms) and by the
    // step of the time to the reply (0 for none). Only adds, so an older
    // version goes on using the database.
    r#"CREATE TABLE attempts (
        hour       BIGINT NOT NULL,
        account_id BIGINT NOT NULL,
        came       TEXT COLLATE "C" NOT NULL,
        step       BIGINT NOT NULL,
        count      BIGINT NOT NULL,
        PRIMARY KEY (hour, account_id, came, step)
    );"#,
    // 10: the sums of each key's ledger rows by UTC day (days since 1970), which
    // limits are checked against, filled from the rows there are. The trigger
    // keeps them for an older version too, also for one that runs beside this
    // one, so `oldest_compatible` stays 2. Making it waits for the rows being
    // stored and holds up further ones until the step is done, so that none is
    // missed or added twice. Nothing takes a row off again: those that are
    // deleted are of days that no limit asks about.
    //
    // It runs once for each statement and takes the rows of `key_days` in order,
    // so that two instances cannot each wait for the other.
    r#"CREATE TABLE key_days (
        key_id           BIGINT NOT NULL,
        day              BIGINT NOT NULL,
        requests         BIGINT NOT NULL,
        tokens           DOUBLE PRECISION NOT NULL,
        cost_usd         DOUBLE PRECISION NOT NULL,
        uncounted_tokens BIGINT NOT NULL,
        uncounted_cost   BIGINT NOT NULL,
        unpriced         BIGINT NOT NULL,
        PRIMARY KEY (key_id, day)
    );
    CREATE FUNCTION ledger_to_key_days() RETURNS trigger LANGUAGE plpgsql AS $$
    BEGIN
        INSERT INTO key_days AS k
        SELECT key_id, at / 86400000, COUNT(*),
            (COALESCE(SUM(input_tokens), 0) + COALESCE(SUM(output_tokens), 0)
                + COALESCE(SUM(cache_read_tokens), 0)
                + COALESCE(SUM(cache_write_tokens), 0))::double precision,
            COALESCE(SUM(cost_usd), 0),
            COUNT(*) FILTER (WHERE billable AND COALESCE(input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens) IS NULL),
            COUNT(*) FILTER (WHERE billable AND cost_usd IS NULL),
            COUNT(*) FILTER (WHERE billable AND cost_usd IS NULL
                AND COALESCE(input_tokens, output_tokens,
                    cache_read_tokens, cache_write_tokens) IS NOT NULL)
        FROM added GROUP BY key_id, at / 86400000 ORDER BY key_id, at / 86400000
        ON CONFLICT (key_id, day) DO UPDATE SET
            requests = k.requests + excluded.requests,
            tokens = k.tokens + excluded.tokens,
            cost_usd = k.cost_usd + excluded.cost_usd,
            uncounted_tokens = k.uncounted_tokens + excluded.uncounted_tokens,
            uncounted_cost = k.uncounted_cost + excluded.uncounted_cost,
            unpriced = k.unpriced + excluded.unpriced;
        RETURN NULL;
    END $$;
    CREATE TRIGGER ledger_to_key_days AFTER INSERT ON ledger
        REFERENCING NEW TABLE AS added
        FOR EACH STATEMENT EXECUTE FUNCTION ledger_to_key_days();
    INSERT INTO key_days
    SELECT key_id, at / 86400000, COUNT(*),
        (COALESCE(SUM(input_tokens), 0) + COALESCE(SUM(output_tokens), 0)
            + COALESCE(SUM(cache_read_tokens), 0)
            + COALESCE(SUM(cache_write_tokens), 0))::double precision,
        COALESCE(SUM(cost_usd), 0),
        COUNT(*) FILTER (WHERE billable AND COALESCE(input_tokens, output_tokens,
            cache_read_tokens, cache_write_tokens) IS NULL),
        COUNT(*) FILTER (WHERE billable AND cost_usd IS NULL),
        COUNT(*) FILTER (WHERE billable AND cost_usd IS NULL
            AND COALESCE(input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens) IS NOT NULL)
    FROM ledger GROUP BY key_id, at / 86400000;"#,
    // Preserve cost_usd for older readers. Limit checks sum picodollars.
    // Drain inserts using the old trigger before locking key_days. Writers
    // that arrive during the backfill must use the replacement function.
    "LOCK TABLE ledger IN SHARE ROW EXCLUSIVE MODE;
    CREATE INDEX key_days_by_day ON key_days(day, key_id);
    CREATE TABLE hourly_batches (uid TEXT PRIMARY KEY, hour BIGINT NOT NULL);
    CREATE INDEX hourly_batches_by_hour ON hourly_batches(hour);
    ALTER TABLE key_days ADD COLUMN cost_picos NUMERIC NOT NULL DEFAULT 0;
    UPDATE key_days k SET cost_picos = totals.amount FROM (
        SELECT key_id, at / 86400000 AS day, SUM(ROUND((cost_usd * 1e12)::numeric)) AS amount
        FROM ledger WHERE cost_usd IS NOT NULL GROUP BY key_id, at / 86400000
    ) totals WHERE totals.key_id = k.key_id AND totals.day = k.day;
    CREATE OR REPLACE FUNCTION ledger_to_key_days() RETURNS trigger LANGUAGE plpgsql AS $$
    BEGIN
        INSERT INTO key_days AS k
        SELECT key_id, at / 86400000, COUNT(*),
            (COALESCE(SUM(input_tokens), 0) + COALESCE(SUM(output_tokens), 0)
                + COALESCE(SUM(cache_read_tokens), 0)
                + COALESCE(SUM(cache_write_tokens), 0))::double precision,
            COALESCE(SUM(cost_usd), 0),
            COUNT(*) FILTER (WHERE billable AND COALESCE(input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens) IS NULL),
            COUNT(*) FILTER (WHERE billable AND cost_usd IS NULL),
            COUNT(*) FILTER (WHERE billable AND cost_usd IS NULL
                AND COALESCE(input_tokens, output_tokens,
                    cache_read_tokens, cache_write_tokens) IS NOT NULL),
            COALESCE(SUM(ROUND((cost_usd * 1e12)::numeric)), 0)
        FROM added GROUP BY key_id, at / 86400000 ORDER BY key_id, at / 86400000
        ON CONFLICT (key_id, day) DO UPDATE SET
            requests = k.requests + excluded.requests,
            tokens = k.tokens + excluded.tokens,
            cost_usd = k.cost_usd + excluded.cost_usd,
            uncounted_tokens = k.uncounted_tokens + excluded.uncounted_tokens,
            uncounted_cost = k.uncounted_cost + excluded.uncounted_cost,
            unpriced = k.unpriced + excluded.unpriced,
            cost_picos = k.cost_picos + excluded.cost_picos;
        RETURN NULL;
    END $$;",
    // 12: what the provider calls a request. Only adds, so an older version goes
    // on using the database.
    "ALTER TABLE ledger ADD COLUMN provider_request_id TEXT;",
];

/// The step from which a version knows secrets tied to their accounts.
pub(super) const TIED_STEP: i64 = 8;

/// The step that added the expiry of a key and the caps of its own.
pub(super) const TIMES_STEP: i64 = 7;

/// Applies the pending steps, all in one transaction that one process at a
/// time holds.
pub(super) async fn migrate(conn: &mut PgConnection) -> Result<(), StoreError> {
    let mut tx = super::begin(conn).await?;
    // Steps may run longer than a call's statements, and another process may
    // hold the lock for as long as its steps take.
    sqlx::raw_sql("SET LOCAL statement_timeout = 0; SET LOCAL lock_timeout = '30s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(SCHEMA_LOCK)
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql("SET LOCAL lock_timeout = '5s'")
        .execute(&mut *tx)
        .await?;
    let marked = marked(&mut tx).await?;
    let version = match marked {
        true => mark(&mut tx, "schema_version").await?,
        false => None,
    }
    .unwrap_or(0);
    let Some(pending) = MIGRATIONS.get(version..) else {
        // A newer version's database: use it as it is, or not at all.
        let oldest = mark(&mut tx, "oldest_compatible").await?;
        return if oldest.is_some_and(|oldest| oldest <= MIGRATIONS.len()) {
            Ok(())
        } else {
            Err(StoreError::NewerSchema(
                i64::try_from(version).unwrap_or(i64::MAX),
            ))
        };
    };
    for (sql, next) in pending.iter().copied().zip(version + 1..) {
        sqlx::raw_sql(sql).execute(&mut *tx).await?;
        sqlx::query("UPDATE meta SET value = $1 WHERE name = 'schema_version'")
            .bind(next.to_string())
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Whether torii's tables are there.
pub(super) async fn present(conn: &mut PgConnection) -> Result<bool, StoreError> {
    Ok(marked(conn).await? && mark(conn, "schema_version").await?.is_some())
}

/// Whether there is a `meta` table.
async fn marked(conn: &mut PgConnection) -> Result<bool, StoreError> {
    // Only in the schema the tables are made in, not anywhere on the path.
    let marked = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_tables
         WHERE schemaname = current_schema() AND tablename = 'meta')",
    )
    .fetch_one(conn)
    .await?;
    Ok(marked)
}

pub(super) async fn oldest_compatible(
    conn: &mut PgConnection,
) -> Result<Option<usize>, StoreError> {
    mark(conn, "oldest_compatible").await
}

/// The number `meta` holds under `name`, if it holds one.
async fn mark(conn: &mut PgConnection, name: &str) -> Result<Option<usize>, StoreError> {
    let value: Option<String> = sqlx::query_scalar("SELECT value FROM meta WHERE name = $1")
        .bind(name)
        .fetch_optional(conn)
        .await?;
    Ok(value.and_then(|value| value.parse().ok()))
}

/// Raises the mark to `step`, the one that added a setting which an older
/// version would ignore, when it is lower: nothing is lowered, and a mark that cannot be read is left as it
/// is, as no build uses a database whose mark it cannot read.
pub(super) async fn raise_mark(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step: i64,
) -> Result<(), StoreError> {
    let stored: Option<String> =
        sqlx::query_scalar("SELECT value FROM meta WHERE name = 'oldest_compatible' FOR UPDATE")
            .fetch_optional(&mut **tx)
            .await?;
    let value = stored.as_deref().and_then(|text| text.parse::<i64>().ok());
    if !value.is_some_and(|value| value < step) {
        return Ok(());
    }
    sqlx::query("UPDATE meta SET value = $1 WHERE name = 'oldest_compatible'")
        .bind(step.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}
