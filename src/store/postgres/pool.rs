//! The connections, and the bounds that keep a server or a path that stops
//! answering from holding them.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant as Clock};

use futures_util::future::BoxFuture;
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPool, PgPoolOptions};
use sqlx::{ConnectOptions, Connection, Transaction};
use tokio::time::{Instant, timeout, timeout_at};

use super::errors::{self, server_left};
use super::why::Why;
use super::{PgTarget, schema};
use crate::store::{Cause, StoreError};

/// The bounds on connections and calls. Only tests use others than `LIMITS`.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub(super) connections: u32,
    /// How long a connection is used before another takes its place.
    pub(super) lifetime: Duration,
    pub(super) connection_wait: Duration,
    /// A connection idle for longer is pinged before it is used.
    pub(super) idle_before_ping: Duration,
    /// How long a ping may take, before a connection is used and when it is
    /// given back.
    pub(super) ping: Duration,
    /// How long the server lets a statement run, apart from the schema steps.
    /// Shorter than `call`, so that a write given up on does not happen later.
    pub(super) statement: Duration,
    /// How long one call may take, apart from the schema steps and a report.
    pub(super) call: Duration,
    /// How long a report may take, which reads far more than other calls.
    pub(super) report: Duration,
    /// How long the schema steps may take altogether, the wait for another
    /// process that is applying them included.
    pub(super) schema: Duration,
    /// How long the server lets a transaction wait for its next statement, so
    /// that a client that stops does not keep its locks.
    pub(super) idle_in_transaction: Duration,
}

/// How long one call may take, and a report.
pub(crate) const CALL_TIME: Duration = Duration::from_secs(5);
pub(crate) const REPORT_TIME: Duration = Duration::from_secs(60);

pub(super) const LIMITS: Limits = Limits {
    connections: 10,
    lifetime: Duration::from_secs(5 * 60),
    connection_wait: Duration::from_secs(3),
    idle_before_ping: Duration::from_secs(10),
    ping: Duration::from_secs(1),
    statement: Duration::from_millis(4500),
    call: CALL_TIME,
    report: REPORT_TIME,
    schema: Duration::from_secs(60),
    idle_in_transaction: Duration::from_secs(5),
};

/// How much younger than a retirement a connection may seem and still be
/// retired: its age is read a moment before it is judged, and one that was
/// being opened then may have reached the old server.
const RETIRE_SLACK: Duration = Duration::from_secs(1);

/// When every connection was last given up. Those opened until then are closed
/// rather than used again, so that nothing goes on being read from a server
/// that has stopped taking writes or is going away.
#[derive(Clone, Default)]
pub(super) struct Retired(Arc<Mutex<Option<Clock>>>);

impl Retired {
    fn all(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Clock::now());
    }

    pub(super) fn covers(&self, age: Duration) -> bool {
        let at = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        at.is_some_and(|at| age + RETIRE_SLACK >= at.elapsed())
    }
}

#[derive(Clone)]
pub(in crate::store) struct Postgres {
    pool: PgPool,
    limits: Limits,
    why: Why,
    retired: Retired,
}

impl Postgres {
    pub(in crate::store) async fn connect(target: PgTarget) -> Result<Postgres, StoreError> {
        Postgres::connect_within(target, LIMITS).await
    }

    /// `connect`, refused where torii's tables are not there yet.
    pub(in crate::store) async fn connect_existing(
        target: PgTarget,
    ) -> Result<Postgres, StoreError> {
        Postgres::open(target, LIMITS, false).await
    }

    pub(super) async fn connect_within(
        target: PgTarget,
        limits: Limits,
    ) -> Result<Postgres, StoreError> {
        Postgres::open(target, limits, true).await
    }

    pub(super) async fn open(
        PgTarget(options): PgTarget,
        limits: Limits,
        create: bool,
    ) -> Result<Postgres, StoreError> {
        let retired = Retired::default();
        let (before_use, after_use) = (retired.clone(), retired.clone());
        let connecting = retired.clone();
        let pool = PgPoolOptions::new()
            .max_connections(limits.connections)
            .max_lifetime(limits.lifetime)
            .acquire_timeout(limits.connection_wait)
            .test_before_acquire(false)
            // Once for each connection, not for each call.
            .after_connect(move |conn, _| {
                let retired = connecting.clone();
                Box::pin(async move { usable(conn, &retired).await })
            })
            .before_acquire(move |conn, meta| {
                let retired = before_use.clone();
                Box::pin(async move {
                    if retired.covers(meta.age) {
                        return Ok(false);
                    }
                    if meta.idle_for <= limits.idle_before_ping {
                        return Ok(true);
                    }
                    // An error closes the connection, and another is taken.
                    let answered = timeout(limits.ping, conn.ping()).await;
                    let answered = answered.map_err(|late| sqlx::Error::Io(late.into()))?;
                    answered.inspect_err(|error| {
                        if server_left(error) {
                            retired.all();
                        }
                    })?;
                    Ok(true)
                })
            })
            .after_release(move |_, meta| {
                let keep = !after_use.covers(meta.age);
                Box::pin(async move { Ok(keep) })
            })
            .connect_lazy_with(session(options, limits));
        let why = Why::new(retired.clone());
        let mut conn = acquire(&pool, &why, limits.connection_wait).await?;
        if !create {
            let Ok(present) = timeout(limits.call, schema::present(&mut conn)).await else {
                // It may be busy or dead: closed, never used again.
                conn.close_on_drop();
                return Err(StoreError::Unavailable(Cause::TimedOut));
            };
            if !present? {
                return Err(StoreError::NoTables);
            }
        }
        // The steps set no statement limit of their own, and a server that
        // stops answering would otherwise be waited for without end.
        match timeout(limits.schema, schema::migrate(&mut conn)).await {
            Ok(done) => done?,
            Err(_) => {
                // Closed, so that the server rolls the steps back.
                conn.close_on_drop();
                return Err(StoreError::SchemaTimedOut);
            }
        }
        give_back(conn, limits.ping);
        Ok(Postgres {
            pool,
            limits,
            why,
            retired,
        })
    }

