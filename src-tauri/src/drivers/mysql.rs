use crate::driver::DbDriver;
use crate::drivers::common::tls::ensure_ring_provider;
use crate::drivers::common::{
    clamp_max_rows, normalize_sql_for_guard, parse_connect_timeout, require_host, secret_refs,
};
use crate::error::DbError;
use crate::types::{
    ColumnInfo, ConnectionProfile, DbKind, EntityKind, EntityRef, EntitySchema, IndexInfo,
    PageRequest, ResultKind, ResultSet, TlsMode, Value,
};
use async_trait::async_trait;
use futures_util::StreamExt;
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::Queryable;
use mysql_async::{
    Column, Conn, DriverError, Error as MysqlError, Opts, OptsBuilder, Row as MysqlRow, SslOpts,
    Value as MysqlValue,
};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const DEFAULT_MYSQL_PORT: u16 = 3306;
const SYSTEM_DATABASES: &[&str] = &["information_schema", "performance_schema", "mysql", "sys"];

/// Native pure-Rust MySQL driver backed by `mysql_async` + `rustls` (`ring`).
pub struct MysqlDriver {
    conn: Mutex<Option<Conn>>,
    connection_id: u64,
    cancel_opts: Opts,
    connect_timeout: Duration,
    default_database: Option<String>,
    read_only: bool,
    known_secrets: Arc<Vec<String>>,
}

impl MysqlDriver {
    /// Connects to a MySQL server using pure-Rust `mysql_async` and `rustls`.
    pub async fn connect(profile: &ConnectionProfile) -> Result<Self, DbError> {
        let secrets_owned: Vec<String> = profile
            .known_secrets()
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        let secrets_arc = Arc::new(secrets_owned);
        let refs = secret_refs(&secrets_arc);

        let host = require_host(profile, &refs)?;
        let port = profile.port.unwrap_or(DEFAULT_MYSQL_PORT);
        let connect_timeout = parse_connect_timeout(profile, &refs)?;
        let default_database = profile
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let (mut conn, active_opts) = match profile.tls {
            TlsMode::Disabled => {
                let opts = build_opts(profile, &host, port, None);
                let conn = dial_mysql(opts.clone(), &host, port, connect_timeout, &refs).await?;
                (conn, opts)
            }
            TlsMode::Prefer => {
                ensure_ring_provider();
                let tls_ssl = SslOpts::default()
                    .with_danger_accept_invalid_certs(true)
                    .with_danger_skip_domain_validation(true);
                let tls_opts = build_opts(profile, &host, port, Some(tls_ssl));
                match dial_mysql_raw(tls_opts.clone(), &host, port, connect_timeout, &refs).await {
                    Ok(conn) => (conn, tls_opts),
                    Err(MysqlDialError::Driver(MysqlError::Driver(
                        DriverError::NoClientSslFlagFromServer,
                    ))) => {
                        let plain_opts = build_opts(profile, &host, port, None);
                        let conn =
                            dial_mysql(plain_opts.clone(), &host, port, connect_timeout, &refs)
                                .await?;
                        (conn, plain_opts)
                    }
                    Err(MysqlDialError::Driver(e)) => return Err(map_mysql_error(&e, true, &refs)),
                    Err(MysqlDialError::Timeout(e)) => return Err(e),
                }
            }
            TlsMode::Require => {
                ensure_ring_provider();
                let ssl = SslOpts::default()
                    .with_danger_accept_invalid_certs(true)
                    .with_danger_skip_domain_validation(true);
                let opts = build_opts(profile, &host, port, Some(ssl));
                let conn = dial_mysql(opts.clone(), &host, port, connect_timeout, &refs).await?;
                (conn, opts)
            }
            TlsMode::VerifyCa => {
                ensure_ring_provider();
                let ssl = SslOpts::default().with_danger_skip_domain_validation(true);
                let opts = build_opts(profile, &host, port, Some(ssl));
                let conn = dial_mysql(opts.clone(), &host, port, connect_timeout, &refs).await?;
                (conn, opts)
            }
            TlsMode::VerifyFull => {
                ensure_ring_provider();
                let ssl = SslOpts::default();
                let opts = build_opts(profile, &host, port, Some(ssl));
                let conn = dial_mysql(opts.clone(), &host, port, connect_timeout, &refs).await?;
                (conn, opts)
            }
        };

        let connection_id: u64 = conn
            .query_first("SELECT CONNECTION_ID()")
            .await
            .map_err(|e| map_mysql_error(&e, false, &refs))?
            .unwrap_or(0);

        if profile.read_only {
            if let Err(e) = conn.query_drop("SET SESSION transaction_read_only = 1").await {
                let _ = conn.disconnect().await;
                return Err(map_mysql_error(&e, false, &refs));
            }
        }

        Ok(Self {
            conn: Mutex::new(Some(conn)),
            connection_id,
            cancel_opts: active_opts,
            connect_timeout,
            default_database,
            read_only: profile.read_only,
            known_secrets: secrets_arc,
        })
    }

    fn secrets(&self) -> Vec<&str> {
        secret_refs(&self.known_secrets)
    }

