use crate::driver::DbDriver;
use crate::drivers::common::tls::build_rustls_config;
use crate::drivers::common::{
    clamp_max_rows, normalize_sql_for_guard, parse_connect_timeout, require_host, secret_refs,
};
use crate::error::DbError;
use crate::types::{
    ColumnInfo, ConnectionProfile, DbKind, EntityKind, EntityRef, EntitySchema, IndexInfo,
    PageRequest, ResultKind, ResultSet, TlsMode, Value,
};
use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use futures_util::StreamExt;
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashSet};
use std::error::Error as StdError;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio_postgres::config::SslMode;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::{FromSql, ToSql, Type};
use tokio_postgres::{CancelToken, Client, Config, NoTls, Row};
use tokio_postgres_rustls::MakeRustlsConnect;
use uuid::Uuid;

const DEFAULT_POSTGRES_PORT: u16 = 5432;

struct PgSession {
    client: Client,
    conn_task: JoinHandle<()>,
}

#[derive(Clone)]
enum CancelTls {
    NoTls,
    Rustls(MakeRustlsConnect),
}

/// Native pure-Rust PostgreSQL driver backed by `tokio-postgres` + `rustls`.
pub struct PostgresDriver {
    session: Mutex<Option<PgSession>>,
    cancel_token: CancelToken,
    cancel_tls: CancelTls,
    read_only: bool,
    known_secrets: Arc<Vec<String>>,
}

impl PostgresDriver {
    /// Connects to a PostgreSQL server using pure-Rust `tokio-postgres` and `rustls`.
    pub async fn connect(profile: &ConnectionProfile) -> Result<Self, DbError> {
        let secrets_owned: Vec<String> = profile
            .known_secrets()
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        let secrets_arc = Arc::new(secrets_owned);
        let refs = secret_refs(&secrets_arc);

        let host = require_host(profile, &refs)?;
        let port = profile.port.unwrap_or(DEFAULT_POSTGRES_PORT);
        let connect_timeout = parse_connect_timeout(profile, &refs)?;

        let mut cfg = Config::new();
        cfg.host(&host);
        cfg.port(port);
        cfg.connect_timeout(connect_timeout);

        if let Some(user) = profile
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.user(user);
        }
        if let Some(pw) = profile.password.as_deref() {
            cfg.password(pw);
        }
        if let Some(db) = profile
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.dbname(db);
        }
        cfg.application_name("database-browser");

        let (client, conn_task, cancel_tls) = match profile.tls {
            TlsMode::Disabled => {
                cfg.ssl_mode(SslMode::Disable);
                let (client, connection) =
                    tokio::time::timeout(connect_timeout, cfg.connect(NoTls))
                        .await
                        .map_err(|_| {
                            DbError::connection_failed(
                                format!(
                                    "timed out connecting to PostgreSQL at {host}:{port} after {}s",
                                    connect_timeout.as_secs()
                                ),
                                &refs,
                            )
                        })?
                        .map_err(|e| map_pg_error(&e, true, &refs))?;

                let handle = tokio::spawn(async move {
                    let _ = connection.await;
                });
                (client, handle, CancelTls::NoTls)
            }
            tls_mode => {
                let ssl_mode = match tls_mode {
                    TlsMode::Prefer => SslMode::Prefer,
                    TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull => SslMode::Require,
                    TlsMode::Disabled => unreachable!(),
                };
                cfg.ssl_mode(ssl_mode);

                let rustls_cfg = build_rustls_config(tls_mode, &refs)?;
                let tls_connector = MakeRustlsConnect::new(rustls_cfg);
                let cancel_connector = tls_connector.clone();

                let (client, connection) =
                    tokio::time::timeout(connect_timeout, cfg.connect(tls_connector))
                        .await
                        .map_err(|_| {
                            DbError::connection_failed(
                                format!(
                                    "timed out connecting to PostgreSQL at {host}:{port} after {}s",
                                    connect_timeout.as_secs()
                                ),
                                &refs,
                            )
                        })?
                        .map_err(|e| map_pg_error(&e, true, &refs))?;

                let handle = tokio::spawn(async move {
                    let _ = connection.await;
                });
                (client, handle, CancelTls::Rustls(cancel_connector))
            }
        };

        if profile.read_only {
            if let Err(err) = client
                .batch_execute("SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY;")
                .await
            {
                conn_task.abort();
                return Err(map_pg_error(&err, false, &refs));
            }
        }

        let cancel_token = client.cancel_token();

        Ok(Self {
            session: Mutex::new(Some(PgSession { client, conn_task })),
            cancel_token,
            cancel_tls,
            read_only: profile.read_only,
            known_secrets: secrets_arc,
        })
    }

    fn secrets(&self) -> Vec<&str> {
        secret_refs(&self.known_secrets)
    }

    async fn lock_client(&self) -> Result<tokio::sync::MutexGuard<'_, Option<PgSession>>, DbError> {
        let guard = self.session.lock().await;
        if guard.is_none() {
            let refs = self.secrets();
            return Err(DbError::connection_failed("connection closed", &refs));
        }
        Ok(guard)
    }
}

