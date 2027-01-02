//! The database of one test: SQLite in the test's home, or, when
//! `TORII_TEST_DATABASE_URL` is set, a schema of its own on that PostgreSQL
//! server. Also used by the tests inside the library.
#![allow(dead_code)] // each test binary uses its own part

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::types::Value;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions, PgRow};
use sqlx::{AssertSqlSafe, ConnectOptions, Row, TypeInfo, ValueRef};
use tempfile::TempDir;
use torii::store::{PgTarget, Store};

const URL_VARIABLE: &str = "TORII_TEST_DATABASE_URL";
const MAX_CONNECTIONS: u32 = 3;

pub struct TestDb {
    file: PathBuf,
    server: Option<Server>,
    /// The home of a test that has no other use for one.
    _home: Option<TempDir>,
}

/// A schema of a PostgreSQL server.
struct Server {
    schema: String,
    url: String,
    options: PgConnectOptions,
    pool: PgPool,
}

/// A role of the server that one test signs in as, so that what is set on it
/// touches no other test.
pub struct Role {
    name: String,
    url: String,
    options: PgConnectOptions,
    admin: PgPool,
}

impl Role {
    pub fn target(&self) -> PgTarget {
        PgTarget::from_options(self.options.clone())
    }

    /// What `torii serve` is given to sign in as this role.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Whether the sessions that sign in from now on take no writes, as those
    /// of a server that has become a standby.
    pub async fn set_read_only(&self, read_only: bool) {
        let setting = if read_only { "on" } else { "off" };
        let sql = format!(
            "ALTER ROLE {} SET default_transaction_read_only = {setting}",
            self.name
        );
        let statement = sqlx::raw_sql(AssertSqlSafe(sql));
        statement.execute(&self.admin).await.unwrap();
    }
}

/// Holds the ledger against writers until released.
pub enum Held {
    File(rusqlite::Connection),
    Server(sqlx::Transaction<'static, sqlx::Postgres>),
}

impl Held {
    /// Runs statements as the holder, on a server only.
    pub async fn execute(&mut self, sql: &str) {
        let Held::Server(lock) = self else {
            panic!("not a server");
        };
        let sql = AssertSqlSafe(sql.to_string());
        sqlx::raw_sql(sql).execute(&mut **lock).await.unwrap();
    }

    /// Lets go and keeps what the holder did, on a server only.
    pub async fn commit(self) {
        let Held::Server(lock) = self else {
            panic!("not a server");
        };
        lock.commit().await.unwrap();
    }

    pub async fn release(self) {
        match self {
            Held::File(conn) => conn.execute_batch("ROLLBACK").unwrap(),
            Held::Server(lock) => lock.rollback().await.unwrap(),
        }
    }
}

/// One value of a row. A boolean reads as `Int`.
#[derive(Debug, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Bytes(Vec<u8>),
}

impl Cell {
    pub fn int(&self) -> Option<i64> {
        match self {
            Cell::Null => None,
            Cell::Int(value) => Some(*value),
            other => panic!("not an integer: {other:?}"),
        }
    }

    pub fn real(&self) -> Option<f64> {
        match self {
            Cell::Null => None,
            Cell::Real(value) => Some(*value),
            other => panic!("not a real number: {other:?}"),
        }
    }

    pub fn text(&self) -> Option<String> {
        match self {
            Cell::Null => None,
            Cell::Text(value) => Some(value.clone()),
            other => panic!("not text: {other:?}"),
        }
    }
}

impl TestDb {
    pub async fn new(home: &Path) -> TestDb {
        let server = match std::env::var(URL_VARIABLE) {
            Ok(url) if !url.is_empty() => Some(Server::with_new_schema(&url).await),
            _ => None,
        };
        TestDb {
            server,
            ..TestDb::sqlite(home)
        }
    }

    /// SQLite in `home`, whatever the other tests use.
    pub fn sqlite(home: &Path) -> TestDb {
        TestDb {
            file: home.join("gateway.db"),
            server: None,
            _home: None,
        }
    }

    /// `new` in a home that lasts as long as this does.
    pub async fn temporary() -> TestDb {
        let home = TempDir::new().unwrap();
        let db = TestDb::new(home.path()).await;
        TestDb {
            _home: Some(home),
            ..db
        }
    }