    async fn lock_conn(&self) -> Result<tokio::sync::MutexGuard<'_, Option<Conn>>, DbError> {
        let guard = self.conn.lock().await;
        if guard.is_none() {
            let refs = self.secrets();
            return Err(DbError::connection_failed("connection closed", &refs));
        }
        Ok(guard)
    }

    async fn resolve_database(
        &self,
        conn: &mut Conn,
        database: Option<&str>,
        secrets: &[&str],
    ) -> Result<String, DbError> {
        if let Some(db) = database.map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(db.to_string());
        }
        if let Some(db) = self.default_database.as_deref() {
            return Ok(db.to_string());
        }
        let current: Option<Option<String>> = conn
            .query_first("SELECT DATABASE()")
            .await
            .map_err(|e| map_mysql_error(&e, false, secrets))?;
        current
            .flatten()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                DbError::invalid_config(
                    "MySQL operation requires a database name (none selected on connection)",
                    secrets,
                )
            })
    }
}

#[async_trait]
impl DbDriver for MysqlDriver {
    fn kind(&self) -> DbKind {
        DbKind::Mysql
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    async fn ping(&self) -> Result<(), DbError> {
        let refs = self.secrets();
        let mut guard = self.lock_conn().await?;
        let conn = guard.as_mut().expect("checked");
        let _: Option<i64> = conn
            .query_first("SELECT 1")
            .await
            .map_err(|e| map_mysql_error(&e, false, &refs))?;
        Ok(())
    }

    async fn close(&self) -> Result<(), DbError> {
        let mut guard = self.conn.lock().await;
        if let Some(conn) = guard.take() {
            let _ = conn.disconnect().await;
        }
        Ok(())
    }

    async fn list_databases(&self) -> Result<Vec<String>, DbError> {
        let refs = self.secrets();
        let mut guard = self.lock_conn().await?;
        let conn = guard.as_mut().expect("checked");

        let rows: Vec<String> = conn
            .query("SHOW DATABASES")
            .await
            .map_err(|e| map_mysql_error(&e, false, &refs))?;

        let mut dbs: Vec<String> = rows
            .into_iter()
            .filter(|name| {
                !SYSTEM_DATABASES
                    .iter()
                    .any(|sys| sys.eq_ignore_ascii_case(name))
            })
            .collect();
        dbs.sort();
        Ok(dbs)
    }

    async fn list_schemas(&self, _database: Option<&str>) -> Result<Vec<String>, DbError> {
        let _guard = self.lock_conn().await?;
        Ok(Vec::new())
    }

    async fn list_entities(
        &self,
        database: Option<&str>,
        _schema: Option<&str>,
    ) -> Result<Vec<EntityRef>, DbError> {
        let refs = self.secrets();
        let mut guard = self.lock_conn().await?;
        let conn = guard.as_mut().expect("checked");

        let db_name = self.resolve_database(conn, database, &refs).await?;
        let rows: Vec<(String, String)> = conn
            .exec(
                "SELECT table_name, table_type \
                 FROM information_schema.tables \
                 WHERE table_schema = ? \
                   AND table_type IN ('BASE TABLE', 'VIEW') \
                 ORDER BY table_type, table_name",
                (&db_name,),
            )
            .await
            .map_err(|e| map_mysql_error(&e, false, &refs))?;

        let entities = rows
            .into_iter()
            .map(|(name, table_type)| {
                let kind = if table_type.eq_ignore_ascii_case("VIEW") {
                    EntityKind::View
                } else {
                    EntityKind::Table
                };
                EntityRef {
                    database: Some(db_name.clone()),
                    schema: None,
                    name,
                    kind,
                }
            })
            .collect();

        Ok(entities)
    }

    async fn describe(&self, entity: &EntityRef) -> Result<EntitySchema, DbError> {
        let refs = self.secrets();
        let mut guard = self.lock_conn().await?;
        let conn = guard.as_mut().expect("checked");

        let db_name = self
            .resolve_database(conn, entity.database.as_deref(), &refs)
            .await?;
        let table_name = entity.name.as_str();

        let (entity_kind, row_count_estimate) =
            lookup_entity_meta(conn, &db_name, table_name, &refs).await?;

        // 1. Columns from information_schema.columns.
        let col_rows: Vec<(String, String, String, Option<String>)> = conn
            .exec(
                "SELECT column_name, column_type, is_nullable, column_default \
                 FROM information_schema.columns \
                 WHERE table_schema = ? AND table_name = ? \
                 ORDER BY ordinal_position",
                (&db_name, table_name),
            )
            .await
            .map_err(|e| map_mysql_error(&e, false, &refs))?;

        // 2. Indexes & primary key from information_schema.statistics.
        let stat_rows: Vec<(String, i64, String)> = conn
            .exec(
                "SELECT index_name, non_unique, column_name \
                 FROM information_schema.statistics \
                 WHERE table_schema = ? AND table_name = ? \
                 ORDER BY index_name, seq_in_index",
                (&db_name, table_name),
            )
            .await
            .map_err(|e| map_mysql_error(&e, false, &refs))?;

        let mut idx_map: BTreeMap<String, (bool, bool, Vec<String>)> = BTreeMap::new();
        for (idx_name, non_unique, col_name) in stat_rows {
            let is_primary = idx_name.eq_ignore_ascii_case("PRIMARY");
            let is_unique = non_unique == 0;
            let entry = idx_map
                .entry(idx_name)
                .or_insert_with(|| (is_unique, is_primary, Vec::new()));
            entry.2.push(col_name);
        }

        let mut primary_key: Vec<String> = Vec::new();
        let mut indexes: Vec<IndexInfo> = Vec::with_capacity(idx_map.len());
        for (name, (is_unique, is_primary, cols)) in idx_map {
            if is_primary {
                primary_key = cols.clone();
            }
            indexes.push(IndexInfo {
                name,
                columns: cols,
                is_unique,
                is_primary,
            });
        }

        let pk_set: HashSet<&str> = primary_key.iter().map(String::as_str).collect();
        let columns: Vec<ColumnInfo> = col_rows
            .into_iter()
            .map(|(name, data_type, is_nullable, default_value)| {
                let is_primary_key = pk_set.contains(name.as_str());
                ColumnInfo {
                    name,
                    data_type,
                    nullable: is_nullable.eq_ignore_ascii_case("YES"),
                    is_primary_key,
                    default_value,
                }
            })
            .collect();

        Ok(EntitySchema {
            entity: EntityRef {
                database: Some(db_name),
                schema: None,
                name: entity.name.clone(),
                kind: entity_kind,
            },
            columns,
            indexes,
            primary_key,
            row_count_estimate,
        })
    }

    async fn fetch(&self, entity: &EntityRef, page: PageRequest) -> Result<ResultSet, DbError> {
        let refs = self.secrets();
        let mut guard = self.lock_conn().await?;
        let conn = guard.as_mut().expect("checked");

        let start = Instant::now();
        let db_name = self
            .resolve_database(conn, entity.database.as_deref(), &refs)
            .await?;
        let table_name = entity.name.as_str();

        let _ = lookup_entity_meta(conn, &db_name, table_name, &refs).await?;

        let page_size = page.clamped_page_size() as usize;
        let fetch_limit = (page_size as u64).saturating_add(1);
        let offset = page.offset();

        let sql = format!(
            "SELECT * FROM {}.{} LIMIT ? OFFSET ?",
            quote_ident(&db_name),
            quote_ident(table_name)
        );
        let result = conn
            .exec_iter(&sql, (fetch_limit, offset))
            .await
            .map_err(|e| map_mysql_error(&e, false, &refs))?;

        let col_meta: Vec<Column> = result.columns_ref().to_vec();
        let columns: Vec<String> = col_meta
            .iter()
            .map(|c| c.name_str().into_owned())
            .collect();

        let (rows, has_more) = collect_result_rows(result, &col_meta, page_size, &refs).await?;
        let row_count = rows.len();

        Ok(ResultSet {
            kind: ResultKind::Tabular,
            columns,
            rows,
            documents: Vec::new(),
            row_count,
            affected_rows: None,
            total_count: None,
            has_more,
            elapsed_ms: start.elapsed().as_millis() as u64,
        })
    }

    async fn execute(&self, query: &str, max_rows: Option<u32>) -> Result<ResultSet, DbError> {
        let refs = self.secrets();
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Err(DbError::query_failed("query must not be empty", &refs));
        }

        if self.read_only && attempts_mysql_read_only_bypass(trimmed) {
            return Err(DbError::read_only_violation(
                "modifying read-only transaction mode is blocked on a read-only connection",
                &refs,
            ));
        }

        let limit = clamp_max_rows(max_rows);
        let mut guard = self.lock_conn().await?;
        let conn = guard.as_mut().expect("checked");

        let start = Instant::now();
        let result = conn
            .query_iter(trimmed)
            .await
            .map_err(|e| map_mysql_error(&e, false, &refs))?;

        let col_meta: Vec<Column> = result.columns_ref().to_vec();
        if !col_meta.is_empty() {
            let columns: Vec<String> = col_meta
                .iter()
                .map(|c| c.name_str().into_owned())
                .collect();
            let (rows, has_more) =
                collect_result_rows(result, &col_meta, limit, &refs).await?;
            let row_count = rows.len();

            Ok(ResultSet {
                kind: ResultKind::Tabular,
                columns,
                rows,
                documents: Vec::new(),
                row_count,
                affected_rows: None,
                total_count: None,
                has_more,
                elapsed_ms: start.elapsed().as_millis() as u64,
            })
        } else {
            let affected = result.affected_rows();
            result
                .drop_result()
                .await
                .map_err(|e| map_mysql_error(&e, false, &refs))?;

            Ok(ResultSet {
                kind: ResultKind::Affected,
                columns: Vec::new(),
                rows: Vec::new(),
                documents: Vec::new(),
                row_count: 0,
                affected_rows: Some(affected),
                total_count: None,
                has_more: false,
                elapsed_ms: start.elapsed().as_millis() as u64,
            })
        }
    }

