use crate::driver::DbDriver;
use crate::error::DbError;
use crate::types::{
    ColumnInfo, ConnectionProfile, DbKind, EntityKind, EntityRef, EntitySchema, IndexInfo,
    PageRequest, ResultKind, ResultSet, Value,
};
use async_trait::async_trait;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, ErrorCode, InterruptHandle, OpenFlags};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

const DEFAULT_MAX_ROWS: u32 = 1000;
const MAX_ALLOWED_ROWS: u32 = 10_000;

/// Native SQLite implementation of [`DbDriver`] backed by bundled `rusqlite`.
pub struct SqliteDriver {
    conn: Arc<Mutex<Option<Connection>>>,
    interrupt_handle: InterruptHandle,
    read_only: bool,
    known_secrets: Arc<Vec<String>>,
}

impl SqliteDriver {
    /// Opens an in-memory (`":memory:"`) or existing file-backed SQLite database.
    ///
    /// Never creates a missing database file on disk.
    pub async fn connect(profile: &ConnectionProfile) -> Result<Self, DbError> {
        let secrets_owned: Vec<String> = profile
            .known_secrets()
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        let secrets_arc = Arc::new(secrets_owned);

        let raw_path = profile.file_path.as_deref().map(str::trim).unwrap_or("");
        if raw_path.is_empty() {
            let secret_refs = secret_refs(&secrets_arc);
            return Err(DbError::invalid_config(
                "SQLite connection requires a non-empty file_path",
                &secret_refs,
            ));
        }

        let path = raw_path.to_string();
        let read_only = profile.read_only;
        let secrets_for_task = Arc::clone(&secrets_arc);

        let (conn, interrupt_handle) = tokio::task::spawn_blocking(move || {
            let secret_refs = secret_refs(&secrets_for_task);

            let conn = if path == ":memory:" {
                Connection::open_in_memory().map_err(|e| map_open_error(e, &secret_refs))?
            } else {
                let fs_path = Path::new(&path);
                if !fs_path.exists() {
                    return Err(DbError::not_found(
                        format!("SQLite database file not found: {path}"),
                        &secret_refs,
                    ));
                }
                if fs_path.is_dir() {
                    return Err(DbError::invalid_config(
                        format!("SQLite file_path points to a directory: {path}"),
                        &secret_refs,
                    ));
                }

                // Never include SQLITE_OPEN_CREATE so missing files are never created.
                let flags = if read_only {
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
                } else {
                    OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX
                };

                Connection::open_with_flags(fs_path, flags)
                    .map_err(|e| map_open_error(e, &secret_refs))?
            };

            if read_only {
                conn.execute_batch("PRAGMA query_only = ON;")
                    .map_err(|e| map_open_error(e, &secret_refs))?;
            }

            let interrupt_handle = conn.get_interrupt_handle();
            Ok::<(Connection, InterruptHandle), DbError>((conn, interrupt_handle))
        })
        .await
        .map_err(|e| {
            let refs = secret_refs(&secrets_arc);
            DbError::internal(format!("SQLite connect task failed: {e}"), &refs)
        })??;

        Ok(Self {
            conn: Arc::new(Mutex::new(Some(conn))),
            interrupt_handle,
            read_only,
            known_secrets: secrets_arc,
        })
    }

    async fn with_conn<F, T>(&self, f: F) -> Result<T, DbError>
    where
        F: FnOnce(&Connection, &[&str]) -> Result<T, DbError> + Send + 'static,
        T: Send + 'static,
    {
        let conn_arc = Arc::clone(&self.conn);
        let secrets_arc = Arc::clone(&self.known_secrets);

        tokio::task::spawn_blocking(move || {
            let refs = secret_refs(&secrets_arc);
            let guard = conn_arc
                .lock()
                .map_err(|_| DbError::internal("SQLite connection mutex poisoned", &refs))?;
            let conn = guard
                .as_ref()
                .ok_or_else(|| DbError::connection_failed("connection closed", &refs))?;
            f(conn, &refs)
        })
        .await
        .map_err(|e| {
            let refs = secret_refs(&self.known_secrets);
            DbError::internal(format!("SQLite worker task failed: {e}"), &refs)
        })?
    }
}