    /// Runs `work` on a connection, within the time a call may take.
    pub(super) async fn run<T: Send + 'static>(
        &self,
        work: impl for<'c> FnOnce(&'c mut PgConnection) -> BoxFuture<'c, Result<T, StoreError>>
        + Send
        + 'static,
    ) -> Result<T, StoreError> {
        let late = StoreError::Unavailable(Cause::TimedOut);
        self.run_within(self.limits.call, late, work).await
    }

    /// The limits of this store's connections and calls.
    pub(super) fn limits(&self) -> Limits {
        self.limits
    }

    /// `run` with another time for the call, and `late` for work that does
    /// not end in it. It runs in a task of its own, so that a caller who
    /// leaves does not cut it off and leave a busy connection behind.
    pub(super) async fn run_within<T: Send + 'static>(
        &self,
        within: Duration,
        late: StoreError,
        work: impl for<'c> FnOnce(&'c mut PgConnection) -> BoxFuture<'c, Result<T, StoreError>>
        + Send
        + 'static,
    ) -> Result<T, StoreError> {
        let (pool, why, limits) = (self.pool.clone(), self.why.clone(), self.limits);
        let retired = self.retired.clone();
        let call = async move {
            let deadline = Instant::now() + within;
            let acquired = timeout_at(deadline, acquire(&pool, &why, limits.connection_wait)).await;
            let mut conn = acquired.map_err(|_| StoreError::Unavailable(Cause::TimedOut))??;
            let done = timeout_at(deadline, work(&mut conn)).await;
            match done {
                Ok(result) => {
                    // Before it is given back, so that it is closed too.
                    if result.as_ref().is_err_and(retires) {
                        retired.all();
                    }
                    give_back(conn, limits.ping);
                    result
                }
                // It may be busy or dead: closed, never used again.
                Err(_) => {
                    conn.close_on_drop();
                    Err(late)
                }
            }
        };
        tokio::spawn(call)
            .await
            .unwrap_or_else(|error| match error.is_panic() {
                true => Err(StoreError::Panicked),
                false => Err(StoreError::Cancelled),
            })
    }
}

/// Whether `error` says that the server is no longer the one to use: it takes
/// no writes, or it is shutting down or starting.
fn retires(error: &StoreError) -> bool {
    match error {
        StoreError::Postgres(error) => server_left(error),
        StoreError::Unavailable(cause) => *cause == Cause::ShuttingDown,
        _ => false,
    }
}

/// Refuses a server that takes no writes: a standby, or one set read-only. What
/// it reads may be out of date, such as a key that has since been disabled, so
/// the connections there already are given up too.
pub(super) async fn usable(conn: &mut PgConnection, retired: &Retired) -> Result<(), sqlx::Error> {
    let refused: bool = sqlx::query_scalar(
        "SELECT pg_is_in_recovery() OR current_setting('transaction_read_only')::boolean",
    )
    .fetch_one(conn)
    .await?;
    if refused {
        retired.all();
        return Err(sqlx::Error::Configuration(Box::new(errors::NoWrites)));
    }
    Ok(())
}

#[cfg(test)]
impl Postgres {
    /// How many connections are in the pool and not in use.
    pub(super) fn idle(&self) -> usize {
        self.pool.num_idle()
    }
}

/// A connection of the pool, or why none could be had.
async fn acquire(
    pool: &PgPool,
    why: &Why,
    within: Duration,
) -> Result<PoolConnection<sqlx::Postgres>, StoreError> {
    match pool.acquire().await {
        Err(sqlx::Error::PoolTimedOut) => Err(why.ask(pool, within).await),
        acquired => Ok(acquired?),
    }
}

/// The options of the pool's connections.
fn session(options: PgConnectOptions, limits: Limits) -> PgConnectOptions {
    let statement = limits.statement.as_millis().to_string();
    let idle = limits.idle_in_transaction.as_millis().to_string();
    options
        .options([
            ("statement_timeout", statement),
            ("idle_in_transaction_session_timeout", idle),
        ])
        .disable_statement_logging()
}

/// What dropping the connection would do, given up after `within`. sqlx pings
/// a returned connection with no limit, holding its place in the pool while it
/// does.
fn give_back(mut conn: PoolConnection<sqlx::Postgres>, within: Duration) {
    let returning = conn.return_to_pool();
    tokio::spawn(async move {
        // Giving up drops the connection, which frees its place.
        let _ = timeout(within, returning).await;
    });
}

/// A transaction in which a statement sees what was committed while it waited
/// for a lock, whatever the server's default is.
pub(super) async fn begin(
    conn: &mut PgConnection,
) -> Result<Transaction<'_, sqlx::Postgres>, StoreError> {
    let tx = conn
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await?;
    Ok(tx)
}