    async fn cancel(&self) -> Result<(), DbError> {
        if self.connection_id == 0 {
            return Ok(());
        }
        let refs = self.secrets();
        // Open an independent control connection so cancel() never blocks on `self.conn`.
        let mut ctrl = tokio::time::timeout(
            self.connect_timeout,
            Conn::new(self.cancel_opts.clone()),
        )
        .await
        .map_err(|_| DbError::connection_failed("timed out opening MySQL cancel connection", &refs))?
        .map_err(|e| map_mysql_error(&e, true, &refs))?;

        let kill_sql = format!("KILL QUERY {}", self.connection_id);
        let kill_res = ctrl.query_drop(kill_sql).await;
        let _ = ctrl.disconnect().await;

        match kill_res {
            Ok(()) => Ok(()),
            // Error 1094 = Unknown thread id (already closed/finished).
            Err(MysqlError::Server(ref s)) if s.code == 1094 => Ok(()),
            Err(e) => Err(map_mysql_error(&e, false, &refs)),
        }
    }
}

enum MysqlDialError {
    Driver(MysqlError),
    Timeout(DbError),
}

fn build_opts(
    profile: &ConnectionProfile,
    host: &str,
    port: u16,
    ssl_opts: Option<SslOpts>,
) -> Opts {
    let mut builder = OptsBuilder::default()
        .ip_or_hostname(host)
        .tcp_port(port)
        .ssl_opts(ssl_opts);

    if let Some(user) = profile
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        builder = builder.user(Some(user));
    }
    if let Some(pw) = profile.password.as_deref() {
        builder = builder.pass(Some(pw));
    }
    if let Some(db) = profile
        .database
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        builder = builder.db_name(Some(db));
    }

    Opts::from(builder)
}