#[async_trait]
impl DbDriver for SqliteDriver {
    fn kind(&self) -> DbKind {
        DbKind::Sqlite
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    async fn ping(&self) -> Result<(), DbError> {
        self.with_conn(|conn, secrets| {
            let _: i64 = conn
                .query_row("SELECT 1", [], |row| row.get(0))
                .map_err(|e| map_query_error(e, secrets))?;
            Ok(())
        })
        .await
    }

    async fn close(&self) -> Result<(), DbError> {
        let conn_arc = Arc::clone(&self.conn);
        let secrets_arc = Arc::clone(&self.known_secrets);

        tokio::task::spawn_blocking(move || {
            let refs = secret_refs(&secrets_arc);
            let mut guard = conn_arc
                .lock()
                .map_err(|_| DbError::internal("SQLite connection mutex poisoned", &refs))?;
            *guard = None;
            Ok(())
        })
        .await
        .map_err(|e| {
            let refs = secret_refs(&self.known_secrets);
            DbError::internal(format!("SQLite close task failed: {e}"), &refs)
        })?
    }

    async fn list_databases(&self) -> Result<Vec<String>, DbError> {
        self.with_conn(list_attached_databases).await
    }

    async fn list_schemas(&self, _database: Option<&str>) -> Result<Vec<String>, DbError> {
        self.with_conn(|_conn, _secrets| Ok(Vec::new())).await
    }

    async fn list_entities(
        &self,
        database: Option<&str>,
        _schema: Option<&str>,
    ) -> Result<Vec<EntityRef>, DbError> {
        let db_name = normalize_database_name(database);

        self.with_conn(move |conn, secrets| {
            ensure_database_exists(conn, &db_name, secrets)?;
            let sql = format!(
                "SELECT name, type FROM {}.sqlite_master \
                 WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' \
                 ORDER BY type, name",
                quote_ident(&db_name)
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| map_query_error(e, secrets))?;
            let rows = stmt
                .query_map([], |row| {
                    let name: String = row.get(0)?;
                    let obj_type: String = row.get(1)?;
                    Ok((name, obj_type))
                })
                .map_err(|e| map_query_error(e, secrets))?;

            let mut entities = Vec::new();
            for item in rows {
                let (name, obj_type) = item.map_err(|e| map_query_error(e, secrets))?;
                let kind = match obj_type.as_str() {
                    "view" => EntityKind::View,
                    _ => EntityKind::Table,
                };
                entities.push(EntityRef {
                    database: Some(db_name.clone()),
                    schema: None,
                    name,
                    kind,
                });
            }

            Ok(entities)
        })
        .await
    }

    async fn describe(&self, entity: &EntityRef) -> Result<EntitySchema, DbError> {
        let db_name = normalize_database_name(entity.database.as_deref());
        let entity_name = entity.name.clone();

        self.with_conn(move |conn, secrets| {
            let entity_kind = lookup_entity_kind(conn, &db_name, &entity_name, secrets)?;
            let quoted_db = quote_ident(&db_name);
            let quoted_table = quote_ident(&entity_name);

            // Columns and primary key ordinal via PRAGMA table_info.
            let table_info_sql = format!("PRAGMA {quoted_db}.table_info({quoted_table})");
            let mut col_stmt = conn
                .prepare(&table_info_sql)
                .map_err(|e| map_query_error(e, secrets))?;
            let col_rows = col_stmt
                .query_map([], |row| {
                    let name: String = row.get(1)?;
                    let data_type: String = row.get(2)?;
                    let notnull: i64 = row.get(3)?;
                    let default_value: Option<String> = row.get(4)?;
                    let pk_ordinal: i64 = row.get(5)?;
                    Ok((name, data_type, notnull, default_value, pk_ordinal))
                })
                .map_err(|e| map_query_error(e, secrets))?;

            let mut columns = Vec::new();
            let mut pk_cols: Vec<(i64, String)> = Vec::new();
            for row in col_rows {
                let (name, data_type, notnull, default_value, pk_ordinal) =
                    row.map_err(|e| map_query_error(e, secrets))?;
                let is_primary_key = pk_ordinal > 0;
                if is_primary_key {
                    pk_cols.push((pk_ordinal, name.clone()));
                }
                columns.push(ColumnInfo {
                    name,
                    data_type,
                    nullable: notnull == 0,
                    is_primary_key,
                    default_value,
                });
            }
            pk_cols.sort_by_key(|(ord, _)| *ord);
            let primary_key: Vec<String> = pk_cols.into_iter().map(|(_, name)| name).collect();

            // Indexes via PRAGMA index_list + PRAGMA index_info.
            let index_list_sql = format!("PRAGMA {quoted_db}.index_list({quoted_table})");
            let mut idx_stmt = conn
                .prepare(&index_list_sql)
                .map_err(|e| map_query_error(e, secrets))?;
            let idx_rows = idx_stmt
                .query_map([], |row| {
                    let name: String = row.get(1)?;
                    let unique_flag: i64 = row.get(2)?;
                    let origin: String = row.get(3)?;
                    Ok((name, unique_flag != 0, origin == "pk"))
                })
                .map_err(|e| map_query_error(e, secrets))?;

            let mut index_entries = Vec::new();
            for row in idx_rows {
                index_entries.push(row.map_err(|e| map_query_error(e, secrets))?);
            }

            let mut indexes = Vec::with_capacity(index_entries.len());
            for (idx_name, is_unique, is_primary) in index_entries {
                let idx_info_sql =
                    format!("PRAGMA {quoted_db}.index_info({})", quote_ident(&idx_name));
                let mut info_stmt = conn
                    .prepare(&idx_info_sql)
                    .map_err(|e| map_query_error(e, secrets))?;
                let info_rows = info_stmt
                    .query_map([], |row| {
                        let seqno: i64 = row.get(0)?;
                        let col_name: Option<String> = row.get(2)?;
                        Ok((seqno, col_name))
                    })
                    .map_err(|e| map_query_error(e, secrets))?;

                let mut cols_with_seq = Vec::new();
                for row in info_rows {
                    let (seqno, col_name) = row.map_err(|e| map_query_error(e, secrets))?;
                    cols_with_seq.push((seqno, col_name.unwrap_or_else(|| "<expr>".to_string())));
                }
                cols_with_seq.sort_by_key(|(seq, _)| *seq);

                indexes.push(IndexInfo {
                    name: idx_name,
                    columns: cols_with_seq.into_iter().map(|(_, name)| name).collect(),
                    is_unique,
                    is_primary,
                });
            }

            Ok(EntitySchema {
                entity: EntityRef {
                    database: Some(db_name),
                    schema: None,
                    name: entity_name,
                    kind: entity_kind,
                },
                columns,
                indexes,
                primary_key,
                row_count_estimate: None,
            })
        })
        .await
    }

    async fn fetch(&self, entity: &EntityRef, page: PageRequest) -> Result<ResultSet, DbError> {
        let db_name = normalize_database_name(entity.database.as_deref());
        let entity_name = entity.name.clone();
        let page_size = page.clamped_page_size() as usize;
        let offset = page.offset();

        self.with_conn(move |conn, secrets| {
            let start = Instant::now();
            let _ = lookup_entity_kind(conn, &db_name, &entity_name, secrets)?;

            let sql = format!(
                "SELECT * FROM {}.{} LIMIT ?1 OFFSET ?2",
                quote_ident(&db_name),
                quote_ident(&entity_name)
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| map_query_error(e, secrets))?;
            let columns: Vec<String> = stmt.column_names().map(String::from).collect();
            let col_count = columns.len();

            let fetch_limit = (page_size as i64).saturating_add(1);
            let fetch_offset = i64::try_from(offset).unwrap_or(i64::MAX);

            let mut rows_cursor = stmt
                .query(rusqlite::params![fetch_limit, fetch_offset])
                .map_err(|e| map_query_error(e, secrets))?;

            let (rows, has_more) = read_rows(&mut rows_cursor, col_count, page_size, secrets)?;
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
        })
        .await
    }

    async fn execute(&self, query: &str, max_rows: Option<u32>) -> Result<ResultSet, DbError> {
        let trimmed = query.trim().to_string();
        if trimmed.is_empty() {
            let refs = secret_refs(&self.known_secrets);
            return Err(DbError::query_failed("query must not be empty", &refs));
        }

        let limit = max_rows
            .unwrap_or(DEFAULT_MAX_ROWS)
            .clamp(1, MAX_ALLOWED_ROWS) as usize;
        let read_only = self.read_only;

        self.with_conn(move |conn, secrets| {
            let start = Instant::now();

            if read_only && attempts_restricted_pragma_mutation(&trimmed) {
                return Err(DbError::read_only_violation(
                    "modifying read-only pragmas is blocked in read-only mode",
                    secrets,
                ));
            }

            let mut stmt = conn
                .prepare(&trimmed)
                .map_err(|e| map_query_error(e, secrets))?;

            if read_only && !stmt.readonly() {
                return Err(DbError::read_only_violation(
                    "write statements are blocked on a read-only connection",
                    secrets,
                ));
            }

            let col_count = stmt.column_count();
            if col_count > 0 {
                let columns: Vec<String> =
                    stmt.column_names().map(String::from).collect();
                let mut rows_cursor = stmt.query([]).map_err(|e| map_query_error(e, secrets))?;
                let (rows, has_more) = read_rows(&mut rows_cursor, col_count, limit, secrets)?;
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
                let affected = stmt.execute([]).map_err(|e| map_query_error(e, secrets))?;
                Ok(ResultSet {
                    kind: ResultKind::Affected,
                    columns: Vec::new(),
                    rows: Vec::new(),
                    documents: Vec::new(),
                    row_count: 0,
                    affected_rows: Some(affected as u64),
                    total_count: None,
                    has_more: false,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                })
            }
        })
        .await
    }

    async fn cancel(&self) -> Result<(), DbError> {
        // InterruptHandle is independent of the connection mutex and never blocks.
        self.interrupt_handle.interrupt();
        Ok(())
    }
}

fn secret_refs(secrets: &[String]) -> Vec<&str> {
    secrets.iter().map(String::as_str).collect()
}

fn normalize_database_name(database: Option<&str>) -> String {
    match database.map(str::trim) {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => "main".to_string(),
    }
}

/// Safely quotes a SQLite identifier by escaping embedded double quotes.
fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn list_attached_databases(conn: &Connection, secrets: &[&str]) -> Result<Vec<String>, DbError> {
    let mut stmt = conn
        .prepare("PRAGMA database_list")
        .map_err(|e| map_query_error(e, secrets))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| map_query_error(e, secrets))?;