    /// A second handle on the same database, which must not outlive this one.
    pub fn same(&self) -> TestDb {
        TestDb {
            file: self.file.clone(),
            server: self.server.as_ref().map(Server::same),
            _home: None,
        }
    }

    pub async fn store(&self) -> Store {
        let store = match self.target() {
            Some(target) => Store::connect(target).await,
            None => Store::open(&self.file).await,
        };
        store.unwrap()
    }

    pub fn is_postgres(&self) -> bool {
        self.server.is_some()
    }

    pub fn target(&self) -> Option<PgTarget> {
        let server = self.server.as_ref()?;
        Some(PgTarget::from_options(server.options.clone()))
    }

    /// The host and port of the server, when there is one.
    pub fn server_address(&self) -> Option<(String, u16)> {
        let options = &self.server.as_ref()?.options;
        Some((options.get_host().to_string(), options.get_port()))
    }

    /// The same database and schema, reached at another host and port.
    pub fn target_through(&self, address: SocketAddr) -> Option<PgTarget> {
        let options = self.server.as_ref()?.options.clone();
        let options = options.host(&address.ip().to_string()).port(address.port());
        Some(PgTarget::from_options(options))
    }

    /// A new role that may use this database's schema, on a server only.
    pub async fn role(&self) -> Option<Role> {
        let server = self.server.as_ref()?;
        let schema = &server.schema;
        let name = format!("r_{:032x}", rand::random::<u128>());
        let password = format!("{:032x}", rand::random::<u128>());
        let sql = format!(
            "CREATE ROLE {name} LOGIN PASSWORD '{password}';
             GRANT ALL ON SCHEMA {schema} TO {name}"
        );
        let statement = sqlx::raw_sql(AssertSqlSafe(sql));
        statement.execute(&server.pool).await.unwrap();
        let mut url = url::Url::parse(&server.url).unwrap();
        url.set_username(&name).unwrap();
        url.set_password(Some(&password)).unwrap();
        Some(Role {
            options: server.options.clone().username(&name).password(&password),
            url: url.to_string(),
            admin: server.pool.clone(),
            name,
        })
    }

    /// What a spawned `torii serve` needs to use this database.
    pub fn envs(&self) -> Vec<(&'static str, String)> {
        let url = self.server.iter().map(|server| server.url.clone());
        url.map(|url| ("TORII_DATABASE_URL", url)).collect()
    }

