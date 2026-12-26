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
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use futures_util::StreamExt;
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tiberius::error::Error as TiberiusError;
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, QueryItem, Row};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};
use tokio_util::sync::CancellationToken;

const DEFAULT_MSSQL_PORT: u16 = 1433;

type TdsClient = Client<Compat<TcpStream>>;

enum ConnState {
    Connected(Box<TdsClient>),
    NeedsReconnect,
    Closed,
}

#[derive(Clone)]
struct MssqlConnectParams {
    host: String,
    port: u16,
    database: Option<String>,
    username: String,
    password: String,
    read_only: bool,
    tls: TlsMode,
    connect_timeout: Duration,
}

impl MssqlConnectParams {
    fn build_config(&self) -> Config {
        let mut cfg = Config::new();
        cfg.host(&self.host);
        cfg.port(self.port);
        cfg.application_name("database-browser");
        cfg.readonly(self.read_only);
        cfg.handshake_timeout(Some(self.connect_timeout));
        cfg.authentication(AuthMethod::sql_server(&self.username, &self.password));

        if let Some(db) = self.database.as_deref() {
            cfg.database(db);
        }

        match self.tls {
            TlsMode::Disabled => {
                cfg.encryption(EncryptionLevel::NotSupported);
            }
            TlsMode::Prefer => {
                cfg.encryption(EncryptionLevel::On);
                cfg.trust_cert();
            }
            TlsMode::Require => {
                cfg.encryption(EncryptionLevel::Required);
                cfg.trust_cert();
            }
            TlsMode::VerifyCa | TlsMode::VerifyFull => {
                cfg.encryption(EncryptionLevel::Required);
                cfg.trust_webpki_roots();
            }
        }

        cfg
    }
}

/// Native pure-Rust Microsoft SQL Server driver backed by `tiberius` + `rustls`.
pub struct MssqlDriver {
    state: Mutex<ConnState>,
    params: MssqlConnectParams,
    cancel_token: StdMutex<CancellationToken>,
    known_secrets: Arc<Vec<String>>,
}

impl MssqlDriver {
    /// Connects to a SQL Server instance using pure-Rust `tiberius` and `rustls`.
    pub async fn connect(profile: &ConnectionProfile) -> Result<Self, DbError> {
        let secrets_owned: Vec<String> = profile
            .known_secrets()
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        let secrets_arc = Arc::new(secrets_owned);
        let refs = secret_refs(&secrets_arc);

        let host = require_host(profile, &refs)?;
        let port = profile.port.unwrap_or(DEFAULT_MSSQL_PORT);
        let connect_timeout = parse_connect_timeout(profile, &refs)?;
        let database = profile
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let username = profile
            .username
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let password = profile.password.clone().unwrap_or_default();

        let params = MssqlConnectParams {
            host,
            port,
            database,
            username,
            password,
            read_only: profile.read_only,
            tls: profile.tls,
            connect_timeout,
        };

        let client = dial_mssql(&params, &refs).await?;

        Ok(Self {
            state: Mutex::new(ConnState::Connected(Box::new(client))),
            params,
            cancel_token: StdMutex::new(CancellationToken::new()),
            known_secrets: secrets_arc,
        })
    }

    fn secrets(&self) -> Vec<&str> {
        secret_refs(&self.known_secrets)
    }

    fn current_cancel_token(&self) -> CancellationToken {
        self.cancel_token
            .lock()
            .expect("cancel token mutex")
            .clone()
    }

    async fn acquire_client(
        &self,
        secrets: &[&str],
    ) -> Result<tokio::sync::MutexGuard<'_, ConnState>, DbError> {
        let mut guard = self.state.lock().await;
        match *guard {
            ConnState::Connected(_) => Ok(guard),
            ConnState::NeedsReconnect => {
                let client = dial_mssql(&self.params, secrets).await?;
                *guard = ConnState::Connected(Box::new(client));
                Ok(guard)
            }
            ConnState::Closed => Err(DbError::connection_failed("connection closed", secrets)),
        }
    }
}

#[async_trait]
impl DbDriver for MssqlDriver {
    fn kind(&self) -> DbKind {
        DbKind::Mssql
    }

    fn is_read_only(&self) -> bool {
        self.params.read_only
    }

    async fn ping(&self) -> Result<(), DbError> {
        let refs = self.secrets();
        let mut guard = self.acquire_client(&refs).await?;
        let client = connected_client_mut(&mut guard);
        let stream = client
            .simple_query("SELECT 1")
            .await
            .map_err(|e| map_mssql_error(&e, false, &refs))?;
        let _ = stream
            .into_first_result()
            .await
            .map_err(|e| map_mssql_error(&e, false, &refs))?;
        Ok(())
    }

    async fn close(&self) -> Result<(), DbError> {
        // Cancel any in-flight query first, then mark closed so no reconnect occurs.
        let _ = self.cancel().await;
        let mut guard = self.state.lock().await;
        *guard = ConnState::Closed;
        Ok(())
    }