    let mut dbs = Vec::new();
    for item in rows {
        dbs.push(item.map_err(|e| map_query_error(e, secrets))?);
    }
    Ok(dbs)
}

fn ensure_database_exists(
    conn: &Connection,
    db_name: &str,
    secrets: &[&str],
) -> Result<(), DbError> {
    let dbs = list_attached_databases(conn, secrets)?;
    if dbs.iter().any(|d| d.eq_ignore_ascii_case(db_name)) {
        Ok(())
    } else {
        Err(DbError::not_found(
            format!("SQLite database '{db_name}' is not attached"),
            secrets,
        ))
    }
}

fn lookup_entity_kind(
    conn: &Connection,
    db_name: &str,
    entity_name: &str,
    secrets: &[&str],
) -> Result<EntityKind, DbError> {
    ensure_database_exists(conn, db_name, secrets)?;
    let sql = format!(
        "SELECT type FROM {}.sqlite_master WHERE name = ?1 AND type IN ('table', 'view')",
        quote_ident(db_name)
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| map_query_error(e, secrets))?;
    let mut rows = stmt
        .query([entity_name])
        .map_err(|e| map_query_error(e, secrets))?;

    match rows.next().map_err(|e| map_query_error(e, secrets))? {
        Some(row) => {
            let obj_type: String = row.get(0).map_err(|e| map_query_error(e, secrets))?;
            Ok(match obj_type.as_str() {
                "view" => EntityKind::View,
                _ => EntityKind::Table,
            })
        }
        None => Err(DbError::not_found(
            format!("table or view '{db_name}.{entity_name}' not found"),
            secrets,
        )),
    }
}