async fn dial_mysql_raw(
    opts: Opts,
    host: &str,
    port: u16,
    connect_timeout: Duration,
    secrets: &[&str],
) -> Result<Conn, MysqlDialError> {
    tokio::time::timeout(connect_timeout, Conn::new(opts))
        .await
        .map_err(|_| {
            MysqlDialError::Timeout(DbError::connection_failed(
                format!(
                    "timed out connecting to MySQL at {host}:{port} after {}s",
                    connect_timeout.as_secs()
                ),
                secrets,
            ))
        })?
        .map_err(MysqlDialError::Driver)
}

async fn dial_mysql(
    opts: Opts,
    host: &str,
    port: u16,
    connect_timeout: Duration,
    secrets: &[&str],
) -> Result<Conn, DbError> {
    match dial_mysql_raw(opts, host, port, connect_timeout, secrets).await {
        Ok(conn) => Ok(conn),
        Err(MysqlDialError::Driver(e)) => Err(map_mysql_error(&e, true, secrets)),
        Err(MysqlDialError::Timeout(e)) => Err(e),
    }
}

async fn lookup_entity_meta(
    conn: &mut Conn,
    db_name: &str,
    table_name: &str,
    secrets: &[&str],
) -> Result<(EntityKind, Option<u64>), DbError> {
    let row: Option<(String, Option<u64>)> = conn
        .exec_first(
            "SELECT table_type, table_rows \
             FROM information_schema.tables \
             WHERE table_schema = ? AND table_name = ? \
               AND table_type IN ('BASE TABLE', 'VIEW')",
            (db_name, table_name),
        )
        .await
        .map_err(|e| map_mysql_error(&e, false, secrets))?;

    match row {
        Some((tt, est)) => {
            let kind = if tt.eq_ignore_ascii_case("VIEW") {
                EntityKind::View
            } else {
                EntityKind::Table
            };
            Ok((kind, est))
        }
        None => Err(DbError::not_found(
            format!("table or view '{db_name}.{table_name}' not found"),
            secrets,
        )),
    }
}

async fn collect_result_rows<'a, 't, P: mysql_async::prelude::Protocol + Unpin>(
    mut result: mysql_async::QueryResult<'a, 't, P>,
    columns: &[Column],
    limit: usize,
    secrets: &[&str],
) -> Result<(Vec<Vec<Value>>, bool), DbError> {
    let mut rows = Vec::new();
    let mut has_more = false;

    if let Some(mut stream) = result
        .stream::<MysqlRow>()
        .await
        .map_err(|e| map_mysql_error(&e, false, secrets))?
    {
        while let Some(item) = stream.next().await {
            let row = item.map_err(|e| map_mysql_error(&e, false, secrets))?;
            if rows.len() >= limit {
                has_more = true;
                break;
            }
            rows.push(decode_row(&row, columns));
        }
    }

    // Drain any unread rows so the MySQL wire stream stays synchronized.
    result
        .drop_result()
        .await
        .map_err(|e| map_mysql_error(&e, false, secrets))?;

    Ok((rows, has_more))
}

fn decode_row(row: &MysqlRow, columns: &[Column]) -> Vec<Value> {
    let mut cells = Vec::with_capacity(columns.len());
    for (idx, col) in columns.iter().enumerate() {
        let val = row.as_ref(idx).unwrap_or(&MysqlValue::NULL);
        cells.push(mysql_value_to_value(val, Some(col.column_type()), Some(col.flags())));
    }
    cells
}

