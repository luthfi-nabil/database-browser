use crate::driver::DbDriver;
use crate::drivers::common::{clamp_max_rows, parse_connect_timeout, require_host, secret_refs};
use crate::error::DbError;
use crate::types::{
    ColumnInfo, ConnectionProfile, DbKind, EntityKind, EntityRef, EntitySchema, IndexInfo,
    PageRequest, ResultKind, ResultSet, TlsMode,
};
use async_trait::async_trait;
use futures_util::TryStreamExt;
use mongodb::bson::{doc, Bson, Document};
use mongodb::error::{Error as MongoError, ErrorKind};
use mongodb::options::{ClientOptions, Credential, ServerAddress, Tls, TlsOptions};
use mongodb::{Client, Database};
use serde::Deserialize;
use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

const DEFAULT_MONGO_PORT: u16 = 27017;
const SAMPLE_DOCUMENT_LIMIT: i64 = 100;

const READ_ONLY_COMMANDS: &[&str] = &[
    "find",
    "aggregate",
    "count",
    "countdocuments",
    "distinct",
    "listcollections",
    "listindexes",
    "collstats",
    "dbstats",
    "ping",
    "explain",
];

const KNOWN_WRITE_ENVELOPE_KEYS: &[&str] = &[
    "insert",
    "insertone",
    "insertmany",
    "update",
    "updateone",
    "updatemany",
    "replaceone",
    "delete",
    "deleteone",
    "deletemany",
    "findandmodify",
    "findoneandupdate",
    "findoneandreplace",
    "findoneanddelete",
    "bulkwrite",
    "drop",
    "dropdatabase",
    "dropindexes",
    "dropindex",
    "create",
    "createindexes",
    "createindex",
    "renamecollection",
];