fn read_rows(
    cursor: &mut rusqlite::Rows<'_>,
    col_count: usize,
    limit: usize,
    secrets: &[&str],
) -> Result<(Vec<Vec<Value>>, bool), DbError> {
    let mut rows = Vec::new();
    let mut has_more = false;

    while let Some(row) = cursor.next().map_err(|e| map_query_error(e, secrets))? {
        if rows.len() >= limit {
            has_more = true;
            break;
        }
        let mut cells = Vec::with_capacity(col_count);
        for idx in 0..col_count {
            let val_ref = row.get_ref(idx).map_err(|e| map_query_error(e, secrets))?;
            cells.push(map_value(val_ref));
        }
        rows.push(cells);
    }

    Ok((rows, has_more))
}

fn map_value(val: ValueRef<'_>) -> Value {
    match val {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Int(i),
        ValueRef::Real(f) => Value::Float(f),
        ValueRef::Text(bytes) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => Value::from_bytes(bytes),
    }
}

fn attempts_restricted_pragma_mutation(sql: &str) -> bool {
    let lower = sql.to_ascii_lowercase();
    if !lower.contains("pragma") {
        return false;
    }
    for pragma in ["query_only", "writable_schema"] {
        if let Some(pos) = lower.find(pragma) {
            let after = lower[pos + pragma.len()..].trim_start();
            if after.starts_with('=') || after.starts_with('(') {
                return true;
            }
        }
    }
    false
}