/// Converts a `mysql_async::Value` (from binary or text protocol) into our normalized [`Value`].
///
/// Unsigned 64-bit integers greater than `i64::MAX` are preserved as [`Value::String`]
/// so values are never silently truncated.
pub(crate) fn mysql_value_to_value(
    val: &MysqlValue,
    col_type: Option<ColumnType>,
    col_flags: Option<ColumnFlags>,
) -> Value {
    match val {
        MysqlValue::NULL => Value::Null,
        MysqlValue::Int(i) => Value::Int(*i),
        MysqlValue::UInt(u) => match i64::try_from(*u) {
            Ok(i) => Value::Int(i),
            Err(_) => Value::String(u.to_string()),
        },
        MysqlValue::Float(f) => Value::Float(f64::from(*f)),
        MysqlValue::Double(d) => Value::Float(*d),
        MysqlValue::Date(year, month, day, hour, min, sec, micro) => {
            if matches!(col_type, Some(ColumnType::MYSQL_TYPE_DATE))
                || (*hour == 0 && *min == 0 && *sec == 0 && *micro == 0 && col_type == Some(ColumnType::MYSQL_TYPE_NEWDATE))
            {
                Value::String(format!("{year:04}-{month:02}-{day:02}"))
            } else if *micro > 0 {
                Value::String(format!(
                    "{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{micro:06}"
                ))
            } else {
                Value::String(format!(
                    "{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}"
                ))
            }
        }
        MysqlValue::Time(is_neg, days, hours, mins, secs, micro) => {
            let sign = if *is_neg { "-" } else { "" };
            let total_hours = u64::from(*days) * 24 + u64::from(*hours);
            if *micro > 0 {
                Value::String(format!("{sign}{total_hours:02}:{mins:02}:{secs:02}.{micro:06}"))
            } else {
                Value::String(format!("{sign}{total_hours:02}:{mins:02}:{secs:02}"))
            }
        }
        MysqlValue::Bytes(bytes) => decode_mysql_bytes(bytes, col_type, col_flags),
    }
}

fn decode_mysql_bytes(
    bytes: &[u8],
    col_type: Option<ColumnType>,
    col_flags: Option<ColumnFlags>,
) -> Value {
    let flags = col_flags.unwrap_or_else(ColumnFlags::empty);

    if matches!(col_type, Some(ColumnType::MYSQL_TYPE_JSON)) {
        if let Ok(text) = std::str::from_utf8(bytes) {
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(text) {
                return Value::Json(parsed);
            }
            return Value::String(text.to_string());
        }
    }

    if is_binary_column(col_type, flags) {
        return Value::from_bytes(bytes);
    }

    // Text-protocol numeric parsing so `execute()` returns typed ints/floats consistently.
    if let Ok(text) = std::str::from_utf8(bytes) {
        if let Some(ct) = col_type {
            match ct {
                ColumnType::MYSQL_TYPE_TINY
                | ColumnType::MYSQL_TYPE_SHORT
                | ColumnType::MYSQL_TYPE_INT24
                | ColumnType::MYSQL_TYPE_LONG
                | ColumnType::MYSQL_TYPE_LONGLONG => {
                    if flags.contains(ColumnFlags::UNSIGNED_FLAG) {
                        if let Ok(u) = text.parse::<u64>() {
                            return match i64::try_from(u) {
                                Ok(i) => Value::Int(i),
                                Err(_) => Value::String(u.to_string()),
                            };
                        }
                    } else if let Ok(i) = text.parse::<i64>() {
                        return Value::Int(i);
                    }
                }
                ColumnType::MYSQL_TYPE_FLOAT | ColumnType::MYSQL_TYPE_DOUBLE => {
                    if let Ok(f) = text.parse::<f64>() {
                        return Value::Float(f);
                    }
                }
                _ => {}
            }
        }
        Value::String(text.to_string())
    } else {
        Value::from_bytes(bytes)
    }
}

fn is_binary_column(col_type: Option<ColumnType>, flags: ColumnFlags) -> bool {
    match col_type {
        Some(ColumnType::MYSQL_TYPE_BIT | ColumnType::MYSQL_TYPE_GEOMETRY) => true,
        Some(
            ColumnType::MYSQL_TYPE_TINY_BLOB
            | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
            | ColumnType::MYSQL_TYPE_LONG_BLOB
            | ColumnType::MYSQL_TYPE_BLOB
            | ColumnType::MYSQL_TYPE_STRING
            | ColumnType::MYSQL_TYPE_VAR_STRING
            | ColumnType::MYSQL_TYPE_VARCHAR,
        ) => flags.contains(ColumnFlags::BINARY_FLAG),
        None => flags.contains(ColumnFlags::BINARY_FLAG),
        _ => false,
    }
}

/// Safely quotes a MySQL identifier by doubling embedded backticks.
pub(crate) fn quote_ident(ident: &str) -> String {
    format!("`{}`", ident.replace('`', "``"))
}