    async fn list_databases(&self) -> Result<Vec<String>, DbError> {
        let refs = self.secrets();
        let mut guard = self.acquire_client(&refs).await?;
        let client = connected_client_mut(&mut guard);

        let rows = client
            .simple_query("SELECT name FROM sys.databases WHERE state_desc = 'ONLINE' ORDER BY name")
            .await
            .map_err(|e| map_mssql_error(&e, false, &refs))?
            .into_first_result()
            .await
            .map_err(|e| map_mssql_error(&e, false, &refs))?;

        let dbs = rows
            .into_iter()
            .filter_map(|r| r.get::<&str, _>(0).map(ToOwned::to_owned))
            .collect();
        Ok(dbs)
    }

    async fn list_schemas(&self, database: Option<&str>) -> Result<Vec<String>, DbError> {
        let refs = self.secrets();
        let mut guard = self.acquire_client(&refs).await?;
        let client = connected_client_mut(&mut guard);

        let prefix = db_prefix(database);
        let sql = format!(
            "SELECT name FROM {prefix}sys.schemas \
             WHERE name NOT IN ('sys', 'INFORMATION_SCHEMA', 'guest') \
               AND name NOT LIKE 'db_%' \
             ORDER BY name"
        );
        let rows = client
            .simple_query(&sql)
            .await
            .map_err(|e| map_mssql_error(&e, false, &refs))?
            .into_first_result()
            .await
            .map_err(|e| map_mssql_error(&e, false, &refs))?;

        let schemas = rows
            .into_iter()
            .filter_map(|r| r.get::<&str, _>(0).map(ToOwned::to_owned))
            .collect();
        Ok(schemas)
    }

    async fn list_entities(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
    ) -> Result<Vec<EntityRef>, DbError> {
        let refs = self.secrets();
        let mut guard = self.acquire_client(&refs).await?;
        let client = connected_client_mut(&mut guard);

        let schema_name = normalize_schema_name(schema);
        let prefix = db_prefix(database);
        let sql = format!(
            "SELECT TABLE_NAME, TABLE_TYPE \
             FROM {prefix}INFORMATION_SCHEMA.TABLES \
             WHERE TABLE_SCHEMA = @P1 \
               AND TABLE_TYPE IN ('BASE TABLE', 'VIEW') \
             ORDER BY TABLE_TYPE, TABLE_NAME"
        );
        let rows = client
            .query(&sql, &[&schema_name])
            .await
            .map_err(|e| map_mssql_error(&e, false, &refs))?
            .into_first_result()
            .await
            .map_err(|e| map_mssql_error(&e, false, &refs))?;

        let db_opt = database
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| self.params.database.clone());

        let entities = rows
            .into_iter()
            .filter_map(|row| {
                let name = row.get::<&str, _>(0)?.to_string();
                let table_type = row.get::<&str, _>(1).unwrap_or("BASE TABLE");
                let kind = if table_type.eq_ignore_ascii_case("VIEW") {
                    EntityKind::View
                } else {
                    EntityKind::Table
                };
                Some(EntityRef {
                    database: db_opt.clone(),
                    schema: Some(schema_name.clone()),
                    name,
                    kind,
                })
            })
            .collect();