fn map_open_error(err: rusqlite::Error, secrets: &[&str]) -> DbError {
    if let Some(code) = err.sqlite_error_code() {
        match code {
            ErrorCode::CannotOpen => return DbError::not_found(err.to_string(), secrets),
            ErrorCode::OperationInterrupted => return DbError::cancelled(),
            ErrorCode::ReadOnly => return DbError::read_only_violation(err.to_string(), secrets),
            _ => {}
        }
    }
    DbError::connection_failed(err.to_string(), secrets)
}

fn map_query_error(err: rusqlite::Error, secrets: &[&str]) -> DbError {
    if let Some(code) = err.sqlite_error_code() {
        match code {
            ErrorCode::OperationInterrupted => return DbError::cancelled(),
            ErrorCode::ReadOnly => return DbError::read_only_violation(err.to_string(), secrets),
            _ => {}
        }
    }
    DbError::query_failed(err.to_string(), secrets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{connect, test_connection};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDbPath(PathBuf);

    impl TempDbPath {
        fn new(label: &str) -> Self {
            let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let path = std::env::temp_dir().join(format!("db_browser_{label}_{pid}_{n}.sqlite"));
            let _ = std::fs::remove_file(&path);
            Self(path)
        }

        fn as_str(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
    }

    impl Drop for TempDbPath {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn sqlite_profile(file_path: Option<&str>, read_only: bool) -> ConnectionProfile {
        ConnectionProfile {
            id: "sqlite-test".to_string(),
            name: "SQLite Test".to_string(),
            kind: DbKind::Sqlite,
            file_path: file_path.map(ToOwned::to_owned),
            read_only,
            ..Default::default()
        }
    }

    async fn seed_sample_schema(driver: &dyn DbDriver) {
        driver
            .execute(
                "CREATE TABLE users (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    email TEXT NOT NULL UNIQUE,
                    score REAL DEFAULT 0.5,
                    bio TEXT,
                    avatar BLOB
                )",
                None,
            )
            .await
            .expect("create users");

        driver
            .execute(
                "CREATE INDEX idx_users_score ON users (score)",
                None,
            )
            .await
            .expect("create index");

        driver
            .execute(
                "CREATE TABLE memberships (
                    org_id INTEGER NOT NULL,
                    user_id INTEGER NOT NULL,
                    role TEXT NOT NULL DEFAULT 'member',
                    PRIMARY KEY (org_id, user_id)
                )",
                None,
            )
            .await
            .expect("create memberships");

        driver
            .execute(
                "CREATE VIEW active_users AS SELECT id, email FROM users",
                None,
            )
            .await
            .expect("create view");
    }

    #[tokio::test]
    async fn connect_and_ping_in_memory_and_temp_file() {
        // In-memory connect + test_connection.
        let mem_profile = sqlite_profile(Some(":memory:"), true);
        test_connection(&mem_profile)
            .await
            .expect("in-memory test_connection");

        let mem_driver = connect(&mem_profile).await.expect("connect :memory:");
        assert_eq!(mem_driver.kind(), DbKind::Sqlite);
        assert!(mem_driver.is_read_only());
        mem_driver.ping().await.expect("ping :memory:");
        mem_driver.close().await.expect("close :memory:");

        // Temporary file DB created via rusqlite directly, then opened through our driver.
        let temp = TempDbPath::new("ping_file");
        {
            let seed = Connection::open(&temp.0).expect("create temp sqlite file");
            seed.execute_batch("CREATE TABLE probe (id INTEGER PRIMARY KEY);")
                .expect("seed probe");
        }

        let file_profile = sqlite_profile(Some(&temp.as_str()), true);
        test_connection(&file_profile)
            .await
            .expect("temp file test_connection");
    }

    #[tokio::test]
    async fn list_databases_schemas_and_entities_exclude_sqlite_internal_tables() {
        let driver = connect(&sqlite_profile(Some(":memory:"), false))
            .await
            .expect("connect");
        seed_sample_schema(driver.as_ref()).await;

        // Insert one row so SQLite materializes sqlite_sequence for AUTOINCREMENT.
        driver
            .execute("INSERT INTO users (email) VALUES ('a@example.com')", None)
            .await
            .expect("insert user");

        let dbs = driver.list_databases().await.expect("list_databases");
        assert!(dbs.iter().any(|d| d == "main"), "expected 'main' in {dbs:?}");

        let schemas = driver
            .list_schemas(Some("main"))
            .await
            .expect("list_schemas");
        assert!(schemas.is_empty());

        let entities = driver
            .list_entities(None, None)
            .await
            .expect("list_entities");
        let names: Vec<(&str, EntityKind)> = entities
            .iter()
            .map(|e| (e.name.as_str(), e.kind))
            .collect();

        assert_eq!(
            names,
            vec![
                ("memberships", EntityKind::Table),
                ("users", EntityKind::Table),
                ("active_users", EntityKind::View),
            ]
        );
        assert!(
            entities.iter().all(|e| !e.name.starts_with("sqlite_")),
            "internal sqlite_* tables must be excluded: {entities:?}"
        );
    }

    #[tokio::test]
    async fn describe_returns_columns_composite_pk_and_indexes() {
        let driver = connect(&sqlite_profile(Some(":memory:"), false))
            .await
            .expect("connect");
        seed_sample_schema(driver.as_ref()).await;

        let users_ref = EntityRef {
            database: Some("main".to_string()),
            schema: None,
            name: "users".to_string(),
            kind: EntityKind::Table,
        };
        let users_schema = driver.describe(&users_ref).await.expect("describe users");
        assert_eq!(users_schema.primary_key, vec!["id"]);
        assert_eq!(users_schema.columns.len(), 5);

        let email_col = users_schema
            .columns
            .iter()
            .find(|c| c.name == "email")
            .expect("email column");
        assert_eq!(email_col.data_type, "TEXT");
        assert!(!email_col.nullable);
        assert!(!email_col.is_primary_key);

        let score_col = users_schema
            .columns
            .iter()
            .find(|c| c.name == "score")
            .expect("score column");
        assert_eq!(score_col.data_type, "REAL");
        assert!(score_col.nullable);
        assert_eq!(score_col.default_value.as_deref(), Some("0.5"));

        // Non-unique explicit index + unique autoindex on email.
        let score_idx = users_schema
            .indexes
            .iter()
            .find(|i| i.name == "idx_users_score")
            .expect("idx_users_score");
        assert_eq!(score_idx.columns, vec!["score"]);
        assert!(!score_idx.is_unique);
        assert!(!score_idx.is_primary);

        let unique_email_idx = users_schema
            .indexes
            .iter()
            .find(|i| i.is_unique && i.columns == vec!["email"])
            .expect("unique index on email");
        assert!(!unique_email_idx.is_primary);

        // Composite primary key ordering.
        let mem_ref = EntityRef {
            database: None,
            schema: None,
            name: "memberships".to_string(),
            kind: EntityKind::Table,
        };
        let mem_schema = driver.describe(&mem_ref).await.expect("describe memberships");
        assert_eq!(mem_schema.primary_key, vec!["org_id", "user_id"]);
        assert!(mem_schema
            .indexes
            .iter()
            .any(|i| i.is_primary && i.is_unique && i.columns == vec!["org_id", "user_id"]));
    }

    #[tokio::test]
    async fn fetch_handles_paging_and_all_five_sqlite_storage_classes() {
        let driver = connect(&sqlite_profile(Some(":memory:"), false))
            .await
            .expect("connect");

        driver
            .execute(
                "CREATE TABLE items (
                    id INTEGER PRIMARY KEY,
                    v_null TEXT,
                    v_int INTEGER,
                    v_real REAL,
                    v_text TEXT,
                    v_blob BLOB
                )",
                None,
            )
            .await
            .expect("create items");

        for i in 1..=5 {
            driver
                .execute(
                    &format!(
                        "INSERT INTO items (id, v_null, v_int, v_real, v_text, v_blob) \
                         VALUES ({i}, NULL, {}, {}.5, 'row-{i}', X'616263')",
                        i * 10,
                        i
                    ),
                    None,
                )
                .await
                .expect("insert item");
        }

        let entity = EntityRef {
            database: Some("main".to_string()),
            schema: None,
            name: "items".to_string(),
            kind: EntityKind::Table,
        };

        // Page 0 (2 rows, more exist).
        let p0 = driver
            .fetch(&entity, PageRequest { page: 0, page_size: 2 })
            .await
            .expect("page 0");
        assert_eq!(p0.kind, ResultKind::Tabular);
        assert_eq!(
            p0.columns,
            vec!["id", "v_null", "v_int", "v_real", "v_text", "v_blob"]
        );
        assert_eq!(p0.row_count, 2);
        assert!(p0.has_more);
        assert_eq!(
            p0.rows[0],
            vec![
                Value::Int(1),
                Value::Null,
                Value::Int(10),
                Value::Float(1.5),
                Value::String("row-1".to_string()),
                Value::from_bytes(b"abc"),
            ]
        );

        // Middle page (page 1 -> rows 3, 4; row 5 remains).
        let p1 = driver
            .fetch(&entity, PageRequest { page: 1, page_size: 2 })
            .await
            .expect("page 1");
        assert_eq!(p1.row_count, 2);
        assert!(p1.has_more);
        assert_eq!(p1.rows[0][0], Value::Int(3));

        // Last page (page 2 -> row 5 only; no more).
        let p2 = driver
            .fetch(&entity, PageRequest { page: 2, page_size: 2 })
            .await
            .expect("page 2");
        assert_eq!(p2.row_count, 1);
        assert!(!p2.has_more);
        assert_eq!(p2.rows[0][0], Value::Int(5));

        // Out-of-range page -> 0 rows, columns preserved, has_more == false.
        let p3 = driver
            .fetch(&entity, PageRequest { page: 5, page_size: 2 })
            .await
            .expect("page 5");
        assert_eq!(p3.row_count, 0);
        assert!(!p3.has_more);
        assert_eq!(p3.columns.len(), 6);
    }

    #[tokio::test]
    async fn execute_handles_truncation_empty_select_and_dml_affected_rows() {
        let driver = connect(&sqlite_profile(Some(":memory:"), false))
            .await
            .expect("connect");

        let ddl = driver
            .execute("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT)", None)
            .await
            .expect("create notes");
        assert_eq!(ddl.kind, ResultKind::Affected);

        let ins = driver
            .execute(
                "INSERT INTO notes (body) VALUES ('one'), ('two'), ('three'), ('four')",
                None,
            )
            .await
            .expect("insert 4 rows");
        assert_eq!(ins.kind, ResultKind::Affected);
        assert_eq!(ins.affected_rows, Some(4));

        // Truncated SELECT via max_rows.
        let truncated = driver
            .execute("SELECT id, body FROM notes ORDER BY id", Some(2))
            .await
            .expect("select truncated");
        assert_eq!(truncated.kind, ResultKind::Tabular);
        assert_eq!(truncated.columns, vec!["id", "body"]);
        assert_eq!(truncated.row_count, 2);
        assert!(truncated.has_more);

        // 0-row SELECT preserves column names.
        let empty = driver
            .execute("SELECT id, body FROM notes WHERE id < 0", None)
            .await
            .expect("empty select");
        assert_eq!(empty.kind, ResultKind::Tabular);
        assert_eq!(empty.columns, vec!["id", "body"]);
        assert_eq!(empty.row_count, 0);
        assert!(!empty.has_more);

        // UPDATE and DELETE affected_rows.
        let upd = driver
            .execute("UPDATE notes SET body = 'updated' WHERE id <= 2", None)
            .await
            .expect("update");
        assert_eq!(upd.kind, ResultKind::Affected);
        assert_eq!(upd.affected_rows, Some(2));

        let del = driver
            .execute("DELETE FROM notes WHERE id = 4", None)
            .await
            .expect("delete");
        assert_eq!(del.kind, ResultKind::Affected);
        assert_eq!(del.affected_rows, Some(1));
    }

    #[tokio::test]
    async fn failure_missing_file_returns_not_found_and_does_not_create_file() {
        let missing = TempDbPath::new("must_not_exist");
        assert!(!missing.0.exists());

        let err = match connect(&sqlite_profile(Some(&missing.as_str()), false)).await {
            Ok(_) => panic!("missing file must fail to connect"),
            Err(e) => e,
        };
        assert_eq!(err.code(), "not_found");
        assert!(
            !missing.0.exists(),
            "connect() must NEVER create a missing SQLite file"
        );
    }

    #[tokio::test]
    async fn failure_empty_file_path_returns_invalid_config() {
        for path in [None, Some(""), Some("   ")] {
            let err = match connect(&sqlite_profile(path, true)).await {
                Ok(_) => panic!("empty file_path must return InvalidConfig"),
                Err(e) => e,
            };
            assert_eq!(err.code(), "invalid_config");
        }
    }

    #[tokio::test]
    async fn failure_invalid_or_empty_sql_returns_query_failed() {
        let driver = connect(&sqlite_profile(Some(":memory:"), true))
            .await
            .expect("connect");

        let bad = driver
            .execute("SELEC * FORM nope", None)
            .await
            .expect_err("bad SQL should fail");
        assert_eq!(bad.code(), "query_failed");

        let empty = driver
            .execute("   \n\t  ", None)
            .await
            .expect_err("whitespace SQL should fail");
        assert_eq!(empty.code(), "query_failed");
    }

    #[tokio::test]
    async fn failure_describe_and_fetch_missing_table_return_not_found() {
        let driver = connect(&sqlite_profile(Some(":memory:"), true))
            .await
            .expect("connect");
        let missing_entity = EntityRef {
            database: Some("main".to_string()),
            schema: None,
            name: "does_not_exist".to_string(),
            kind: EntityKind::Table,
        };

        let desc_err = driver
            .describe(&missing_entity)
            .await
            .expect_err("describe missing table");
        assert_eq!(desc_err.code(), "not_found");

        let fetch_err = driver
            .fetch(&missing_entity, PageRequest::default())
            .await
            .expect_err("fetch missing table");
        assert_eq!(fetch_err.code(), "not_found");
    }

    #[tokio::test]
    async fn failure_writes_on_read_only_connection_return_read_only_violation() {
        // 1. In-memory read-only connection.
        let mem = connect(&sqlite_profile(Some(":memory:"), true))
            .await
            .expect("connect :memory: ro");
        for stmt in [
            "CREATE TABLE t (id INTEGER)",
            "PRAGMA query_only = OFF",
        ] {
            let err = mem
                .execute(stmt, None)
                .await
                .expect_err("write on read-only :memory: must fail");
            assert_eq!(err.code(), "read_only_violation", "stmt: {stmt}");
        }

        // 2. File-backed read-only connection with an existing table.
        let temp = TempDbPath::new("readonly_file");
        {
            let seed = Connection::open(&temp.0).expect("seed file");
            seed.execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);")
                .expect("create table");
        }

        let ro_driver = connect(&sqlite_profile(Some(&temp.as_str()), true))
            .await
            .expect("connect file ro");

        for stmt in [
            "INSERT INTO items (id, name) VALUES (1, 'x')",
            "UPDATE items SET name = 'y'",
            "DELETE FROM items",
            "DROP TABLE items",
        ] {
            let err = ro_driver
                .execute(stmt, None)
                .await
                .expect_err("write on read-only file DB must fail");
            assert_eq!(err.code(), "read_only_violation", "stmt: {stmt}");
        }
    }

    #[tokio::test]
    async fn lifecycle_close_rejects_subsequent_ops_and_cancel_interrupts_without_deadlock() {
        let driver = Arc::new(
            SqliteDriver::connect(&sqlite_profile(Some(":memory:"), true))
                .await
                .expect("connect"),
        );

        // Idle cancel succeeds without deadlocking.
        driver.cancel().await.expect("idle cancel");

        // Interrupt a running query via cancel() without deadlocking.
        let driver_for_query = Arc::clone(&driver);
        let query_task = tokio::spawn(async move {
            driver_for_query
                .execute(
                    "WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM cnt) \
                     SELECT sum(x) FROM cnt",
                    None,
                )
                .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        driver.cancel().await.expect("active cancel");

        let query_result = tokio::time::timeout(std::time::Duration::from_secs(5), query_task)
            .await
            .expect("cancelled query must finish promptly")
            .expect("join query task");
        let cancel_err = query_result.expect_err("interrupted query must return error");
        assert_eq!(cancel_err.code(), "cancelled");

        // Close succeeds and is idempotent; subsequent operations fail cleanly.
        driver.close().await.expect("first close");
        driver.close().await.expect("second close");

        let ping_err = driver.ping().await.expect_err("ping after close");
        assert_eq!(ping_err.code(), "connection_failed");

        let exec_err = driver
            .execute("SELECT 1", None)
            .await
            .expect_err("execute after close");
        assert_eq!(exec_err.code(), "connection_failed");
    }
}