/// Detects attempts to disable MySQL's session/transaction read-only enforcement.
pub(crate) fn attempts_mysql_read_only_bypass(sql: &str) -> bool {
    let norm = normalize_sql_for_guard(sql);
    if norm.is_empty() {
        return false;
    }

    if (norm.contains("transaction_read_only") || norm.contains("tx_read_only"))
        && (norm.contains("set ") || norm.contains("set\t"))
    {
        return true;
    }

    if norm.contains("transaction") && norm.contains("read write") {
        return true;
    }

    if (norm.starts_with("begin") || norm.contains("; begin")) && norm.contains("read write") {
        return true;
    }

    false
}

fn map_mysql_error(err: &MysqlError, during_connect: bool, secrets: &[&str]) -> DbError {
    match err {
        MysqlError::Server(server_err) => match server_err.code {
            1045 | 1044 | 1698 => DbError::authentication_failed(server_err.to_string(), secrets),
            1792 | 1290 => DbError::read_only_violation(server_err.to_string(), secrets),
            1317 => DbError::cancelled(),
            _ => DbError::query_failed(server_err.to_string(), secrets),
        },
        MysqlError::Io(io_err) => DbError::connection_failed(io_err.to_string(), secrets),
        MysqlError::Driver(DriverError::ConnectionClosed) => {
            DbError::connection_failed("connection closed", secrets)
        }
        other => {
            if during_connect {
                DbError::connection_failed(other.to_string(), secrets)
            } else {
                DbError::query_failed(other.to_string(), secrets)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{connect, test_connection};
    use crate::drivers::common::test_support::unused_localhost_port;

    fn mysql_profile(
        host: Option<&str>,
        port: Option<u16>,
        password: Option<&str>,
    ) -> ConnectionProfile {
        let mut options = BTreeMap::new();
        options.insert("connect_timeout_secs".to_string(), "2".to_string());
        ConnectionProfile {
            id: "mysql-test".to_string(),
            name: "MySQL Test".to_string(),
            kind: DbKind::Mysql,
            host: host.map(ToOwned::to_owned),
            port,
            database: Some("dbtest".to_string()),
            file_path: None,
            username: Some("root".to_string()),
            password: password.map(ToOwned::to_owned),
            read_only: true,
            tls: TlsMode::Disabled,
            options,
        }
    }

    // ---- Tier 1: Always-run offline & socket-failure tests ----

    #[tokio::test]
    async fn tier1_empty_host_returns_invalid_config() {
        for host in [None, Some(""), Some("   ")] {
            let profile = mysql_profile(host, Some(3306), None);
            let err = match connect(&profile).await {
                Ok(_) => panic!("empty host must return InvalidConfig"),
                Err(e) => e,
            };
            assert_eq!(err.code(), "invalid_config");
        }
    }

    #[tokio::test]
    async fn tier1_invalid_connect_timeout_returns_invalid_config() {
        let mut profile = mysql_profile(Some("127.0.0.1"), Some(3306), None);
        profile
            .options
            .insert("connect_timeout_secs".to_string(), "notanumber".to_string());
        let err = match connect(&profile).await {
            Ok(_) => panic!("invalid timeout must fail"),
            Err(e) => e,
        };
        assert_eq!(err.code(), "invalid_config");
    }

    #[tokio::test]
    async fn tier1_refused_localhost_port_returns_connection_failed_with_masked_secret() {
        let port = unused_localhost_port().await;
        let synthetic_secret = "ephemeral-mysql-refused-secret-7731";
        let profile = mysql_profile(Some("127.0.0.1"), Some(port), Some(synthetic_secret));

        let err = test_connection(&profile)
            .await
            .expect_err("refused port must fail");
        assert_eq!(err.code(), "connection_failed");

        let display = err.to_string();
        let debug = format!("{err:?}");
        let json = serde_json::to_string(&err).expect("serialize DbError");
        assert!(!display.contains(synthetic_secret));
        assert!(!debug.contains(synthetic_secret));
        assert!(!json.contains(synthetic_secret));
    }

    #[test]
    fn tier1_read_only_bypass_guard_blocks_mutations_and_allows_reads() {
        for bypass in [
            "SET SESSION transaction_read_only = 0",
            "SET @@session.transaction_read_only = OFF",
            "/* comment */ SET tx_read_only = 0",
            "-- bypass\nSET TRANSACTION READ WRITE",
            "START TRANSACTION READ WRITE",
        ] {
            assert!(
                attempts_mysql_read_only_bypass(bypass),
                "expected read-only bypass to be blocked: {bypass}"
            );
        }

        for safe in [
            "SELECT 1",
            "SELECT @@transaction_read_only",
            "SHOW VARIABLES LIKE 'transaction_read_only'",
            "SELECT 'SET TRANSACTION READ WRITE' AS note",
        ] {
            assert!(
                !attempts_mysql_read_only_bypass(safe),
                "expected safe read query to pass guard: {safe}"
            );
        }
    }

    #[test]
    fn tier1_quote_ident_escapes_backticks() {
        assert_eq!(quote_ident("users"), "`users`");
        assert_eq!(quote_ident("my`table"), "`my``table`");
        assert_eq!(quote_ident("a``b"), "`a````b`");
    }

    #[test]
    fn tier1_mysql_value_conversion_preserves_large_u64_binary_json_and_dates() {
        assert_eq!(mysql_value_to_value(&MysqlValue::NULL, None, None), Value::Null);
        assert_eq!(
            mysql_value_to_value(&MysqlValue::Int(-42), None, None),
            Value::Int(-42)
        );
        assert_eq!(
            mysql_value_to_value(&MysqlValue::UInt(42), None, None),
            Value::Int(42)
        );
        // u64 > i64::MAX must be preserved as Value::String, never silently truncated.
        let huge = u64::MAX;
        assert_eq!(
            mysql_value_to_value(&MysqlValue::UInt(huge), None, None),
            Value::String(huge.to_string())
        );
        // Text-protocol huge unsigned BIGINT as Bytes.
        assert_eq!(
            mysql_value_to_value(
                &MysqlValue::Bytes(huge.to_string().into_bytes()),
                Some(ColumnType::MYSQL_TYPE_LONGLONG),
                Some(ColumnFlags::UNSIGNED_FLAG),
            ),
            Value::String(huge.to_string())
        );
        // Binary BLOB -> base64 Value::Bytes.
        assert_eq!(
            mysql_value_to_value(
                &MysqlValue::Bytes(b"abc".to_vec()),
                Some(ColumnType::MYSQL_TYPE_BLOB),
                Some(ColumnFlags::BINARY_FLAG),
            ),
            Value::from_bytes(b"abc")
        );
        // JSON column -> Value::Json.
        assert_eq!(
            mysql_value_to_value(
                &MysqlValue::Bytes(br#"{"ok":true}"#.to_vec()),
                Some(ColumnType::MYSQL_TYPE_JSON),
                None,
            ),
            Value::Json(serde_json::json!({"ok": true}))
        );
        // Date & DateTime -> ISO-8601 Value::String.
        assert_eq!(
            mysql_value_to_value(
                &MysqlValue::Date(2026, 12, 26, 0, 0, 0, 0),
                Some(ColumnType::MYSQL_TYPE_DATE),
                None,
            ),
            Value::String("2026-12-26".to_string())
        );
        assert_eq!(
            mysql_value_to_value(
                &MysqlValue::Date(2026, 12, 26, 14, 30, 5, 0),
                Some(ColumnType::MYSQL_TYPE_DATETIME),
                None,
            ),
            Value::String("2026-12-26T14:30:05".to_string())
        );
    }

    // ---- Tier 2: Live MySQL server integration tests (Docker or existing server) ----

    fn live_mysql_profile(read_only: bool) -> ConnectionProfile {
        let host = std::env::var("DB_TEST_MYSQL_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
        let port: u16 = std::env::var("DB_TEST_MYSQL_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(13306);
        let user = std::env::var("DB_TEST_MYSQL_USER").unwrap_or_else(|_| "root".to_string());
        let password = std::env::var("DB_TEST_MYSQL_PASSWORD")
            .unwrap_or_else(|_| "DbTest_Local1!".to_string());
        let db = std::env::var("DB_TEST_MYSQL_DB").unwrap_or_else(|_| "dbtest".to_string());

        ConnectionProfile {
            id: "mysql-live".to_string(),
            name: "MySQL Live Test".to_string(),
            kind: DbKind::Mysql,
            host: Some(host),
            port: Some(port),
            database: Some(db),
            file_path: None,
            username: Some(user),
            password: Some(password),
            read_only,
            tls: TlsMode::Prefer,
            options: BTreeMap::new(),
        }
    }

    #[tokio::test]
    #[ignore = "requires live test server (Docker or existing server)"]
    async fn tier2_mysql_full_integration_suite() {
        // 1. Wrong password -> AuthenticationFailed masked ***.
        let bad_pw = "wrong-ephemeral-mysql-pw-8210";
        let mut bad_profile = live_mysql_profile(true);
        bad_profile.password = Some(bad_pw.to_string());
        let auth_err = test_connection(&bad_profile)
            .await
            .expect_err("wrong password must fail");
        assert_eq!(auth_err.code(), "authentication_failed");
        assert!(!auth_err.to_string().contains(bad_pw));
        assert!(!format!("{auth_err:?}").contains(bad_pw));

        // 2. Connect & ping.
        test_connection(&live_mysql_profile(true))
            .await
            .expect("live test_connection");

        let rw = connect(&live_mysql_profile(false))
            .await
            .expect("connect rw");
        rw.ping().await.expect("ping");

        // Setup test table & view.
        rw.execute("DROP VIEW IF EXISTS m3_active_items", None)
            .await
            .expect("drop view");
        rw.execute("DROP TABLE IF EXISTS m3_items", None)
            .await
            .expect("drop table");
        rw.execute(
            "CREATE TABLE m3_items (
                id INT NOT NULL,
                code VARCHAR(32) NOT NULL,
                big_u BIGINT UNSIGNED,
                meta JSON,
                payload VARBINARY(16),
                PRIMARY KEY (id, code),
                INDEX idx_m3_big_u (big_u)
            )",
            None,
        )
        .await
        .expect("create table");
        rw.execute(
            "CREATE VIEW m3_active_items AS SELECT id, code FROM m3_items",
            None,
        )
        .await
        .expect("create view");

        let ins = rw
            .execute(
                "INSERT INTO m3_items (id, code, big_u, meta, payload) VALUES
                 (1, 'a', 18446744073709551615, '{\"k\":1}', 0x616263),
                 (2, 'b', NULL, NULL, NULL),
                 (3, 'c', 42, '{\"k\":3}', 0x646566)",
                None,
            )
            .await
            .expect("insert");
        assert_eq!(ins.kind, ResultKind::Affected);
        assert_eq!(ins.affected_rows, Some(3));

        // 3. Metadata: list_databases, list_schemas ([]), list_entities, describe.
        let dbs = rw.list_databases().await.expect("list_databases");
        assert!(dbs.iter().all(|d| !SYSTEM_DATABASES.contains(&d.as_str())));
        assert!(rw.list_schemas(None).await.expect("list_schemas").is_empty());

        let entities = rw.list_entities(None, None).await.expect("list_entities");
        assert!(entities
            .iter()
            .any(|e| e.name == "m3_items" && e.kind == EntityKind::Table));
        assert!(entities
            .iter()
            .any(|e| e.name == "m3_active_items" && e.kind == EntityKind::View));

        let entity = EntityRef {
            database: None,
            schema: None,
            name: "m3_items".to_string(),
            kind: EntityKind::Table,
        };
        let desc = rw.describe(&entity).await.expect("describe");
        assert_eq!(desc.primary_key, vec!["id", "code"]);
        assert!(desc
            .indexes
            .iter()
            .any(|i| i.name == "idx_m3_big_u" && !i.is_unique));

        let missing = EntityRef {
            database: None,
            schema: None,
            name: "m3_missing_tbl".to_string(),
            kind: EntityKind::Table,
        };
        assert_eq!(
            rw.describe(&missing).await.expect_err("missing").code(),
            "not_found"
        );

        // 4. Fetch paging & types.
        let p0 = rw
            .fetch(&entity, PageRequest { page: 0, page_size: 2 })
            .await
            .expect("fetch page 0");
        assert_eq!(p0.row_count, 2);
        assert!(p0.has_more);
        assert_eq!(p0.rows[0][2], Value::String(u64::MAX.to_string()));
        assert_eq!(p0.rows[0][3], Value::Json(serde_json::json!({"k": 1})));
        assert_eq!(p0.rows[0][4], Value::from_bytes(b"abc"));

        let p1 = rw
            .fetch(&entity, PageRequest { page: 1, page_size: 2 })
            .await
            .expect("fetch page 1");
        assert_eq!(p1.row_count, 1);
        assert!(!p1.has_more);

        // 5. Execute truncation, 0-row columns, bad SQL.
        let trunc = rw
            .execute("SELECT id, code FROM m3_items ORDER BY id", Some(2))
            .await
            .expect("trunc");
        assert_eq!(trunc.row_count, 2);
        assert!(trunc.has_more);

        let empty = rw
            .execute("SELECT id, code FROM m3_items WHERE id < 0", None)
            .await
            .expect("empty");
        assert_eq!(empty.columns, vec!["id", "code"]);
        assert_eq!(empty.row_count, 0);

        let bad = rw
            .execute("SELEC * FORM nope", None)
            .await
            .expect_err("bad SQL");
        assert_eq!(bad.code(), "query_failed");

        // 6. Read-only mode & cancel & close.
        let ro = Arc::new(
            MysqlDriver::connect(&live_mysql_profile(true))
                .await
                .expect("connect ro"),
        );
        let ro_err = ro
            .execute("INSERT INTO m3_items (id, code) VALUES (99, 'z')", None)
            .await
            .expect_err("write on ro must fail");
        assert_eq!(ro_err.code(), "read_only_violation");

        let bypass_err = ro
            .execute("SET SESSION transaction_read_only = 0", None)
            .await
            .expect_err("bypass on ro must fail");
        assert_eq!(bypass_err.code(), "read_only_violation");

        let ro_query = Arc::clone(&ro);
        let task = tokio::spawn(async move { ro_query.execute("SELECT SLEEP(10)", None).await });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        ro.cancel().await.expect("cancel SLEEP");
        let cancel_res = tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("cancel finishes promptly")
            .expect("join");
        assert_eq!(cancel_res.expect_err("cancelled").code(), "cancelled");

        ro.close().await.expect("close ro");
        assert_eq!(
            ro.ping().await.expect_err("ping after close").code(),
            "connection_failed"
        );

        let _ = rw.execute("DROP VIEW IF EXISTS m3_active_items", None).await;
        let _ = rw.execute("DROP TABLE IF EXISTS m3_items", None).await;
        rw.close().await.expect("close rw");
    }
}