#[async_trait]
impl DbDriver for PostgresDriver {
    fn kind(&self) -> DbKind {
        DbKind::Postgres
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    async fn ping(&self) -> Result<(), DbError> {
        let refs = self.secrets();
        let guard = self.lock_client().await?;
        let client = &guard.as_ref().expect("checked").client;
        client
            .query_one("SELECT 1", &[])
            .await
            .map_err(|e| map_pg_error(&e, false, &refs))?;
        Ok(())
    }

    async fn close(&self) -> Result<(), DbError> {
        let mut guard = self.session.lock().await;
        if let Some(session) = guard.take() {
            drop(session.client);
            session.conn_task.abort();
        }
        Ok(())
    }

    async fn list_databases(&self) -> Result<Vec<String>, DbError> {
        let refs = self.secrets();
        let guard = self.lock_client().await?;
        let client = &guard.as_ref().expect("checked").client;

        let rows = client
            .query(
                "SELECT datname FROM pg_database WHERE datistemplate = false ORDER BY datname",
                &[],
            )
            .await
            .map_err(|e| map_pg_error(&e, false, &refs))?;

        Ok(rows.into_iter().map(|r| r.get::<_, String>(0)).collect())
    }

    async fn list_schemas(&self, _database: Option<&str>) -> Result<Vec<String>, DbError> {
        let refs = self.secrets();
        let guard = self.lock_client().await?;
        let client = &guard.as_ref().expect("checked").client;

        let rows = client
            .query(
                "SELECT schema_name \
                 FROM information_schema.schemata \
                 WHERE schema_name NOT IN ('pg_catalog', 'information_schema') \
                   AND schema_name NOT LIKE 'pg_toast%' \
                 ORDER BY schema_name",
                &[],
            )
            .await
            .map_err(|e| map_pg_error(&e, false, &refs))?;

        Ok(rows.into_iter().map(|r| r.get::<_, String>(0)).collect())
    }

    async fn list_entities(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
    ) -> Result<Vec<EntityRef>, DbError> {
        let refs = self.secrets();
        let guard = self.lock_client().await?;
        let client = &guard.as_ref().expect("checked").client;

        let schema_name = normalize_schema_name(schema);
        let rows = client
            .query(
                "SELECT table_name, table_type \
                 FROM information_schema.tables \
                 WHERE table_schema = $1 \
                   AND table_type IN ('BASE TABLE', 'VIEW') \
                 ORDER BY table_type, table_name",
                &[&schema_name],
            )
            .await
            .map_err(|e| map_pg_error(&e, false, &refs))?;

        let db_opt = database
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let entities = rows
            .into_iter()
            .map(|row| {
                let name: String = row.get(0);
                let table_type: String = row.get(1);
                let kind = if table_type.eq_ignore_ascii_case("VIEW") {
                    EntityKind::View
                } else {
                    EntityKind::Table
                };
                EntityRef {
                    database: db_opt.clone(),
                    schema: Some(schema_name.clone()),
                    name,
                    kind,
                }
            })
            .collect();

        Ok(entities)
    }

    async fn describe(&self, entity: &EntityRef) -> Result<EntitySchema, DbError> {
        let refs = self.secrets();
        let guard = self.lock_client().await?;
        let client = &guard.as_ref().expect("checked").client;

        let schema_name = normalize_schema_name(entity.schema.as_deref());
        let table_name = entity.name.as_str();

        let entity_kind = lookup_entity_kind(client, &schema_name, table_name, &refs).await?;

        // 1. Columns from information_schema.columns.
        let col_rows = client
            .query(
                "SELECT column_name, data_type, udt_name, is_nullable, column_default \
                 FROM information_schema.columns \
                 WHERE table_schema = $1 AND table_name = $2 \
                 ORDER BY ordinal_position",
                &[&schema_name, &table_name],
            )
            .await
            .map_err(|e| map_pg_error(&e, false, &refs))?;

        // 2. Indexes & primary key columns (preserving exact key ordinality).
        let idx_rows = client
            .query(
                "SELECT ic.relname AS index_name, \
                        ix.indisunique, \
                        ix.indisprimary, \
                        a.attname AS column_name, \
                        k.ord::int4 AS key_ord \
                 FROM pg_namespace n \
                 JOIN pg_class t ON t.relnamespace = n.oid \
                 JOIN pg_index ix ON ix.indrelid = t.oid \
                 JOIN pg_class ic ON ic.oid = ix.indexrelid \
                 JOIN LATERAL unnest(ix.indkey) WITH ORDINALITY AS k(attnum, ord) ON true \
                 LEFT JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = k.attnum \
                 WHERE n.nspname = $1 AND t.relname = $2 \
                 ORDER BY ic.relname, k.ord",
                &[&schema_name, &table_name],
            )
            .await
            .map_err(|e| map_pg_error(&e, false, &refs))?;

        let mut index_map: BTreeMap<String, (bool, bool, Vec<String>)> = BTreeMap::new();
        for row in idx_rows {
            let idx_name: String = row.get(0);
            let is_unique: bool = row.get(1);
            let is_primary: bool = row.get(2);
            let col_name: Option<String> = row.get(3);
            let entry = index_map
                .entry(idx_name)
                .or_insert_with(|| (is_unique, is_primary, Vec::new()));
            entry
                .2
                .push(col_name.unwrap_or_else(|| "<expr>".to_string()));
        }

        let mut primary_key: Vec<String> = Vec::new();
        let mut indexes: Vec<IndexInfo> = Vec::with_capacity(index_map.len());
        for (name, (is_unique, is_primary, cols)) in index_map {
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
            .map(|row| {
                let name: String = row.get(0);
                let data_type: String = row.get(1);
                let udt_name: String = row.get(2);
                let is_nullable: String = row.get(3);
                let default_value: Option<String> = row.get(4);
                let display_type = if data_type.eq_ignore_ascii_case("USER-DEFINED")
                    || data_type.eq_ignore_ascii_case("ARRAY")
                {
                    udt_name
                } else {
                    data_type
                };
                let is_primary_key = pk_set.contains(name.as_str());
                ColumnInfo {
                    name,
                    data_type: display_type,
                    nullable: is_nullable.eq_ignore_ascii_case("YES"),
                    is_primary_key,
                    default_value,
                }
            })
            .collect();

        // 3. Best-effort row count estimate from pg_class.reltuples.
        let est_row = client
            .query_opt(
                "SELECT c.reltuples::float8 \
                 FROM pg_class c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = $2",
                &[&schema_name, &table_name],
            )
            .await
            .map_err(|e| map_pg_error(&e, false, &refs))?;

        let row_count_estimate = est_row.and_then(|r| {
            let v: Option<f64> = r.get(0);
            v.filter(|x| x.is_finite() && *x >= 0.0)
                .map(|x| x.round() as u64)
        });

        Ok(EntitySchema {
            entity: EntityRef {
                database: entity.database.clone(),
                schema: Some(schema_name),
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
        let guard = self.lock_client().await?;
        let client = &guard.as_ref().expect("checked").client;

        let start = Instant::now();
        let schema_name = normalize_schema_name(entity.schema.as_deref());
        let table_name = entity.name.as_str();

        let _ = lookup_entity_kind(client, &schema_name, table_name, &refs).await?;

        let page_size = page.clamped_page_size() as usize;
        let fetch_limit = (page_size as i64).saturating_add(1);
        let fetch_offset = i64::try_from(page.offset()).unwrap_or(i64::MAX);

        let sql = format!(
            "SELECT * FROM {}.{} LIMIT $1 OFFSET $2",
            quote_ident(&schema_name),
            quote_ident(table_name)
        );
        let stmt = client
            .prepare(&sql)
            .await
            .map_err(|e| map_pg_error(&e, false, &refs))?;
        let columns: Vec<String> = stmt
            .columns()
            .iter()
            .map(|c| c.name().to_string())
            .collect();

        let params: [&(dyn ToSql + Sync); 2] = [&fetch_limit, &fetch_offset];
        let stream = client
            .query_raw(&stmt, params)
            .await
            .map_err(|e| map_pg_error(&e, false, &refs))?;
        futures_util::pin_mut!(stream);

        let mut rows = Vec::new();
        let mut has_more = false;
        while let Some(item) = stream.next().await {
            let row = item.map_err(|e| map_pg_error(&e, false, &refs))?;
            if rows.len() >= page_size {
                has_more = true;
                break;
            }
            rows.push(decode_row(&row));
        }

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

        if self.read_only && attempts_pg_read_only_bypass(trimmed) {
            return Err(DbError::read_only_violation(
                "modifying read-only transaction mode is blocked on a read-only connection",
                &refs,
            ));
        }

        let limit = clamp_max_rows(max_rows);
        let guard = self.lock_client().await?;
        let client = &guard.as_ref().expect("checked").client;

        let start = Instant::now();
        let stmt = client
            .prepare(trimmed)
            .await
            .map_err(|e| map_pg_error(&e, false, &refs))?;

        if !stmt.columns().is_empty() {
            let columns: Vec<String> = stmt
                .columns()
                .iter()
                .map(|c| c.name().to_string())
                .collect();

            let stream = client
                .query_raw(&stmt, std::iter::empty::<&(dyn ToSql + Sync)>())
                .await
                .map_err(|e| map_pg_error(&e, false, &refs))?;
            futures_util::pin_mut!(stream);

            let mut rows = Vec::new();
            let mut has_more = false;
            while let Some(item) = stream.next().await {
                let row = item.map_err(|e| map_pg_error(&e, false, &refs))?;
                if rows.len() >= limit {
                    has_more = true;
                    break;
                }
                rows.push(decode_row(&row));
            }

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
            let affected = client
                .execute(&stmt, &[])
                .await
                .map_err(|e| map_pg_error(&e, false, &refs))?;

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
        let refs = self.secrets();
        // CancelToken operates on an independent out-of-band cancel request without locking `self.session`.
        match &self.cancel_tls {
            CancelTls::NoTls => self
                .cancel_token
                .cancel_query(NoTls)
                .await
                .map_err(|e| map_pg_error(&e, false, &refs)),
            CancelTls::Rustls(tls) => self
                .cancel_token
                .cancel_query(tls.clone())
                .await
                .map_err(|e| map_pg_error(&e, false, &refs)),
        }
    }
}

fn normalize_schema_name(schema: Option<&str>) -> String {
    match schema.map(str::trim) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => "public".to_string(),
    }
}

/// Safely quotes a PostgreSQL identifier by doubling embedded double quotes.
pub(crate) fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// Detects attempts to disable PostgreSQL's session/transaction read-only enforcement.
pub(crate) fn attempts_pg_read_only_bypass(sql: &str) -> bool {
    let norm = normalize_sql_for_guard(sql);
    if norm.is_empty() {
        return false;
    }

    // Block any SET/ALTER/RESET targeting default_transaction_read_only.
    if norm.contains("default_transaction_read_only")
        && (norm.contains("set ") || norm.contains("reset ") || norm.contains("alter "))
    {
        return true;
    }

    // Block SET [SESSION CHARACTERISTICS AS] TRANSACTION READ WRITE and BEGIN/START TRANSACTION READ WRITE.
    if norm.contains("transaction") && norm.contains("read write") {
        return true;
    }
    if (norm.starts_with("begin") || norm.contains("; begin")) && norm.contains("read write") {
        return true;
    }

    false
}

async fn lookup_entity_kind(
    client: &Client,
    schema_name: &str,
    table_name: &str,
    secrets: &[&str],
) -> Result<EntityKind, DbError> {
    let row = client
        .query_opt(
            "SELECT table_type \
             FROM information_schema.tables \
             WHERE table_schema = $1 AND table_name = $2 \
               AND table_type IN ('BASE TABLE', 'VIEW')",
            &[&schema_name, &table_name],
        )
        .await
        .map_err(|e| map_pg_error(&e, false, secrets))?;

    match row {
        Some(r) => {
            let tt: String = r.get(0);
            Ok(if tt.eq_ignore_ascii_case("VIEW") {
                EntityKind::View
            } else {
                EntityKind::Table
            })
        }
        None => Err(DbError::not_found(
            format!("table or view '{schema_name}.{table_name}' not found"),
            secrets,
        )),
    }
}

fn decode_row(row: &Row) -> Vec<Value> {
    let cols = row.columns();
    let mut values = Vec::with_capacity(cols.len());
    for (idx, col) in cols.iter().enumerate() {
        values.push(decode_cell(row, idx, col.type_()));
    }
    values
}

fn decode_cell(row: &Row, idx: usize, ty: &Type) -> Value {
    match *ty {
        Type::BOOL => match row.try_get::<_, Option<bool>>(idx) {
            Ok(Some(v)) => Value::Bool(v),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::INT2 => match row.try_get::<_, Option<i16>>(idx) {
            Ok(Some(v)) => Value::Int(i64::from(v)),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::INT4 => match row.try_get::<_, Option<i32>>(idx) {
            Ok(Some(v)) => Value::Int(i64::from(v)),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::INT8 => match row.try_get::<_, Option<i64>>(idx) {
            Ok(Some(v)) => Value::Int(v),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::OID => match row.try_get::<_, Option<u32>>(idx) {
            Ok(Some(v)) => Value::Int(i64::from(v)),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::FLOAT4 => match row.try_get::<_, Option<f32>>(idx) {
            Ok(Some(v)) => Value::Float(f64::from(v)),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::FLOAT8 => match row.try_get::<_, Option<f64>>(idx) {
            Ok(Some(v)) => Value::Float(v),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::NUMERIC => match row.try_get::<_, Option<Decimal>>(idx) {
            Ok(Some(v)) => Value::String(v.to_string()),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => {
            match row.try_get::<_, Option<String>>(idx) {
                Ok(Some(v)) => Value::String(v),
                Ok(None) => Value::Null,
                Err(_) => fallback_cell(row, idx),
            }
        }
        Type::UUID => match row.try_get::<_, Option<Uuid>>(idx) {
            Ok(Some(v)) => Value::String(v.to_string()),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::JSON | Type::JSONB => match row.try_get::<_, Option<serde_json::Value>>(idx) {
            Ok(Some(v)) => Value::Json(v),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::BYTEA => match row.try_get::<_, Option<Vec<u8>>>(idx) {
            Ok(Some(v)) => Value::from_bytes(&v),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::DATE => match row.try_get::<_, Option<NaiveDate>>(idx) {
            Ok(Some(v)) => Value::String(v.format("%Y-%m-%d").to_string()),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::TIME => match row.try_get::<_, Option<NaiveTime>>(idx) {
            Ok(Some(v)) => Value::String(v.format("%H:%M:%S%.f").to_string()),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::TIMESTAMP => match row.try_get::<_, Option<NaiveDateTime>>(idx) {
            Ok(Some(v)) => Value::String(v.format("%Y-%m-%dT%H:%M:%S%.f").to_string()),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        Type::TIMESTAMPTZ => match row.try_get::<_, Option<DateTime<Utc>>>(idx) {
            Ok(Some(v)) => Value::String(v.to_rfc3339()),
            Ok(None) => Value::Null,
            Err(_) => fallback_cell(row, idx),
        },
        _ => fallback_cell(row, idx),
    }
}

fn fallback_cell(row: &Row, idx: usize) -> Value {
    match row.try_get::<_, Option<RawPgFallback>>(idx) {
        Ok(Some(RawPgFallback(v))) => v,
        Ok(None) => Value::Null,
        Err(_) => Value::String("<unreadable>".to_string()),
    }
}

/// Catch-all `FromSql` decoder for uncommon PostgreSQL types (e.g. `INET`, `INTERVAL`, enums).
struct RawPgFallback(Value);

impl<'a> FromSql<'a> for RawPgFallback {
    fn from_sql(
        _ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn StdError + Sync + Send>> {
        match std::str::from_utf8(raw) {
            Ok(text) if !text.chars().any(|c| c.is_control() && !c.is_whitespace()) => {
                Ok(Self(Value::String(text.to_string())))
            }
            _ => Ok(Self(Value::from_bytes(raw))),
        }
    }

    fn accepts(_ty: &Type) -> bool {
        true
    }
}

fn map_pg_error(err: &tokio_postgres::Error, during_connect: bool, secrets: &[&str]) -> DbError {
    if let Some(db_err) = err.as_db_error() {
        let code = db_err.code();
        if *code == SqlState::INVALID_PASSWORD
            || *code == SqlState::INVALID_AUTHORIZATION_SPECIFICATION
        {
            return DbError::authentication_failed(db_err.to_string(), secrets);
        }
        if *code == SqlState::READ_ONLY_SQL_TRANSACTION {
            return DbError::read_only_violation(db_err.to_string(), secrets);
        }
        if *code == SqlState::QUERY_CANCELED {
            return DbError::cancelled();
        }
        return DbError::query_failed(db_err.to_string(), secrets);
    }

    if during_connect || err.is_closed() {
        return DbError::connection_failed(err.to_string(), secrets);
    }

    // Check error chain for IO / connection issues.
    if err.source().is_some() {
        let msg = err.to_string();
        if msg.to_ascii_lowercase().contains("connection")
            || msg.to_ascii_lowercase().contains("closed")
            || msg.to_ascii_lowercase().contains("tls")
        {
            return DbError::connection_failed(msg, secrets);
        }
    }

    DbError::query_failed(err.to_string(), secrets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{connect, test_connection};
    use crate::drivers::common::test_support::unused_localhost_port;
    use std::collections::BTreeMap;

    fn pg_profile(host: Option<&str>, port: Option<u16>, password: Option<&str>) -> ConnectionProfile {
        let mut options = BTreeMap::new();
        options.insert("connect_timeout_secs".to_string(), "2".to_string());
        ConnectionProfile {
            id: "pg-test".to_string(),
            name: "Postgres Test".to_string(),
            kind: DbKind::Postgres,
            host: host.map(ToOwned::to_owned),
            port,
            database: Some("dbtest".to_string()),
            file_path: None,
            username: Some("dbtest".to_string()),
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
            let profile = pg_profile(host, Some(5432), None);
            let err = match connect(&profile).await {
                Ok(_) => panic!("empty host must return InvalidConfig"),
                Err(e) => e,
            };
            assert_eq!(err.code(), "invalid_config");
        }
    }

    #[tokio::test]
    async fn tier1_invalid_connect_timeout_returns_invalid_config() {
        for bad in ["0", "abc", "-5"] {
            let mut profile = pg_profile(Some("127.0.0.1"), Some(5432), None);
            profile
                .options
                .insert("connect_timeout_secs".to_string(), bad.to_string());
            let err = match connect(&profile).await {
                Ok(_) => panic!("invalid timeout '{bad}' must return InvalidConfig"),
                Err(e) => e,
            };
            assert_eq!(err.code(), "invalid_config");
        }
    }

    #[tokio::test]
    async fn tier1_refused_localhost_port_returns_connection_failed_with_masked_secret() {
        let port = unused_localhost_port().await;
        let synthetic_secret = "ephemeral-pg-refused-secret-4192";
        let profile = pg_profile(Some("127.0.0.1"), Some(port), Some(synthetic_secret));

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
            "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
            "set default_transaction_read_only = off",
            "/* comment */ SET LOCAL default_transaction_read_only TO 'off'",
            "-- bypass\nSET TRANSACTION READ WRITE",
            "RESET default_transaction_read_only",
            "BEGIN READ WRITE; INSERT INTO t VALUES (1)",
            "START TRANSACTION READ WRITE",
        ] {
            assert!(
                attempts_pg_read_only_bypass(bypass),
                "expected read-only bypass to be blocked: {bypass}"
            );
        }

        for safe in [
            "SELECT 1",
            "SHOW default_transaction_read_only",
            "SELECT 'SET TRANSACTION READ WRITE' AS label",
            "SELECT * FROM transactions WHERE mode = 'read write'",
        ] {
            assert!(
                !attempts_pg_read_only_bypass(safe),
                "expected safe read query to pass guard: {safe}"
            );
        }
    }

    #[test]
    fn tier1_quote_ident_escapes_double_quotes() {
        assert_eq!(quote_ident("users"), "\"users\"");
        assert_eq!(quote_ident("my\"table"), "\"my\"\"table\"");
        assert_eq!(quote_ident("a\"\"b"), "\"a\"\"\"\"b\"");
    }

    // ---- Tier 2: Live PostgreSQL server integration tests (Docker or existing server) ----

    fn live_pg_profile(read_only: bool) -> ConnectionProfile {
        let host = std::env::var("DB_TEST_PG_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
        let port: u16 = std::env::var("DB_TEST_PG_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(15432);
        let user = std::env::var("DB_TEST_PG_USER").unwrap_or_else(|_| "dbtest".to_string());
        let password =
            std::env::var("DB_TEST_PG_PASSWORD").unwrap_or_else(|_| "DbTest_Local1!".to_string());
        let db = std::env::var("DB_TEST_PG_DB").unwrap_or_else(|_| "dbtest".to_string());

        ConnectionProfile {
            id: "pg-live".to_string(),
            name: "Postgres Live Test".to_string(),
            kind: DbKind::Postgres,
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
    async fn tier2_pg_full_integration_suite() {
        // 1. Wrong password -> AuthenticationFailed with masked secret.
        let bad_pw = "wrong-ephemeral-pg-pw-9910";
        let mut bad_profile = live_pg_profile(true);
        bad_profile.password = Some(bad_pw.to_string());
        let auth_err = test_connection(&bad_profile)
            .await
            .expect_err("wrong password must fail");
        assert_eq!(auth_err.code(), "authentication_failed");
        assert!(!auth_err.to_string().contains(bad_pw));
        assert!(!format!("{auth_err:?}").contains(bad_pw));

        // 2. Connect & ping (read-write for seeding).
        test_connection(&live_pg_profile(true))
            .await
            .expect("live test_connection");

        let rw = connect(&live_pg_profile(false))
            .await
            .expect("connect rw");
        rw.ping().await.expect("ping");

        // Setup test schema & table.
        rw.execute("DROP VIEW IF EXISTS public.m2_active_items", None)
            .await
            .expect("drop view");
        rw.execute("DROP TABLE IF EXISTS public.m2_items", None)
            .await
            .expect("drop table");
        rw.execute(
            "CREATE TABLE public.m2_items (
                id INT NOT NULL,
                code TEXT NOT NULL,
                amount NUMERIC(10, 2) DEFAULT 0.00,
                meta JSONB,
                payload BYTEA,
                created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                PRIMARY KEY (id, code)
            )",
            None,
        )
        .await
        .expect("create table");
        rw.execute("CREATE INDEX idx_m2_items_amount ON public.m2_items (amount)", None)
            .await
            .expect("create index");
        rw.execute(
            "CREATE VIEW public.m2_active_items AS SELECT id, code FROM public.m2_items",
            None,
        )
        .await
        .expect("create view");

        let ins = rw
            .execute(
                "INSERT INTO public.m2_items (id, code, amount, meta, payload) VALUES
                 (1, 'a', 12.34, '{\"k\":1}'::jsonb, E'\\\\x616263'),
                 (2, 'b', NULL, NULL, NULL),
                 (3, 'c', 99.95, '{\"k\":3}'::jsonb, E'\\\\x646566')",
                None,
            )
            .await
            .expect("insert rows");
        assert_eq!(ins.kind, ResultKind::Affected);
        assert_eq!(ins.affected_rows, Some(3));

        // 3. Metadata: list_databases, list_schemas, list_entities, describe.
        let dbs = rw.list_databases().await.expect("list_databases");
        assert!(!dbs.is_empty());

        let schemas = rw.list_schemas(None).await.expect("list_schemas");
        assert!(schemas.iter().any(|s| s == "public"));

        let entities = rw
            .list_entities(None, Some("public"))
            .await
            .expect("list_entities");
        assert!(entities
            .iter()
            .any(|e| e.name == "m2_items" && e.kind == EntityKind::Table));
        assert!(entities
            .iter()
            .any(|e| e.name == "m2_active_items" && e.kind == EntityKind::View));

        let entity = EntityRef {
            database: None,
            schema: Some("public".to_string()),
            name: "m2_items".to_string(),
            kind: EntityKind::Table,
        };
        let desc = rw.describe(&entity).await.expect("describe m2_items");
        assert_eq!(desc.primary_key, vec!["id", "code"]);
        assert!(desc
            .indexes
            .iter()
            .any(|i| i.name == "idx_m2_items_amount" && !i.is_unique));

        let missing = EntityRef {
            database: None,
            schema: Some("public".to_string()),
            name: "m2_nonexistent_tbl".to_string(),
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
            .execute("SELECT id, code FROM public.m2_items ORDER BY id", Some(2))
            .await
            .expect("truncated select");
        assert_eq!(trunc.row_count, 2);
        assert!(trunc.has_more);

        let empty = rw
            .execute("SELECT id, code FROM public.m2_items WHERE id < 0", None)
            .await
            .expect("empty select");
        assert_eq!(empty.columns, vec!["id", "code"]);
        assert_eq!(empty.row_count, 0);

        let bad = rw
            .execute("SELEC * FORM nope", None)
            .await
            .expect_err("bad SQL");
        assert_eq!(bad.code(), "query_failed");

        // 6. Read-only connection blocks writes and bypass attempts.
        let ro = Arc::new(
            PostgresDriver::connect(&live_pg_profile(true))
                .await
                .expect("connect ro"),
        );
        let ro_err = ro
            .execute("INSERT INTO public.m2_items (id, code) VALUES (99, 'z')", None)
            .await
            .expect_err("write on ro must fail");
        assert_eq!(ro_err.code(), "read_only_violation");

        let bypass_err = ro
            .execute("SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE", None)
            .await
            .expect_err("bypass on ro must fail");
        assert_eq!(bypass_err.code(), "read_only_violation");

        // 7. Cancellation via pg_sleep.
        let ro_query = Arc::clone(&ro);
        let task = tokio::spawn(async move { ro_query.execute("SELECT pg_sleep(10)", None).await });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        ro.cancel().await.expect("cancel pg_sleep");
        let cancel_res = tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("cancel finishes promptly")
            .expect("join");
        assert_eq!(cancel_res.expect_err("cancelled").code(), "cancelled");

        // 8. Close lifecycle.
        ro.close().await.expect("close ro");
        assert_eq!(
            ro.ping().await.expect_err("ping after close").code(),
            "connection_failed"
        );

        // Cleanup.
        let _ = rw
            .execute("DROP VIEW IF EXISTS public.m2_active_items", None)
            .await;
        let _ = rw.execute("DROP TABLE IF EXISTS public.m2_items", None).await;
        rw.close().await.expect("close rw");
    }
}