    /// Keeps usage rows from being stored; the ledger can still be read.
    pub async fn hold_ledger(&self) -> Held {
        let Some(server) = &self.server else {
            let conn = self.connection();
            conn.execute_batch("BEGIN IMMEDIATE").unwrap();
            return Held::File(conn);
        };
        let mut lock = server.pool.begin().await.unwrap();
        sqlx::raw_sql("LOCK TABLE ledger IN EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await
            .unwrap();
        Held::Server(lock)
    }

    /// Keeps the accounts from being read, on a server only: SQLite in WAL
    /// mode does not hold readers back.
    pub async fn hold_accounts(&self) -> Held {
        let server = self.server.as_ref().expect("a server");
        let mut lock = server.pool.begin().await.unwrap();
        sqlx::raw_sql("LOCK TABLE accounts IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await
            .unwrap();
        Held::Server(lock)
    }

    /// Keeps `table` from being written to, on a server only; it can be read.
    pub async fn hold_writes(&self, table: &str) -> Held {
        let server = self.server.as_ref().expect("a server");
        let mut lock = server.pool.begin().await.unwrap();
        let sql = AssertSqlSafe(format!("LOCK TABLE {table} IN EXCLUSIVE MODE"));
        sqlx::raw_sql(sql).execute(&mut *lock).await.unwrap();
        Held::Server(lock)
    }

    /// Holds the row a statement names against writers, on a server only; the
    /// rows of the table can still be read. The statement is given whole, a
    /// `SELECT ... FOR UPDATE` of the row.
    pub async fn hold_row(&self, select: &str) -> Held {
        let server = self.server.as_ref().expect("a server");
        let mut lock = server.pool.begin().await.unwrap();
        let sql = AssertSqlSafe(select.to_string());
        sqlx::raw_sql(sql).execute(&mut *lock).await.unwrap();
        Held::Server(lock)
    }

    /// Waits until `count` statements wait for a lock on this schema's `table`.
    pub async fn until_waiting(&self, table: &str, count: i64) {
        let sql = format!(
            "SELECT COUNT(*) FROM pg_locks
             WHERE NOT granted AND relation = '{table}'::regclass"
        );
        let waited = tokio::time::timeout(Duration::from_secs(30), async {
            while self.rows(&sql).await[0][0].int() < Some(count) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        waited.await.expect("nothing waits");
    }

    /// Runs one or more statements, in the words of the database in use.
    pub async fn execute(&self, sqlite: &str, postgres: &str) {
        match &self.server {
            Some(server) => {
                let sql = AssertSqlSafe(postgres.to_string());
                sqlx::raw_sql(sql).execute(&server.pool).await.unwrap();
            }
            None => self.connection().execute_batch(sqlite).unwrap(),
        }
    }

    pub async fn rows(&self, sql: &str) -> Vec<Vec<Cell>> {
        match &self.server {
            Some(server) => {
                let query = sqlx::query(AssertSqlSafe(sql.to_string()));
                let rows = query.fetch_all(&server.pool).await.unwrap();
                rows.iter()
                    .map(|row| (0..row.len()).map(|i| server_cell(row, i)).collect())
                    .collect()
            }
            None => {
                let conn = self.connection();
                let mut statement = conn.prepare(sql).unwrap();
                let columns = statement.column_count();
                let rows = statement.query_map([], |row| {
                    (0..columns).map(|i| row.get(i).map(file_cell)).collect()
                });
                rows.unwrap().map(Result::unwrap).collect()
            }
        }
    }

    /// Every text and blob value of every column of every table.
    pub async fn every_text_and_blob(&self) -> Vec<Vec<u8>> {
        let tables = if self.is_postgres() {
            "SELECT tablename FROM pg_tables WHERE schemaname = current_schema()"
        } else {
            "SELECT name FROM sqlite_master WHERE type = 'table'"
        };
        let mut values = Vec::new();
        for table in self.rows(tables).await {
            let table = table[0].text().unwrap();
            let rows = self.rows(&format!("SELECT * FROM {table}")).await;
            for cell in rows.into_iter().flatten() {
                match cell {
                    Cell::Text(text) => values.push(text.into_bytes()),
                    Cell::Bytes(bytes) => values.push(bytes),
                    Cell::Null | Cell::Int(_) | Cell::Real(_) => {}
                }
            }
        }
        values
    }

    fn connection(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(&self.file).unwrap()
    }
}

impl Server {
    fn same(&self) -> Server {
        Server {
            schema: self.schema.clone(),
            url: self.url.clone(),
            options: self.options.clone(),
            pool: self.pool.clone(),
        }
    }

    async fn with_new_schema(base: &str) -> Server {
        let schema = format!("t_{:032x}", rand::random::<u128>());
        let mut url = url::Url::parse(base).expect("the test database address");
        url.query_pairs_mut()
            .append_pair("options[search_path]", &schema);
        let url = url.to_string();
        let options: PgConnectOptions = url.parse().unwrap();
        let pool = PgPoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .connect_lazy_with(options.clone().disable_statement_logging());
        let create = AssertSqlSafe(format!("CREATE SCHEMA {schema}"));
        sqlx::raw_sql(create).execute(&pool).await.unwrap();
        Server {
            schema,
            url,
            options,
            pool,
        }
    }
}

fn server_cell(row: &PgRow, index: usize) -> Cell {
    let value = row.try_get_raw(index).unwrap();
    if value.is_null() {
        return Cell::Null;
    }
    match value.type_info().name() {
        "INT8" => Cell::Int(row.get(index)),
        "INT4" => Cell::Int(row.get::<i32, _>(index).into()),
        "BOOL" => Cell::Int(row.get::<bool, _>(index).into()),
        "FLOAT8" => Cell::Real(row.get(index)),
        // Keep exact numeric values in wire form for whole-database scans.
        "NUMERIC" => Cell::Bytes(value.as_bytes().unwrap().to_vec()),
        "TEXT" | "NAME" => Cell::Text(row.get(index)),
        "BYTEA" => Cell::Bytes(row.get(index)),
        other => panic!("a column of type {other}"),
    }
}

fn file_cell(value: Value) -> Cell {
    match value {
        Value::Null => Cell::Null,
        Value::Integer(value) => Cell::Int(value),
        Value::Real(value) => Cell::Real(value),
        Value::Text(value) => Cell::Text(value),
        Value::Blob(value) => Cell::Bytes(value),
    }
}