/// Native pure-Rust MongoDB driver backed by `mongodb` + `rustls`.
pub struct MongoDriver {
    client: Mutex<Option<Client>>,
    default_database: Option<String>,
    read_only: bool,
    cancel_token: StdMutex<CancellationToken>,
    known_secrets: Arc<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MongoFindSpec {
    pub database: Option<String>,
    pub collection: String,
    pub filter: Document,
    pub projection: Option<Document>,
    pub sort: Option<Document>,
    pub limit: Option<u64>,
    pub skip: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MongoOperation {
    Find(Box<MongoFindSpec>),
    Aggregate {
        database: Option<String>,
        collection: String,
        pipeline: Vec<Document>,
    },
    Command {
        database: Option<String>,
        command: Document,
    },
}

impl MongoDriver {
    /// Connects to a MongoDB server using pure-Rust `mongodb` and `rustls`.
    ///
    /// Performs an eager `ping` command so unreachable hosts and bad credentials
    /// fail deterministically during `connect()`.
    pub async fn connect(profile: &ConnectionProfile) -> Result<Self, DbError> {
        let secrets_owned: Vec<String> = profile
            .known_secrets()
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        let secrets_arc = Arc::new(secrets_owned);
        let refs = secret_refs(&secrets_arc);

        let host = require_host(profile, &refs)?;
        let port = profile.port.unwrap_or(DEFAULT_MONGO_PORT);
        let connect_timeout = parse_connect_timeout(profile, &refs)?;
        let default_database = profile
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let client = dial_mongo(profile, &host, port, connect_timeout, &refs).await?;

        Ok(Self {
            client: Mutex::new(Some(client)),
            default_database,
            read_only: profile.read_only,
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

    async fn active_client(&self, secrets: &[&str]) -> Result<Client, DbError> {
        let guard = self.client.lock().await;
        guard
            .as_ref()
            .cloned()
            .ok_or_else(|| DbError::connection_failed("connection closed", secrets))
    }

    fn resolve_database(
        &self,
        client: &Client,
        explicit: Option<&str>,
        secrets: &[&str],
    ) -> Result<(String, Database), DbError> {
        let name = explicit
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| self.default_database.clone())
            .ok_or_else(|| {
                DbError::invalid_config(
                    "MongoDB operation requires a non-empty database name",
                    secrets,
                )
            })?;
        let db = client.database(&name);
        Ok((name, db))
    }
}

#[async_trait]
impl DbDriver for MongoDriver {
    fn kind(&self) -> DbKind {
        DbKind::Mongo
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    async fn ping(&self) -> Result<(), DbError> {
        let refs = self.secrets();
        let client = self.active_client(&refs).await?;
        client
            .database("admin")
            .run_command(doc! { "ping": 1 })
            .await
            .map_err(|e| map_mongo_error(&e, false, &refs))?;
        Ok(())
    }

    async fn close(&self) -> Result<(), DbError> {
        let _ = self.cancel().await;
        let mut guard = self.client.lock().await;
        *guard = None;
        Ok(())
    }

    async fn list_databases(&self) -> Result<Vec<String>, DbError> {
        let refs = self.secrets();
        let client = self.active_client(&refs).await?;
        let mut names = client
            .list_database_names()
            .await
            .map_err(|e| map_mongo_error(&e, false, &refs))?;
        names.sort();
        Ok(names)
    }

    async fn list_schemas(&self, _database: Option<&str>) -> Result<Vec<String>, DbError> {
        let refs = self.secrets();
        let _ = self.active_client(&refs).await?;
        Ok(Vec::new())
    }

    async fn list_entities(
        &self,
        database: Option<&str>,
        _schema: Option<&str>,
    ) -> Result<Vec<EntityRef>, DbError> {
        let refs = self.secrets();
        let client = self.active_client(&refs).await?;
        let (db_name, db) = self.resolve_database(&client, database, &refs)?;

        let mut names = db
            .list_collection_names()
            .await
            .map_err(|e| map_mongo_error(&e, false, &refs))?;
        names.retain(|n| !n.starts_with("system."));
        names.sort();

        Ok(names
            .into_iter()
            .map(|name| EntityRef {
                database: Some(db_name.clone()),
                schema: None,
                name,
                kind: EntityKind::Collection,
            })
            .collect())
    }

    async fn describe(&self, entity: &EntityRef) -> Result<EntitySchema, DbError> {
        let refs = self.secrets();
        let client = self.active_client(&refs).await?;
        let coll_name = require_collection_name(&entity.name, &refs)?;
        let (db_name, db) = self.resolve_database(&client, entity.database.as_deref(), &refs)?;

        ensure_collection_exists(&db, &db_name, &coll_name, &refs).await?;

        let collection = db.collection::<Document>(&coll_name);

        // 1. Sample up to 100 documents to infer top-level field names and BSON types.
        let mut cursor = collection
            .find(doc! {})
            .limit(SAMPLE_DOCUMENT_LIMIT)
            .await
            .map_err(|e| map_mongo_error(&e, false, &refs))?;

        let mut sampled = Vec::new();
        while let Some(doc) = cursor
            .try_next()
            .await
            .map_err(|e| map_mongo_error(&e, false, &refs))?
        {
            sampled.push(doc);
        }
        let columns = infer_schema_from_documents(&sampled);

        // 2. List indexes.
        let mut idx_cursor = collection
            .list_indexes()
            .await
            .map_err(|e| map_mongo_error(&e, false, &refs))?;
        let mut indexes = Vec::new();
        while let Some(model) = idx_cursor
            .try_next()
            .await
            .map_err(|e| map_mongo_error(&e, false, &refs))?
        {
            let cols: Vec<String> = model.keys.keys().cloned().collect();
            let name = model
                .options
                .as_ref()
                .and_then(|o| o.name.clone())
                .unwrap_or_else(|| cols.join("_"));
            let is_primary = name == "_id_";
            let is_unique = is_primary
                || model
                    .options
                    .as_ref()
                    .and_then(|o| o.unique)
                    .unwrap_or(false);
            indexes.push(IndexInfo {
                name,
                columns: cols,
                is_unique,
                is_primary,
            });
        }

        // 3. Best-effort estimated document count.
        let row_count_estimate = collection.estimated_document_count().await.ok();

        Ok(EntitySchema {
            entity: EntityRef {
                database: Some(db_name),
                schema: None,
                name: coll_name,
                kind: EntityKind::Collection,
            },
            columns,
            indexes,
            primary_key: vec!["_id".to_string()],
            row_count_estimate,
        })
    }

    async fn fetch(&self, entity: &EntityRef, page: PageRequest) -> Result<ResultSet, DbError> {
        let refs = self.secrets();
        let token = self.current_cancel_token();
        let client = self.active_client(&refs).await?;
        let coll_name = require_collection_name(&entity.name, &refs)?;
        let (db_name, db) = self.resolve_database(&client, entity.database.as_deref(), &refs)?;

        let start = Instant::now();
        ensure_collection_exists(&db, &db_name, &coll_name, &refs).await?;

        let page_size = page.clamped_page_size() as usize;
        let fetch_limit = (page_size as i64).saturating_add(1);
        let skip = page.offset();
        let collection = db.collection::<Document>(&coll_name);

        let (documents, has_more) = match token
            .run_until_cancelled(async {
                let cursor = collection
                    .find(doc! {})
                    .skip(skip)
                    .limit(fetch_limit)
                    .await
                    .map_err(|e| map_mongo_error(&e, false, &refs))?;
                collect_document_cursor(cursor, page_size, &refs).await
            })
            .await
        {
            Some(res) => res?,
            None => return Err(DbError::cancelled()),
        };

        let row_count = documents.len();
        Ok(ResultSet {
            kind: ResultKind::Document,
            columns: Vec::new(),
            rows: Vec::new(),
            documents,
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

        let op = parse_mongo_query(trimmed, self.read_only, &refs)?;
        let limit = clamp_max_rows(max_rows);
        let token = self.current_cancel_token();
        let client = self.active_client(&refs).await?;
        let start = Instant::now();

        let (documents, has_more) = match token
            .run_until_cancelled(async {
                match op {
                    MongoOperation::Find(spec) => {
                        let MongoFindSpec {
                            database,
                            collection,
                            filter,
                            projection,
                            sort,
                            limit: user_limit,
                            skip,
                        } = *spec;
                        let (_db_name, db) =
                            self.resolve_database(&client, database.as_deref(), &refs)?;
                        let coll = db.collection::<Document>(&collection);

                        let effective_limit = match user_limit {
                            Some(ul) => (ul as usize).min(limit),
                            None => limit,
                        };
                        let probe_limit = match user_limit {
                            Some(ul) if (ul as usize) < limit => ul as i64,
                            _ => (effective_limit as i64).saturating_add(1),
                        };

                        let mut action = coll.find(filter).limit(probe_limit);
                        if let Some(proj) = projection {
                            action = action.projection(proj);
                        }
                        if let Some(s) = sort {
                            action = action.sort(s);
                        }
                        if let Some(sk) = skip {
                            action = action.skip(sk);
                        }

                        let cursor = action
                            .await
                            .map_err(|e| map_mongo_error(&e, false, &refs))?;
                        collect_document_cursor(cursor, effective_limit, &refs).await
                    }
                    MongoOperation::Aggregate {
                        database,
                        collection,
                        pipeline,
                    } => {
                        let (_db_name, db) =
                            self.resolve_database(&client, database.as_deref(), &refs)?;
                        let coll = db.collection::<Document>(&collection);
                        let cursor = coll
                            .aggregate(pipeline)
                            .await
                            .map_err(|e| map_mongo_error(&e, false, &refs))?;
                        collect_document_cursor(cursor, limit, &refs).await
                    }
                    MongoOperation::Command { database, command } => {
                        let db_target = database
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .or(self.default_database.as_deref())
                            .unwrap_or("admin");
                        let db = client.database(db_target);
                        let res = db
                            .run_command(command)
                            .await
                            .map_err(|e| map_mongo_error(&e, false, &refs))?;
                        Ok((vec![Bson::Document(res).into_relaxed_extjson()], false))
                    }
                }
            })
            .await
        {
            Some(res) => res?,
            None => return Err(DbError::cancelled()),
        };

        let row_count = documents.len();
        Ok(ResultSet {
            kind: ResultKind::Document,
            columns: Vec::new(),
            rows: Vec::new(),
            documents,
            row_count,
            affected_rows: None,
            total_count: None,
            has_more,
            elapsed_ms: start.elapsed().as_millis() as u64,
        })
    }

    async fn cancel(&self) -> Result<(), DbError> {
        let mut token_guard = self.cancel_token.lock().expect("cancel token mutex");
        token_guard.cancel();
        *token_guard = CancellationToken::new();
        Ok(())
    }
}

async fn dial_mongo(
    profile: &ConnectionProfile,
    host: &str,
    port: u16,
    connect_timeout: Duration,
    secrets: &[&str],
) -> Result<Client, DbError> {
    match profile.tls {
        TlsMode::Disabled => {
            dial_mongo_once(profile, host, port, connect_timeout, Tls::Disabled, secrets).await
        }
        TlsMode::Prefer => {
            let tls_opts = TlsOptions::builder()
                .allow_invalid_certificates(true)
                .build();
            match dial_mongo_once_raw(
                profile,
                host,
                port,
                connect_timeout,
                Tls::Enabled(tls_opts),
                secrets,
            )
            .await
            {
                Ok(client) => Ok(client),
                Err(MongoDialError::Timeout(e)) => Err(e),
                Err(MongoDialError::Driver(e)) => {
                    if is_auth_error(&e) || is_connection_refused(&e) {
                        return Err(map_mongo_error(&e, true, secrets));
                    }
                    // Fallback to plaintext only for TlsMode::Prefer when server does not speak TLS.
                    dial_mongo_once(profile, host, port, connect_timeout, Tls::Disabled, secrets)
                        .await
                }
            }
        }
        TlsMode::Require => {
            let tls_opts = TlsOptions::builder()
                .allow_invalid_certificates(true)
                .build();
            dial_mongo_once(
                profile,
                host,
                port,
                connect_timeout,
                Tls::Enabled(tls_opts),
                secrets,
            )
            .await
        }
        TlsMode::VerifyCa | TlsMode::VerifyFull => {
            let tls_opts = TlsOptions::builder().build();
            dial_mongo_once(
                profile,
                host,
                port,
                connect_timeout,
                Tls::Enabled(tls_opts),
                secrets,
            )
            .await
        }
    }
}

enum MongoDialError {
    Driver(MongoError),
    Timeout(DbError),
}

async fn dial_mongo_once(
    profile: &ConnectionProfile,
    host: &str,
    port: u16,
    connect_timeout: Duration,
    tls: Tls,
    secrets: &[&str],
) -> Result<Client, DbError> {
    dial_mongo_once_raw(profile, host, port, connect_timeout, tls, secrets)
        .await
        .map_err(|err| match err {
            MongoDialError::Driver(e) => map_mongo_error(&e, true, secrets),
            MongoDialError::Timeout(e) => e,
        })
}

async fn dial_mongo_once_raw(
    profile: &ConnectionProfile,
    host: &str,
    port: u16,
    connect_timeout: Duration,
    tls: Tls,
    secrets: &[&str],
) -> Result<Client, MongoDialError> {
    let mut opts = ClientOptions::builder()
        .hosts(vec![ServerAddress::Tcp {
            host: host.to_string(),
            port: Some(port),
        }])
        .connect_timeout(connect_timeout)
        .server_selection_timeout(connect_timeout)
        .direct_connection(true)
        .app_name("database-browser".to_string())
        .tls(tls)
        .build();

    if let Some(username) = profile
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let auth_source = profile
            .options
            .get("auth_source")
            .or_else(|| profile.options.get("authSource"))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("admin")
            .to_string();

        opts.credential = Some(
            Credential::builder()
                .username(username.to_string())
                .password(profile.password.clone())
                .source(auth_source)
                .build(),
        );
    }

    let client = Client::with_options(opts).map_err(MongoDialError::Driver)?;

    tokio::time::timeout(
        connect_timeout,
        client.database("admin").run_command(doc! { "ping": 1 }),
    )
    .await
    .map_err(|_| {
        MongoDialError::Timeout(DbError::connection_failed(
            format!(
                "timed out connecting to MongoDB at {host}:{port} after {}s",
                connect_timeout.as_secs()
            ),
            secrets,
        ))
    })?
    .map_err(MongoDialError::Driver)?;

    Ok(client)
}

fn require_collection_name(name: &str, secrets: &[&str]) -> Result<String, DbError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(DbError::invalid_config(
            "MongoDB collection name must not be empty",
            secrets,
        ));
    }
    Ok(trimmed.to_string())
}

async fn ensure_collection_exists(
    db: &Database,
    db_name: &str,
    coll_name: &str,
    secrets: &[&str],
) -> Result<(), DbError> {
    let names = db
        .list_collection_names()
        .await
        .map_err(|e| map_mongo_error(&e, false, secrets))?;
    if !names.iter().any(|n| n == coll_name) {
        return Err(DbError::not_found(
            format!("collection '{db_name}.{coll_name}' not found"),
            secrets,
        ));
    }
    Ok(())
}

async fn collect_document_cursor(
    mut cursor: mongodb::Cursor<Document>,
    limit: usize,
    secrets: &[&str],
) -> Result<(Vec<JsonValue>, bool), DbError> {
    let mut docs = Vec::new();
    let mut has_more = false;

    while let Some(doc) = cursor
        .try_next()
        .await
        .map_err(|e| map_mongo_error(&e, false, secrets))?
    {
        if docs.len() >= limit {
            has_more = true;
            break;
        }
        docs.push(Bson::Document(doc).into_relaxed_extjson());
    }

    Ok((docs, has_more))
}

/// Aggregates top-level field names, observed BSON types, and nullability from sampled documents.
pub(crate) fn infer_schema_from_documents(docs: &[Document]) -> Vec<ColumnInfo> {
    let total = docs.len();
    if total == 0 {
        return Vec::new();
    }

    let mut fields: BTreeMap<String, (BTreeSet<&'static str>, usize)> = BTreeMap::new();
    for doc in docs {
        for (key, value) in doc.iter() {
            let entry = fields
                .entry(key.clone())
                .or_insert_with(|| (BTreeSet::new(), 0));
            entry.0.insert(bson_type_name(value));
            entry.1 += 1;
        }
    }

    let mut ordered_keys: Vec<String> = Vec::with_capacity(fields.len());
    if fields.contains_key("_id") {
        ordered_keys.push("_id".to_string());
    }
    for key in fields.keys() {
        if key != "_id" {
            ordered_keys.push(key.clone());
        }
    }

    ordered_keys
        .into_iter()
        .map(|name| {
            let (types, seen_count) = &fields[&name];
            let has_null = types.contains("Null");
            let data_type = types.iter().copied().collect::<Vec<_>>().join(" | ");
            let is_primary_key = name == "_id";
            let nullable = has_null || *seen_count < total;
            ColumnInfo {
                name,
                data_type,
                nullable,
                is_primary_key,
                default_value: None,
            }
        })
        .collect()
}

fn bson_type_name(val: &Bson) -> &'static str {
    match val {
        Bson::Double(_) => "Double",
        Bson::String(_) => "String",
        Bson::Array(_) => "Array",
        Bson::Document(_) => "Document",
        Bson::Boolean(_) => "Bool",
        Bson::Null => "Null",
        Bson::RegularExpression(_) => "Regex",
        Bson::JavaScriptCode(_) => "JavaScript",
        Bson::JavaScriptCodeWithScope(_) => "JavaScriptWithScope",
        Bson::Int32(_) => "Int32",
        Bson::Int64(_) => "Int64",
        Bson::Timestamp(_) => "Timestamp",
        Bson::Binary(_) => "Binary",
        Bson::ObjectId(_) => "ObjectId",
        Bson::DateTime(_) => "DateTime",
        Bson::Symbol(_) => "Symbol",
        Bson::Decimal128(_) => "Decimal128",
        Bson::Undefined => "Undefined",
        Bson::MaxKey => "MaxKey",
        Bson::MinKey => "MinKey",
        Bson::DbPointer(_) => "DbPointer",
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FindField {
    Collection(String),
    Filter(Document),
    Other(#[allow(dead_code)] JsonValue),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AggregateField {
    Collection(String),
    Pipeline(Vec<Document>),
    Other(#[allow(dead_code)] JsonValue),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PipelineField {
    Stages(Vec<Document>),
    Other(#[allow(dead_code)] JsonValue),
}

/// Preserves exact JSON key order for `Document` fields (`command`, `sort`, `projection`,
/// `filter`, `pipeline`) because MongoDB treats the first key of a command document as the
/// command name and compound sort keys are order-sensitive.
#[derive(Deserialize)]
struct RawQueryEnvelope {
    database: Option<String>,
    collection: Option<String>,
    find: Option<FindField>,
    filter: Option<Document>,
    projection: Option<Document>,
    sort: Option<Document>,
    limit: Option<JsonValue>,
    skip: Option<JsonValue>,
    aggregate: Option<AggregateField>,
    pipeline: Option<PipelineField>,
    command: Option<JsonValue>,
    #[serde(flatten)]
    extra: BTreeMap<String, JsonValue>,
}

#[derive(Deserialize)]
struct RawCommandOnly {
    command: Document,
}

/// Parses a JSON query envelope into a [`MongoOperation`] and enforces read-only rules.
///
/// Supported envelopes:
/// - Find: `{"collection":"<c>","find":{...},"projection":{...},"sort":{...},"limit":N,"skip":M}`
///   or shorthand `{"find":"<c>","filter":{...},"projection":{...},"sort":{...},"limit":N,"skip":M}`
/// - Aggregate: `{"collection":"<c>","aggregate":[...]}`
///   or shorthand `{"aggregate":"<c>","pipeline":[...]}`
/// - Command: `{"command":{...}}`
pub(crate) fn parse_mongo_query(
    query: &str,
    read_only: bool,
    secrets: &[&str],
) -> Result<MongoOperation, DbError> {
    let envelope: RawQueryEnvelope = serde_json::from_str(query).map_err(|e| {
        DbError::query_failed(format!("invalid MongoDB JSON query: {e}"), secrets)
    })?;

    let database = envelope
        .database
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    // 1. Raw command envelope: {"command": {...}}
    if let Some(cmd_val) = envelope.command {
        if !cmd_val.is_object() {
            return Err(DbError::query_failed(
                "'command' field must be a JSON object",
                secrets,
            ));
        }
        // Deserialize directly into `bson::Document` from the raw JSON string to preserve key order.
        let ordered: RawCommandOnly = serde_json::from_str(query).map_err(|e| {
            DbError::query_failed(format!("failed to parse 'command' as BSON: {e}"), secrets)
        })?;
        let command = ordered.command;
        if command.is_empty() {
            return Err(DbError::query_failed(
                "'command' object must not be empty",
                secrets,
            ));
        }
        if read_only {
            validate_read_only_command(&command, secrets)?;
        }
        return Ok(MongoOperation::Command { database, command });
    }

    // 2. Find envelope: {"collection": "<c>", "find": {...}} OR shorthand {"find": "<c>", "filter": {...}}
    if let Some(find_field) = envelope.find {
        let (collection, filter) = match find_field {
            FindField::Collection(coll_str) => {
                let coll = require_non_empty_query_collection(&coll_str, secrets)?;
                let filter_doc = envelope.filter.unwrap_or_default();
                (coll, filter_doc)
            }
            FindField::Filter(filter_doc) => {
                let coll = require_envelope_collection(envelope.collection.as_deref(), secrets)?;
                (coll, filter_doc)
            }
            FindField::Other(_) => {
                return Err(DbError::query_failed(
                    "'find' must be a filter object or collection name string",
                    secrets,
                ));
            }
        };

        let limit = parse_optional_u64(envelope.limit.as_ref(), "limit", secrets)?;
        let skip = parse_optional_u64(envelope.skip.as_ref(), "skip", secrets)?;

        return Ok(MongoOperation::Find(Box::new(MongoFindSpec {
            database,
            collection,
            filter,
            projection: envelope.projection,
            sort: envelope.sort,
            limit,
            skip,
        })));
    }

    // 3. Aggregate envelope: {"collection": "<c>", "aggregate": [...]} OR shorthand {"aggregate": "<c>", "pipeline": [...]}
    if let Some(agg_field) = envelope.aggregate {
        let (collection, pipeline) = match agg_field {
            AggregateField::Collection(coll_str) => {
                let coll = require_non_empty_query_collection(&coll_str, secrets)?;
                let stages = match envelope.pipeline {
                    Some(PipelineField::Stages(s)) => s,
                    Some(PipelineField::Other(_)) => {
                        return Err(DbError::query_failed(
                            "aggregate 'pipeline' must be a JSON array of stage objects",
                            secrets,
                        ));
                    }
                    None => {
                        return Err(DbError::query_failed(
                            "aggregate shorthand requires a 'pipeline' JSON array",
                            secrets,
                        ));
                    }
                };
                (coll, stages)
            }
            AggregateField::Pipeline(stages) => {
                let coll = require_envelope_collection(envelope.collection.as_deref(), secrets)?;
                (coll, stages)
            }
            AggregateField::Other(_) => {
                return Err(DbError::query_failed(
                    "'aggregate' must be a pipeline array or collection name string",
                    secrets,
                ));
            }
        };

        if read_only && bson_pipeline_contains_write_stage(&pipeline) {
            return Err(DbError::read_only_violation(
                "aggregation stages '$out' and '$merge' are not permitted on a read-only connection",
                secrets,
            ));
        }

        return Ok(MongoOperation::Aggregate {
            database,
            collection,
            pipeline,
        });
    }

    // 4. Reject explicit write envelopes clearly with ReadOnlyViolation when read_only == true.
    if read_only
        && envelope
            .extra
            .keys()
            .any(|k| KNOWN_WRITE_ENVELOPE_KEYS.contains(&k.to_ascii_lowercase().as_str()))
    {
        return Err(DbError::read_only_violation(
            "write operations are not permitted on a read-only MongoDB connection",
            secrets,
        ));
    }

    Err(DbError::query_failed(
        "unsupported MongoDB query envelope: expected 'find', 'aggregate', or 'command'",
        secrets,
    ))
}

fn validate_read_only_command(cmd_doc: &Document, secrets: &[&str]) -> Result<(), DbError> {
    // MongoDB treats the FIRST key of a command document as the command name.
    let primary_key = cmd_doc
        .keys()
        .next()
        .map(|k| k.to_ascii_lowercase())
        .unwrap_or_default();

    if !READ_ONLY_COMMANDS.contains(&primary_key.as_str()) {
        return Err(DbError::read_only_violation(
            format!("MongoDB command '{primary_key}' is not permitted on a read-only connection"),
            secrets,
        ));
    }

    // Reject any embedded write command keys as defense-in-depth.
    for key in cmd_doc.keys() {
        let lower = key.to_ascii_lowercase();
        if KNOWN_WRITE_ENVELOPE_KEYS.contains(&lower.as_str()) {
            return Err(DbError::read_only_violation(
                format!(
                    "MongoDB write command '{key}' is not permitted on a read-only connection"
                ),
                secrets,
            ));
        }
    }

    // If the command contains a pipeline (e.g. raw `aggregate` command), block `$out` / `$merge`.
    if let Some(Bson::Array(stages)) = cmd_doc.get("pipeline") {
        if stages.iter().any(bson_contains_write_stage) {
            return Err(DbError::read_only_violation(
                "aggregation stages '$out' and '$merge' are not permitted on a read-only connection",
                secrets,
            ));
        }
    }

    // If the command is `explain`, recursively validate the explained inner command.
    if let Some(Bson::Document(inner)) = cmd_doc.get("explain") {
        validate_read_only_command(inner, secrets)?;
    }

    Ok(())
}

/// Recursively checks whether any aggregation stage (including nested sub-pipelines
/// such as `$lookup`, `$unionWith`, or `$facet`) uses `$out` or `$merge`.
fn bson_pipeline_contains_write_stage(stages: &[Document]) -> bool {
    stages.iter().any(bson_doc_contains_write_stage)
}

fn bson_doc_contains_write_stage(doc: &Document) -> bool {
    for (k, v) in doc.iter() {
        if k.eq_ignore_ascii_case("$out") || k.eq_ignore_ascii_case("$merge") {
            return true;
        }
        if bson_contains_write_stage(v) {
            return true;
        }
    }
    false
}

fn bson_contains_write_stage(val: &Bson) -> bool {
    match val {
        Bson::Document(doc) => bson_doc_contains_write_stage(doc),
        Bson::Array(arr) => arr.iter().any(bson_contains_write_stage),
        _ => false,
    }
}

fn require_envelope_collection(
    collection: Option<&str>,
    secrets: &[&str],
) -> Result<String, DbError> {
    let raw = collection.ok_or_else(|| {
        DbError::query_failed("MongoDB query requires a 'collection' string field", secrets)
    })?;
    require_non_empty_query_collection(raw, secrets)
}

fn require_non_empty_query_collection(raw: &str, secrets: &[&str]) -> Result<String, DbError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DbError::query_failed(
            "MongoDB query 'collection' must not be empty",
            secrets,
        ));
    }
    Ok(trimmed.to_string())
}

fn parse_optional_u64(
    val: Option<&JsonValue>,
    field: &str,
    secrets: &[&str],
) -> Result<Option<u64>, DbError> {
    match val {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| {
            DbError::query_failed(
                format!("'{field}' must be a non-negative integer"),
                secrets,
            )
        }),
    }
}

fn is_auth_error(err: &MongoError) -> bool {
    match err.kind.as_ref() {
        ErrorKind::Authentication { .. } => true,
        ErrorKind::Command(cmd) => matches!(cmd.code, 13 | 18),
        _ => false,
    }
}

fn is_connection_refused(err: &MongoError) -> bool {
    if let ErrorKind::Io(io_err) = err.kind.as_ref() {
        if io_err.kind() == std::io::ErrorKind::ConnectionRefused {
            return true;
        }
    }
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("connection refused") || msg.contains("actively refused")
}

fn map_mongo_error(err: &MongoError, during_connect: bool, secrets: &[&str]) -> DbError {
    match err.kind.as_ref() {
        ErrorKind::Authentication { .. } => DbError::authentication_failed(err.to_string(), secrets),
        ErrorKind::Command(cmd) if matches!(cmd.code, 13 | 18) => {
            DbError::authentication_failed(err.to_string(), secrets)
        }
        ErrorKind::Io(_)
        | ErrorKind::ServerSelection { .. }
        | ErrorKind::ConnectionPoolCleared { .. }
        | ErrorKind::DnsResolve { .. } => DbError::connection_failed(err.to_string(), secrets),
        _ => {
            if during_connect {
                DbError::connection_failed(err.to_string(), secrets)
            } else {
                DbError::query_failed(err.to_string(), secrets)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{connect, test_connection};
    use crate::drivers::common::test_support::unused_localhost_port;
    use mongodb::bson::oid::ObjectId;

    fn mongo_profile(
        host: Option<&str>,
        port: Option<u16>,
        password: Option<&str>,
    ) -> ConnectionProfile {
        let mut options = BTreeMap::new();
        options.insert("connect_timeout_secs".to_string(), "2".to_string());
        ConnectionProfile {
            id: "mongo-test".to_string(),
            name: "Mongo Test".to_string(),
            kind: DbKind::Mongo,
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
            let profile = mongo_profile(host, Some(27017), None);
            let err = match connect(&profile).await {
                Ok(_) => panic!("empty host must return InvalidConfig"),
                Err(e) => e,
            };
            assert_eq!(err.code(), "invalid_config");
        }
    }

    #[tokio::test]
    async fn tier1_invalid_connect_timeout_returns_invalid_config() {
        let mut profile = mongo_profile(Some("127.0.0.1"), Some(27017), None);
        profile
            .options
            .insert("connect_timeout_secs".to_string(), "bad".to_string());
        let err = match connect(&profile).await {
            Ok(_) => panic!("invalid timeout must return InvalidConfig"),
            Err(e) => e,
        };
        assert_eq!(err.code(), "invalid_config");
    }

    #[tokio::test]
    async fn tier1_refused_localhost_port_returns_connection_failed_with_masked_secret() {
        let port = unused_localhost_port().await;
        let synthetic_secret = "ephemeral-mongo-refused-secret-7741";
        let profile = mongo_profile(Some("127.0.0.1"), Some(port), Some(synthetic_secret));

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
    fn tier1_query_envelope_parser_supports_find_aggregate_shorthand_and_rejects_invalid_json() {
        // Standard find envelope.
        let op = parse_mongo_query(
            r#"{"collection":"orders","find":{"status":"paid"},"projection":{"_id":0,"total":1},"sort":{"total":-1},"limit":10,"skip":2}"#,
            true,
            &[],
        )
        .expect("parse standard find");
        match op {
            MongoOperation::Find(spec) => {
                assert_eq!(spec.collection, "orders");
                assert_eq!(spec.filter, doc! { "status": "paid" });
                assert_eq!(spec.projection, Some(doc! { "_id": 0, "total": 1 }));
                assert_eq!(spec.sort, Some(doc! { "total": -1_i64 }));
                assert_eq!(spec.limit, Some(10));
                assert_eq!(spec.skip, Some(2));
            }
            other => panic!("expected Find, got {other:?}"),
        }

        // Shorthand find envelope.
        let op = parse_mongo_query(
            r#"{"find":"orders","filter":{"total":{"$gt":50}},"limit":5}"#,
            true,
            &[],
        )
        .expect("parse shorthand find");
        match op {
            MongoOperation::Find(spec) => {
                assert_eq!(spec.collection, "orders");
                assert_eq!(spec.filter, doc! { "total": { "$gt": 50 } });
                assert_eq!(spec.limit, Some(5));
            }
            other => panic!("expected Find, got {other:?}"),
        }

        // Standard aggregate envelope.
        let op = parse_mongo_query(
            r#"{"collection":"orders","aggregate":[{"$match":{"status":"paid"}},{"$limit":3}]}"#,
            true,
            &[],
        )
        .expect("parse standard aggregate");
        match op {
            MongoOperation::Aggregate {
                collection,
                pipeline,
                ..
            } => {
                assert_eq!(collection, "orders");
                assert_eq!(pipeline.len(), 2);
            }
            other => panic!("expected Aggregate, got {other:?}"),
        }

        // Shorthand aggregate envelope.
        let op = parse_mongo_query(
            r#"{"aggregate":"orders","pipeline":[{"$count":"total"}]}"#,
            true,
            &[],
        )
        .expect("parse shorthand aggregate");
        match op {
            MongoOperation::Aggregate {
                collection,
                pipeline,
                ..
            } => {
                assert_eq!(collection, "orders");
                assert_eq!(pipeline.len(), 1);
            }
            other => panic!("expected Aggregate, got {other:?}"),
        }

        // Verify JSON key order is preserved for compound sort and raw command documents.
        let ordered_sort = parse_mongo_query(
            r#"{"collection":"orders","find":{},"sort":{"z_field":1,"a_field":-1}}"#,
            true,
            &[],
        )
        .expect("parse ordered sort");
        match ordered_sort {
            MongoOperation::Find(spec) => {
                let keys: Vec<&str> = spec
                    .sort
                    .as_ref()
                    .expect("sort doc")
                    .keys()
                    .map(String::as_str)
                    .collect();
                assert_eq!(keys, vec!["z_field", "a_field"]);
            }
            other => panic!("expected Find, got {other:?}"),
        }

        let ordered_cmd = parse_mongo_query(
            r#"{"command":{"find":"orders","filter":{"status":"paid"}}}"#,
            true,
            &[],
        )
        .expect("parse ordered command");
        match ordered_cmd {
            MongoOperation::Command { command, .. } => {
                let keys: Vec<&str> = command.keys().map(String::as_str).collect();
                assert_eq!(keys, vec!["find", "filter"]);
            }
            other => panic!("expected Command, got {other:?}"),
        }

        // Invalid JSON and unknown envelopes -> QueryFailed.
        for invalid in [
            "{not valid json",
            "[]",
            r#"{"unknown": 1}"#,
            r#"{"collection": "", "find": {}}"#,
            r#"{"aggregate": "orders"}"#,
            r#"{"command": {}}"#,
        ] {
            let err = parse_mongo_query(invalid, true, &[]).expect_err("must fail");
            assert_eq!(err.code(), "query_failed", "input: {invalid}");
        }
    }

    #[test]
    fn tier1_read_only_guard_blocks_out_merge_and_write_commands_and_allows_reads() {
        for blocked in [
            r#"{"collection":"items","aggregate":[{"$match":{}},{"$out":"copy"}]}"#,
            r#"{"aggregate":"items","pipeline":[{"$merge":{"into":"target"}}]}"#,
            r#"{"collection":"items","aggregate":[{"$unionWith":{"coll":"other","pipeline":[{"$out":"sneaky"}]}}]}"#,
            r#"{"command":{"insert":"items","documents":[{"a":1}]}}"#,
            r#"{"command":{"update":"items","updates":[]}}"#,
            r#"{"command":{"delete":"items","deletes":[]}}"#,
            r#"{"command":{"findAndModify":"items","remove":true}}"#,
            r#"{"command":{"drop":"items"}}"#,
            r#"{"command":{"dropDatabase":1}}"#,
            r#"{"command":{"create":"new_coll"}}"#,
            r#"{"command":{"renameCollection":"a.b","to":"a.c"}}"#,
            r#"{"command":{"aggregate":"items","pipeline":[{"$out":"copy"}],"cursor":{}}}"#,
            r#"{"command":{"explain":{"delete":"items","deletes":[]}}}"#,
            r#"{"collection":"items","insertOne":{"a":1}}"#,
        ] {
            let err = parse_mongo_query(blocked, true, &[]).expect_err("must be blocked in ro");
            assert_eq!(
                err.code(),
                "read_only_violation",
                "expected read_only_violation for: {blocked}"
            );
        }

        // Allowed in read-only mode.
        for allowed in [
            r#"{"command":{"ping":1}}"#,
            r#"{"command":{"dbStats":1}}"#,
            r#"{"command":{"count":"items"}}"#,
            r#"{"command":{"distinct":"items","key":"status"}}"#,
            r#"{"command":{"listCollections":1}}"#,
            r#"{"command":{"listIndexes":"items"}}"#,
            r#"{"command":{"collStats":"items"}}"#,
            r#"{"command":{"explain":{"find":"items","filter":{}}}}"#,
        ] {
            parse_mongo_query(allowed, true, &[])
                .unwrap_or_else(|e| panic!("expected read-only command to pass ({allowed}): {e}"));
        }

        // Write commands allowed when read_only == false.
        parse_mongo_query(
            r#"{"command":{"insert":"items","documents":[{"a":1}]}}"#,
            false,
            &[],
        )
        .expect("write command allowed when read_only == false");
        parse_mongo_query(
            r#"{"collection":"items","aggregate":[{"$out":"copy"}]}"#,
            false,
            &[],
        )
        .expect("$out allowed when read_only == false");
    }

    #[test]
    fn tier1_sampled_schema_inference_handles_mixed_types_missing_fields_and_id_pk() {
        let docs = vec![
            doc! {
                "_id": ObjectId::new(),
                "name": "Alice",
                "score": 100_i32,
                "note": "vip",
            },
            doc! {
                "_id": ObjectId::new(),
                "name": "Bob",
                "score": 98.5_f64,
                "note": Bson::Null,
                "tags": ["a", "b"],
            },
        ];

        let cols = infer_schema_from_documents(&docs);
        assert_eq!(cols[0].name, "_id");
        assert_eq!(cols[0].data_type, "ObjectId");
        assert!(cols[0].is_primary_key);
        assert!(!cols[0].nullable);

        let name = cols.iter().find(|c| c.name == "name").expect("name col");
        assert_eq!(name.data_type, "String");
        assert!(!name.nullable);
        assert!(!name.is_primary_key);

        let score = cols.iter().find(|c| c.name == "score").expect("score col");
        assert_eq!(score.data_type, "Double | Int32");
        assert!(!score.nullable);

        let note = cols.iter().find(|c| c.name == "note").expect("note col");
        assert_eq!(note.data_type, "Null | String");
        assert!(note.nullable);

        let tags = cols.iter().find(|c| c.name == "tags").expect("tags col");
        assert_eq!(tags.data_type, "Array");
        assert!(tags.nullable);
    }

    // ---- Tier 2: Live MongoDB integration tests (Docker or existing server) ----

    fn live_mongo_profile(read_only: bool) -> ConnectionProfile {
        let host = std::env::var("DB_TEST_MONGO_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
        let port: u16 = std::env::var("DB_TEST_MONGO_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(12701);
        let user = std::env::var("DB_TEST_MONGO_USER").unwrap_or_else(|_| "dbtest".to_string());
        let password =
            std::env::var("DB_TEST_MONGO_PASSWORD").unwrap_or_else(|_| "DbTest_Local1!".to_string());
        let db = std::env::var("DB_TEST_MONGO_DB").unwrap_or_else(|_| "dbtest".to_string());

        ConnectionProfile {
            id: "mongo-live".to_string(),
            name: "Mongo Live Test".to_string(),
            kind: DbKind::Mongo,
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
    async fn tier2_mongo_full_integration_suite() {
        // 1. Wrong password -> AuthenticationFailed masked ***.
        let bad_pw = "Wrong-Ephemeral-Mongo-8821!";
        let mut bad_profile = live_mongo_profile(true);
        bad_profile.password = Some(bad_pw.to_string());
        let auth_err = test_connection(&bad_profile)
            .await
            .expect_err("wrong password must fail");
        assert_eq!(auth_err.code(), "authentication_failed");
        assert!(!auth_err.to_string().contains(bad_pw));
        assert!(!format!("{auth_err:?}").contains(bad_pw));

        // 2. Connect & ping.
        test_connection(&live_mongo_profile(true))
            .await
            .expect("live test_connection");

        let rw = connect(&live_mongo_profile(false))
            .await
            .expect("connect rw");
        rw.ping().await.expect("ping");

        // Clean slate and seed collection via write command.
        let _ = rw.execute(r#"{"command":{"drop":"m5_items"}}"#, None).await;
        rw.execute(
            r#"{"command":{
                "insert":"m5_items",
                "documents":[
                    {"code":"a","qty":10,"note":"first"},
                    {"code":"b","qty":20,"note":null,"extra":true},
                    {"code":"c","qty":30}
                ]
            }}"#,
            None,
        )
        .await
        .expect("insert docs");
        rw.execute(
            r#"{"command":{
                "createIndexes":"m5_items",
                "indexes":[{"key":{"code":1},"name":"idx_code_unique","unique":true}]
            }}"#,
            None,
        )
        .await
        .expect("create index");

        // 3. Metadata: list_databases, list_schemas ([]), list_entities, describe.
        let dbs = rw.list_databases().await.expect("list_databases");
        assert!(dbs.iter().any(|d| d == "dbtest"));

        let schemas = rw.list_schemas(Some("dbtest")).await.expect("list_schemas");
        assert!(schemas.is_empty());

        let entities = rw
            .list_entities(Some("dbtest"), None)
            .await
            .expect("list_entities");
        assert!(entities
            .iter()
            .any(|e| e.name == "m5_items" && e.kind == EntityKind::Collection));

        let entity = EntityRef {
            database: Some("dbtest".to_string()),
            schema: None,
            name: "m5_items".to_string(),
            kind: EntityKind::Collection,
        };
        let desc = rw.describe(&entity).await.expect("describe");
        assert_eq!(desc.primary_key, vec!["_id"]);
        assert!(desc.columns.iter().any(|c| c.name == "_id" && c.is_primary_key));
        assert!(desc.columns.iter().any(|c| c.name == "note" && c.nullable));
        assert!(desc
            .indexes
            .iter()
            .any(|i| i.name == "_id_" && i.is_primary && i.is_unique));
        assert!(desc
            .indexes
            .iter()
            .any(|i| i.name == "idx_code_unique" && i.is_unique && !i.is_primary));

        let missing = EntityRef {
            database: Some("dbtest".to_string()),
            schema: None,
            name: "m5_nonexistent".to_string(),
            kind: EntityKind::Collection,
        };
        assert_eq!(
            rw.describe(&missing).await.expect_err("missing").code(),
            "not_found"
        );

        // 4. Fetch paging & BSON -> relaxed JSON conversion.
        let p0 = rw
            .fetch(&entity, PageRequest { page: 0, page_size: 2 })
            .await
            .expect("fetch page 0");
        assert_eq!(p0.kind, ResultKind::Document);
        assert_eq!(p0.row_count, 2);
        assert!(p0.has_more);

        let p1 = rw
            .fetch(&entity, PageRequest { page: 1, page_size: 2 })
            .await
            .expect("fetch page 1");
        assert_eq!(p1.row_count, 1);
        assert!(!p1.has_more);

        // 5. Execute find, aggregate with truncation, bad JSON, read-only guard.
        let found = rw
            .execute(
                r#"{"collection":"m5_items","find":{"qty":{"$gte":20}},"sort":{"qty":1}}"#,
                None,
            )
            .await
            .expect("execute find");
        assert_eq!(found.row_count, 2);
        assert!(!found.has_more);

        let agg = rw
            .execute(
                r#"{"aggregate":"m5_items","pipeline":[{"$sort":{"qty":1}}]}"#,
                Some(2),
            )
            .await
            .expect("execute aggregate");
        assert_eq!(agg.row_count, 2);
        assert!(agg.has_more);

        assert_eq!(
            rw.execute("{bad json", None)
                .await
                .expect_err("bad json")
                .code(),
            "query_failed"
        );

        // 6. Read-only mode, cancel, close.
        let ro = Arc::new(
            MongoDriver::connect(&live_mongo_profile(true))
                .await
                .expect("connect ro"),
        );
        assert_eq!(
            ro.execute(
                r#"{"collection":"m5_items","aggregate":[{"$out":"m5_copy"}]}"#,
                None
            )
            .await
            .expect_err("$out blocked in ro")
            .code(),
            "read_only_violation"
        );
        assert_eq!(
            ro.execute(
                r#"{"command":{"insert":"m5_items","documents":[{"code":"z"}]}}"#,
                None
            )
            .await
            .expect_err("insert blocked in ro")
            .code(),
            "read_only_violation"
        );

        // Cancel in-flight command cleanly without deadlock.
        let cancel_conn = Arc::new(
            MongoDriver::connect(&live_mongo_profile(true))
                .await
                .expect("connect cancel_conn"),
        );
        let cancel_q = Arc::clone(&cancel_conn);
        let task = tokio::spawn(async move {
            cancel_q
                .execute(
                    r#"{"collection":"m5_items","find":{"$where":"sleep(5000) || true"}}"#,
                    None,
                )
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        cancel_conn.cancel().await.expect("cancel");
        let cancel_res = tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("cancel finishes promptly")
            .expect("join");
        assert_eq!(cancel_res.expect_err("cancelled").code(), "cancelled");
        cancel_conn.close().await.expect("close cancel_conn");

        ro.close().await.expect("close ro");
        assert_eq!(
            ro.ping().await.expect_err("ping after close").code(),
            "connection_failed"
        );

        let _ = rw.execute(r#"{"command":{"drop":"m5_items"}}"#, None).await;
        rw.close().await.expect("close rw");
    }
}