        Ok(entities)
    }

    async fn describe(&self, entity: &EntityRef) -> Result<EntitySchema, DbError> {
        let refs = self.secrets();
        let mut guard = self.acquire_client(&refs).await?;
        let client = connected_client_mut(&mut guard);

        let prefix = db_prefix(entity.database.as_deref());
        let schema_name = normalize_schema_name(entity.schema.as_deref());
        let table_name = entity.name.as_str();

        let entity_kind =
            lookup_entity_kind(client, &prefix, &schema_name, table_name, &refs).await?;

        // 1. Columns from INFORMATION_SCHEMA.COLUMNS.
        let col_sql = format!(
            "SELECT COLUMN_NAME, DATA_TYPE, IS_NULLABLE, COLUMN_DEFAULT \
             FROM {prefix}INFORMATION_SCHEMA.COLUMNS \
             WHERE TABLE_SCHEMA = @P1 AND TABLE_NAME = @P2 \
             ORDER BY ORDINAL_POSITION"
        );
        let col_rows = client
            .query(&col_sql, &[&schema_name, &table_name])
            .await
            .map_err(|e| map_mssql_error(&e, false, &refs))?
            .into_first_result()
            .await
            .map_err(|e| map_mssql_error(&e, false, &refs))?;

        // 2. Indexes & primary key from sys.indexes / sys.index_columns (excluding heap index_id = 0).
        let idx_sql = format!(
            "SELECT i.name AS index_name, \
                    i.is_unique, \
                    i.is_primary_key, \
                    c.name AS column_name \
             FROM {prefix}sys.indexes i \
             JOIN {prefix}sys.index_columns ic \
               ON i.object_id = ic.object_id AND i.index_id = ic.index_id \
             JOIN {prefix}sys.columns c \
               ON ic.object_id = c.object_id AND ic.column_id = c.column_id \
             JOIN {prefix}sys.tables t ON i.object_id = t.object_id \
             JOIN {prefix}sys.schemas s ON t.schema_id = s.schema_id \
             WHERE s.name = @P1 AND t.name = @P2 \
               AND i.index_id > 0 \
               AND ic.is_included_column = 0 \
             ORDER BY i.name, ic.key_ordinal"
        );
        let idx_rows = client
            .query(&idx_sql, &[&schema_name, &table_name])
            .await
            .map_err(|e| map_mssql_error(&e, false, &refs))?
            .into_first_result()
            .await
            .map_err(|e| map_mssql_error(&e, false, &refs))?;

        let mut idx_map: BTreeMap<String, (bool, bool, Vec<String>)> = BTreeMap::new();
        for row in idx_rows {
            let Some(idx_name) = row.get::<&str, _>(0).map(ToOwned::to_owned) else {
                continue;
            };
            let is_unique = row.get::<bool, _>(1).unwrap_or(false);
            let is_primary = row.get::<bool, _>(2).unwrap_or(false);
            let col_name = row.get::<&str, _>(3).unwrap_or("<expr>").to_string();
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
            .filter_map(|row| {
                let name = row.get::<&str, _>(0)?.to_string();
                let data_type = row.get::<&str, _>(1).unwrap_or("").to_string();
                let is_nullable = row.get::<&str, _>(2).unwrap_or("YES");
                let default_value = row.get::<&str, _>(3).map(ToOwned::to_owned);
                let is_primary_key = pk_set.contains(name.as_str());
                Some(ColumnInfo {
                    name,
                    data_type,
                    nullable: is_nullable.eq_ignore_ascii_case("YES"),
                    is_primary_key,
                    default_value,
                })
            })
            .collect();

        // 3. Best-effort row count estimate from sys.partitions.
        let est_sql = format!(
            "SELECT CAST(SUM(p.rows) AS BIGINT) \
             FROM {prefix}sys.partitions p \
             JOIN {prefix}sys.tables t ON p.object_id = t.object_id \
             JOIN {prefix}sys.schemas s ON t.schema_id = s.schema_id \
             WHERE s.name = @P1 AND t.name = @P2 AND p.index_id IN (0, 1)"
        );
        let est_row = client
            .query(&est_sql, &[&schema_name, &table_name])
            .await
            .ok();
        let row_count_estimate = match est_row {
            Some(stream) => stream
                .into_row()
                .await
                .ok()
                .flatten()
                .and_then(|r| r.get::<i64, _>(0))
                .and_then(|n| u64::try_from(n).ok()),
            None => None,
        };

        Ok(EntitySchema {
            entity: EntityRef {
                database: entity.database.clone().or_else(|| self.params.database.clone()),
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
        let token = self.current_cancel_token();
        let mut guard = self.acquire_client(&refs).await?;

        let start = Instant::now();
        let prefix = db_prefix(entity.database.as_deref());
        let schema_name = normalize_schema_name(entity.schema.as_deref());
        let table_name = entity.name.as_str();

        {
            let client = connected_client_mut(&mut guard);
            let _ = lookup_entity_kind(client, &prefix, &schema_name, table_name, &refs).await?;
        }

        let page_size = page.clamped_page_size() as usize;
        let fetch_limit = (page_size as i64).saturating_add(1);
        let offset = i64::try_from(page.offset()).unwrap_or(i64::MAX);

        let sql = format!(
            "SELECT * FROM {prefix}{}.{} ORDER BY (SELECT NULL) OFFSET @P1 ROWS FETCH NEXT @P2 ROWS ONLY",
            quote_ident(&schema_name),
            quote_ident(table_name)
        );

        let run_res = {
            let client = connected_client_mut(&mut guard);
            match token
                .run_until_cancelled(async {
                    let stream = client
                        .query(&sql, &[&offset, &fetch_limit])
                        .await
                        .map_err(|e| map_mssql_error(&e, false, &refs))?;
                    collect_query_stream(stream, page_size, &refs).await
                })
                .await
            {
                Some(res) => res,
                None => Err(DbError::cancelled()),
            }
        };

        match run_res {
            Ok((columns, rows, has_more)) => {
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
            Err(DbError::Cancelled) => {
                // Reset the mid-flight TDS stream so the next call reconnects cleanly.
                *guard = ConnState::NeedsReconnect;
                Err(DbError::cancelled())
            }
            Err(e) => Err(e),
        }
    }

    async fn execute(&self, query: &str, max_rows: Option<u32>) -> Result<ResultSet, DbError> {
        let refs = self.secrets();
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Err(DbError::query_failed("query must not be empty", &refs));
        }

        if self.params.read_only && !is_tsql_read_only_safe(trimmed) {
            return Err(DbError::read_only_violation(
                "only read-only T-SQL queries are permitted on a read-only connection",
                &refs,
            ));
        }

        let limit = clamp_max_rows(max_rows);
        let token = self.current_cancel_token();
        let mut guard = self.acquire_client(&refs).await?;
        let start = Instant::now();

        let expect_rows = is_row_returning_tsql(trimmed);

        let run_res = {
            let client = connected_client_mut(&mut guard);
            match token
                .run_until_cancelled(async {
                    if expect_rows {
                        let stream = client
                            .simple_query(trimmed)
                            .await
                            .map_err(|e| map_mssql_error(&e, false, &refs))?;
                        let (columns, rows, has_more) =
                            collect_query_stream(stream, limit, &refs).await?;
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
                        let exec_res = client
                            .execute(trimmed, &[])
                            .await
                            .map_err(|e| map_mssql_error(&e, false, &refs))?;
                        Ok(ResultSet {
                            kind: ResultKind::Affected,
                            columns: Vec::new(),
                            rows: Vec::new(),
                            documents: Vec::new(),
                            row_count: 0,
                            affected_rows: Some(exec_res.total()),
                            total_count: None,
                            has_more: false,
                            elapsed_ms: start.elapsed().as_millis() as u64,
                        })
                    }
                })
                .await
            {
                Some(res) => res,
                None => Err(DbError::cancelled()),
            }
        };

        match run_res {
            Ok(rs) => Ok(rs),
            Err(DbError::Cancelled) => {
                *guard = ConnState::NeedsReconnect;
                Err(DbError::cancelled())
            }
            Err(e) => Err(e),
        }
    }

    async fn cancel(&self) -> Result<(), DbError> {
        // Independent of `self.state` mutex — never deadlocks on an active query.
        let mut token_guard = self.cancel_token.lock().expect("cancel token mutex");
        token_guard.cancel();
        *token_guard = CancellationToken::new();
        Ok(())
    }
}

fn connected_client_mut(guard: &mut ConnState) -> &mut TdsClient {
    match guard {
        ConnState::Connected(client) => client,
        _ => unreachable!("acquire_client ensures Connected state"),
    }
}

async fn dial_mssql(params: &MssqlConnectParams, secrets: &[&str]) -> Result<TdsClient, DbError> {
    if !matches!(params.tls, TlsMode::Disabled) {
        ensure_ring_provider();
    }

    let addr = (params.host.as_str(), params.port);
    let tcp = tokio::time::timeout(params.connect_timeout, TcpStream::connect(addr))
        .await
        .map_err(|_| {
            DbError::connection_failed(
                format!(
                    "timed out connecting to SQL Server at {}:{} after {}s",
                    params.host,
                    params.port,
                    params.connect_timeout.as_secs()
                ),
                secrets,
            )
        })?
        .map_err(|e| DbError::connection_failed(e.to_string(), secrets))?;

    let _ = tcp.set_nodelay(true);
    let cfg = params.build_config();

    tokio::time::timeout(params.connect_timeout, Client::connect(cfg, tcp.compat_write()))
        .await
        .map_err(|_| {
            DbError::connection_failed(
                format!(
                    "timed out during SQL Server TDS handshake at {}:{} after {}s",
                    params.host,
                    params.port,
                    params.connect_timeout.as_secs()
                ),
                secrets,
            )
        })?
        .map_err(|e| map_mssql_error(&e, true, secrets))
}

async fn lookup_entity_kind(
    client: &mut TdsClient,
    db_prefix: &str,
    schema_name: &str,
    table_name: &str,
    secrets: &[&str],
) -> Result<EntityKind, DbError> {
    let sql = format!(
        "SELECT TABLE_TYPE \
         FROM {db_prefix}INFORMATION_SCHEMA.TABLES \
         WHERE TABLE_SCHEMA = @P1 AND TABLE_NAME = @P2 \
           AND TABLE_TYPE IN ('BASE TABLE', 'VIEW')"
    );
    let row = client
        .query(&sql, &[&schema_name, &table_name])
        .await
        .map_err(|e| map_mssql_error(&e, false, secrets))?
        .into_row()
        .await
        .map_err(|e| map_mssql_error(&e, false, secrets))?;

    match row {
        Some(r) => {
            let tt = r.get::<&str, _>(0).unwrap_or("BASE TABLE");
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

async fn collect_query_stream(
    mut stream: tiberius::QueryStream<'_>,
    limit: usize,
    secrets: &[&str],
) -> Result<(Vec<String>, Vec<Vec<Value>>, bool), DbError> {
    let mut columns: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let mut has_more = false;
    let mut captured_first_set = false;

    while let Some(item) = stream.next().await {
        match item.map_err(|e| map_mssql_error(&e, false, secrets))? {
            QueryItem::Metadata(meta) => {
                if meta.result_index() == 0 {
                    columns = meta.columns().iter().map(|c| c.name().to_string()).collect();
                    captured_first_set = true;
                }
            }
            QueryItem::Row(row) => {
                if row.result_index() != 0 {
                    continue;
                }
                if !captured_first_set {
                    columns = row.columns().iter().map(|c| c.name().to_string()).collect();
                    captured_first_set = true;
                }
                if rows.len() >= limit {
                    has_more = true;
                    // Continue draining remaining TDS packets so the connection stays synchronized.
                    continue;
                }
                rows.push(decode_row(&row));
            }
        }
    }

    Ok((columns, rows, has_more))
}

fn decode_row(row: &Row) -> Vec<Value> {
    let mut values = Vec::with_capacity(row.len());
    for (idx, (_col, data)) in row.cells().enumerate() {
        values.push(decode_cell(row, idx, data));
    }
    values
}

fn decode_cell(row: &Row, idx: usize, data: &ColumnData<'_>) -> Value {
    match data {
        ColumnData::U8(Some(v)) => Value::Int(i64::from(*v)),
        ColumnData::I16(Some(v)) => Value::Int(i64::from(*v)),
        ColumnData::I32(Some(v)) => Value::Int(i64::from(*v)),
        ColumnData::I64(Some(v)) => Value::Int(*v),
        ColumnData::F32(Some(v)) => Value::Float(f64::from(*v)),
        ColumnData::F64(Some(v)) => Value::Float(*v),
        ColumnData::Bit(Some(v)) => Value::Bool(*v),
        ColumnData::String(Some(s)) => Value::String(s.to_string()),
        ColumnData::Guid(Some(g)) => Value::String(g.to_string()),
        ColumnData::Binary(Some(b)) => Value::from_bytes(b.as_ref()),
        ColumnData::Numeric(Some(_)) => match row.try_get::<Decimal, _>(idx) {
            Ok(Some(d)) => Value::String(d.to_string()),
            _ => Value::Null,
        },
        ColumnData::Xml(Some(x)) => Value::String(x.to_string()),
        ColumnData::Date(Some(_)) => match row.try_get::<NaiveDate, _>(idx) {
            Ok(Some(d)) => Value::String(d.format("%Y-%m-%d").to_string()),
            _ => Value::Null,
        },
        ColumnData::Time(Some(_)) => match row.try_get::<NaiveTime, _>(idx) {
            Ok(Some(t)) => Value::String(t.format("%H:%M:%S%.f").to_string()),
            _ => Value::Null,
        },
        ColumnData::DateTime(Some(_))
        | ColumnData::SmallDateTime(Some(_))
        | ColumnData::DateTime2(Some(_)) => match row.try_get::<NaiveDateTime, _>(idx) {
            Ok(Some(dt)) => Value::String(dt.format("%Y-%m-%dT%H:%M:%S%.f").to_string()),
            _ => Value::Null,
        },
        ColumnData::DateTimeOffset(Some(_)) => match row.try_get::<DateTime<Utc>, _>(idx) {
            Ok(Some(dt)) => Value::String(dt.to_rfc3339()),
            _ => Value::Null,
        },
        _ => Value::Null,
    }
}

fn db_prefix(database: Option<&str>) -> String {
    match database.map(str::trim).filter(|s| !s.is_empty()) {
        Some(db) => format!("{}.", quote_ident(db)),
        None => String::new(),
    }
}

fn normalize_schema_name(schema: Option<&str>) -> String {
    match schema.map(str::trim) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => "dbo".to_string(),
    }
}

/// Safely quotes a SQL Server identifier using brackets and escaping `]` as `]]`.
pub(crate) fn quote_ident(ident: &str) -> String {
    format!("[{}]", ident.replace(']', "]]"))
}

const TSQL_WRITE_VERBS: &[&str] = &[
    "insert",
    "update",
    "delete",
    "merge",
    "create",
    "alter",
    "drop",
    "truncate",
    "exec",
    "execute",
    "grant",
    "revoke",
    "deny",
    "bulk",
    "dbcc",
    "use",
    "set",
    "backup",
    "restore",
    "shutdown",
    "kill",
    "reconfigure",
];

/// Strictly validates whether a T-SQL query is read-only.
///
/// Strips `--` and `/* ... */` comments and quoted literals first, then splits on `;`
/// and verifies every statement begins with `SELECT`, `WITH`, or `EXPLAIN` and contains
/// no write verbs (`INSERT`, `UPDATE`, `DELETE`, `MERGE`, `CREATE`, `DROP`, `EXEC`, etc.)
/// nor `SELECT ... INTO`.
pub(crate) fn is_tsql_read_only_safe(sql: &str) -> bool {
    let norm = normalize_sql_for_guard(sql);
    let mut saw_statement = false;

    for raw_stmt in norm.split(';') {
        let stmt = raw_stmt.trim();
        if stmt.is_empty() {
            continue;
        }
        saw_statement = true;

        let tokens = tokenize_sql_words(stmt);
        let Some(first) = tokens.first().copied() else {
            return false;
        };

        if !matches!(first, "select" | "with" | "explain") {
            return false;
        }

        // Reject any write/DDL/admin verb anywhere in the statement (catches `WITH ... DELETE/UPDATE/MERGE`).
        if tokens.iter().any(|t| TSQL_WRITE_VERBS.contains(t)) {
            return false;
        }

        // Reject `SELECT ... INTO <new_table>`.
        if tokens.contains(&"into") {
            return false;
        }
    }

    saw_statement
}

fn is_row_returning_tsql(sql: &str) -> bool {
    let norm = normalize_sql_for_guard(sql);
    let tokens = tokenize_sql_words(&norm);
    let Some(first) = tokens.first().copied() else {
        return false;
    };
    if first == "select" && !tokens.contains(&"into") {
        return true;
    }
    if first == "with"
        && !tokens
            .iter()
            .any(|t| matches!(*t, "insert" | "update" | "delete" | "merge"))
    {
        return true;
    }
    if first == "explain" {
        return true;
    }
    false
}

fn tokenize_sql_words(norm: &str) -> Vec<&str> {
    norm.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
        .collect()
}

fn map_mssql_error(err: &TiberiusError, during_connect: bool, secrets: &[&str]) -> DbError {
    match err {
        TiberiusError::Server(token_err) => match token_err.code() {
            18456 | 18452 | 4060 => DbError::authentication_failed(token_err.to_string(), secrets),
            3906 => DbError::read_only_violation(token_err.to_string(), secrets),
            _ => DbError::query_failed(token_err.to_string(), secrets),
        },
        TiberiusError::Io { .. } | TiberiusError::Tls(_) => {
            DbError::connection_failed(err.to_string(), secrets)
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

    fn mssql_profile(
        host: Option<&str>,
        port: Option<u16>,
        password: Option<&str>,
    ) -> ConnectionProfile {
        let mut options = BTreeMap::new();
        options.insert("connect_timeout_secs".to_string(), "2".to_string());
        ConnectionProfile {
            id: "mssql-test".to_string(),
            name: "MSSQL Test".to_string(),
            kind: DbKind::Mssql,
            host: host.map(ToOwned::to_owned),
            port,
            database: Some("master".to_string()),
            file_path: None,
            username: Some("sa".to_string()),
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
            let profile = mssql_profile(host, Some(1433), None);
            let err = match connect(&profile).await {
                Ok(_) => panic!("empty host must return InvalidConfig"),
                Err(e) => e,
            };
            assert_eq!(err.code(), "invalid_config");
        }
    }

    #[tokio::test]
    async fn tier1_invalid_connect_timeout_returns_invalid_config() {
        let mut profile = mssql_profile(Some("127.0.0.1"), Some(1433), None);
        profile
            .options
            .insert("connect_timeout_secs".to_string(), "0".to_string());
        let err = match connect(&profile).await {
            Ok(_) => panic!("zero timeout must return InvalidConfig"),
            Err(e) => e,
        };
        assert_eq!(err.code(), "invalid_config");
    }

    #[tokio::test]
    async fn tier1_refused_localhost_port_returns_connection_failed_with_masked_secret() {
        let port = unused_localhost_port().await;
        let synthetic_secret = "ephemeral-mssql-refused-secret-6029";
        let profile = mssql_profile(Some("127.0.0.1"), Some(port), Some(synthetic_secret));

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
    fn tier1_tsql_read_only_guard_blocks_writes_ctes_and_comments_and_allows_reads() {
        for blocked in [
            "INSERT INTO dbo.items VALUES (1)",
            "UPDATE dbo.items SET x = 1",
            "DELETE FROM dbo.items",
            "MERGE INTO dbo.items USING src ON 1=1 WHEN MATCHED THEN DELETE;",
            "CREATE TABLE dbo.x (id INT)",
            "ALTER TABLE dbo.x ADD y INT",
            "DROP TABLE dbo.x",
            "TRUNCATE TABLE dbo.x",
            "EXEC sp_who2",
            "EXECUTE('DROP TABLE dbo.x')",
            "GRANT SELECT ON dbo.x TO public",
            "REVOKE SELECT ON dbo.x FROM public",
            "DENY SELECT ON dbo.x TO public",
            "BULK INSERT dbo.x FROM 'file'",
            "DBCC CHECKDB",
            "USE other_db",
            "-- leading comment\nDELETE FROM dbo.items",
            "/* block comment */ UPDATE dbo.items SET a = 2",
            "WITH cte AS (SELECT id FROM dbo.items) DELETE FROM cte",
            "WITH cte AS (SELECT id FROM dbo.items) UPDATE dbo.items SET a = 1",
            "SELECT * INTO dbo.backup_tbl FROM dbo.items",
            "SELECT 1; DROP TABLE dbo.items",
        ] {
            assert!(
                !is_tsql_read_only_safe(blocked),
                "expected T-SQL write/mutation to be blocked: {blocked}"
            );
        }

        for allowed in [
            "SELECT 1",
            "/* comment */ SELECT id, name FROM dbo.items WHERE note = 'DELETE FROM x'",
            "WITH cte AS (SELECT id FROM dbo.items) SELECT * FROM cte ORDER BY id",
            "-- lead comment\nSELECT TOP 10 * FROM [dbo].[items];",
        ] {
            assert!(
                is_tsql_read_only_safe(allowed),
                "expected safe T-SQL read to be allowed: {allowed}"
            );
        }
    }

    #[test]
    fn tier1_quote_ident_escapes_closing_brackets() {
        assert_eq!(quote_ident("dbo"), "[dbo]");
        assert_eq!(quote_ident("my]table"), "[my]]table]");
        assert_eq!(quote_ident("a]]b"), "[a]]]]b]");
    }

    // ---- Tier 2: Live SQL Server integration tests (Docker or existing server) ----

    fn live_mssql_profile(read_only: bool) -> ConnectionProfile {
        let host = std::env::var("DB_TEST_MSSQL_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
        let port: u16 = std::env::var("DB_TEST_MSSQL_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(11433);
        let user = std::env::var("DB_TEST_MSSQL_USER").unwrap_or_else(|_| "sa".to_string());
        let password =
            std::env::var("DB_TEST_MSSQL_PASSWORD").unwrap_or_else(|_| "DbTest_Local1!".to_string());
        let db = std::env::var("DB_TEST_MSSQL_DB").unwrap_or_else(|_| "master".to_string());

        ConnectionProfile {
            id: "mssql-live".to_string(),
            name: "MSSQL Live Test".to_string(),
            kind: DbKind::Mssql,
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
    async fn tier2_mssql_full_integration_suite() {
        // 1. Wrong password -> AuthenticationFailed masked ***.
        let bad_pw = "Wrong-Ephemeral-Mssql-9123!";
        let mut bad_profile = live_mssql_profile(true);
        bad_profile.password = Some(bad_pw.to_string());
        let auth_err = test_connection(&bad_profile)
            .await
            .expect_err("wrong password must fail");
        assert_eq!(auth_err.code(), "authentication_failed");
        assert!(!auth_err.to_string().contains(bad_pw));
        assert!(!format!("{auth_err:?}").contains(bad_pw));

        // 2. Connect & ping.
        test_connection(&live_mssql_profile(true))
            .await
            .expect("live test_connection");

        let rw = connect(&live_mssql_profile(false))
            .await
            .expect("connect rw");
        rw.ping().await.expect("ping");

        // Setup custom schema, PK table, heap table (no PK), and view.
        let _ = rw.execute("DROP VIEW IF EXISTS m4_schema.m4_active", None).await;
        let _ = rw.execute("DROP TABLE IF EXISTS m4_schema.m4_items", None).await;
        let _ = rw.execute("DROP TABLE IF EXISTS m4_schema.m4_heap", None).await;
        let _ = rw.execute("DROP SCHEMA IF EXISTS m4_schema", None).await;
        rw.execute("CREATE SCHEMA m4_schema", None)
            .await
            .expect("create schema");
        rw.execute(
            "CREATE TABLE m4_schema.m4_items (
                id INT NOT NULL,
                code NVARCHAR(32) NOT NULL,
                amount DECIMAL(10, 2) DEFAULT 0.00,
                flag BIT,
                payload VARBINARY(16),
                CONSTRAINT pk_m4_items PRIMARY KEY (id, code)
            )",
            None,
        )
        .await
        .expect("create pk table");
        rw.execute(
            "CREATE INDEX idx_m4_items_amount ON m4_schema.m4_items (amount)",
            None,
        )
        .await
        .expect("create index");
        rw.execute(
            "CREATE TABLE m4_schema.m4_heap (label NVARCHAR(32), val INT)",
            None,
        )
        .await
        .expect("create heap table");
        rw.execute(
            "CREATE VIEW m4_schema.m4_active AS SELECT id, code FROM m4_schema.m4_items",
            None,
        )
        .await
        .expect("create view");

        let ins = rw
            .execute(
                "INSERT INTO m4_schema.m4_items (id, code, amount, flag, payload) VALUES
                 (1, N'a', 12.34, 1, 0x616263),
                 (2, N'b', NULL, 0, NULL),
                 (3, N'c', 99.95, 1, 0x646566)",
                None,
            )
            .await
            .expect("insert items");
        assert_eq!(ins.kind, ResultKind::Affected);
        assert_eq!(ins.affected_rows, Some(3));

        rw.execute(
            "INSERT INTO m4_schema.m4_heap (label, val) VALUES (N'h1', 1), (N'h2', 2), (N'h3', 3)",
            None,
        )
        .await
        .expect("insert heap");

        // 3. Metadata: list_databases, list_schemas (dbo + custom), list_entities, describe.
        let dbs = rw.list_databases().await.expect("list_databases");
        assert!(dbs.iter().any(|d| d.eq_ignore_ascii_case("master")));

        let schemas = rw.list_schemas(None).await.expect("list_schemas");
        assert!(schemas.iter().any(|s| s == "dbo"));
        assert!(schemas.iter().any(|s| s == "m4_schema"));

        let entities = rw
            .list_entities(None, Some("m4_schema"))
            .await
            .expect("list_entities");
        assert!(entities
            .iter()
            .any(|e| e.name == "m4_items" && e.kind == EntityKind::Table));
        assert!(entities
            .iter()
            .any(|e| e.name == "m4_active" && e.kind == EntityKind::View));

        let entity = EntityRef {
            database: None,
            schema: Some("m4_schema".to_string()),
            name: "m4_items".to_string(),
            kind: EntityKind::Table,
        };
        let desc = rw.describe(&entity).await.expect("describe");
        assert_eq!(desc.primary_key, vec!["id", "code"]);
        assert!(desc
            .indexes
            .iter()
            .any(|i| i.name == "idx_m4_items_amount" && !i.is_unique));

        let missing = EntityRef {
            database: None,
            schema: Some("m4_schema".to_string()),
            name: "m4_missing".to_string(),
            kind: EntityKind::Table,
        };
        assert_eq!(
            rw.describe(&missing).await.expect_err("missing").code(),
            "not_found"
        );

        // 4. Fetch paging on both PK table and heap table (no PK).
        let p0 = rw
            .fetch(&entity, PageRequest { page: 0, page_size: 2 })
            .await
            .expect("fetch pk page 0");
        assert_eq!(p0.row_count, 2);
        assert!(p0.has_more);
        assert_eq!(p0.rows[0][3], Value::Bool(true));
        assert_eq!(p0.rows[0][4], Value::from_bytes(b"abc"));

        let heap_ref = EntityRef {
            database: None,
            schema: Some("m4_schema".to_string()),
            name: "m4_heap".to_string(),
            kind: EntityKind::Table,
        };
        let heap_p0 = rw
            .fetch(&heap_ref, PageRequest { page: 0, page_size: 2 })
            .await
            .expect("fetch heap page 0");
        assert_eq!(heap_p0.row_count, 2);
        assert!(heap_p0.has_more);

        // 5. Execute truncation, 0-row columns, bad T-SQL.
        let trunc = rw
            .execute("SELECT id, code FROM m4_schema.m4_items ORDER BY id", Some(2))
            .await
            .expect("trunc");
        assert_eq!(trunc.row_count, 2);
        assert!(trunc.has_more);

        let empty = rw
            .execute("SELECT id, code FROM m4_schema.m4_items WHERE id < 0", None)
            .await
            .expect("empty");
        assert_eq!(empty.columns, vec!["id", "code"]);
        assert_eq!(empty.row_count, 0);

        let bad = rw
            .execute("SELEC * FORM nope", None)
            .await
            .expect_err("bad T-SQL");
        assert_eq!(bad.code(), "query_failed");

        // 6. Read-only mode, cancel (WAITFOR DELAY), and close.
        let ro = Arc::new(
            MssqlDriver::connect(&live_mssql_profile(true))
                .await
                .expect("connect ro"),
        );
        let ro_err = ro
            .execute("INSERT INTO m4_schema.m4_items (id, code) VALUES (99, N'z')", None)
            .await
            .expect_err("write on ro must fail");
        assert_eq!(ro_err.code(), "read_only_violation");

        let cancel_conn = Arc::new(
            MssqlDriver::connect(&live_mssql_profile(false))
                .await
                .expect("connect cancel_conn"),
        );
        let cancel_query = Arc::clone(&cancel_conn);
        let task = tokio::spawn(async move {
            cancel_query
                .execute("WAITFOR DELAY '00:00:10'", None)
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        cancel_conn.cancel().await.expect("cancel");
        let cancel_res = tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("cancel finishes promptly")
            .expect("join");
        assert_eq!(cancel_res.expect_err("cancelled").code(), "cancelled");

        // Verify recovery after cancellation (ping reconnects cleanly).
        cancel_conn.ping().await.expect("ping recovers after cancel");
        cancel_conn.close().await.expect("close cancel_conn");

        ro.close().await.expect("close ro");
        assert_eq!(
            ro.ping().await.expect_err("ping after close").code(),
            "connection_failed"
        );

        let _ = rw.execute("DROP VIEW IF EXISTS m4_schema.m4_active", None).await;
        let _ = rw.execute("DROP TABLE IF EXISTS m4_schema.m4_items", None).await;
        let _ = rw.execute("DROP TABLE IF EXISTS m4_schema.m4_heap", None).await;
        let _ = rw.execute("DROP SCHEMA IF EXISTS m4_schema", None).await;
        rw.close().await.expect("close rw");
    }
}
