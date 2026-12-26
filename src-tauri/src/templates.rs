use crate::error::DbError;
use crate::types::DbKind;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

pub const DEFAULT_TEMPLATE_LIMIT: u32 = 100;
pub const MIN_TEMPLATE_LIMIT: u32 = 1;
pub const MAX_TEMPLATE_LIMIT: u32 = 10_000;

const RAW_SQL_TEMPLATES: &str = include_str!("../templates/sql.json");
const RAW_SQLITE_TEMPLATES: &str = include_str!("../templates/sqlite.json");
const RAW_POSTGRES_TEMPLATES: &str = include_str!("../templates/postgres.json");
const RAW_MYSQL_TEMPLATES: &str = include_str!("../templates/mysql.json");
const RAW_MSSQL_TEMPLATES: &str = include_str!("../templates/mssql.json");
const RAW_MONGO_TEMPLATES: &str = include_str!("../templates/mongo.json");

static BUNDLED_TEMPLATES: OnceLock<Vec<QueryTemplate>> = OnceLock::new();

/// Query template language covering Generic ANSI SQL plus all 5 supported drivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateLanguage {
    Sql,
    Sqlite,
    Postgres,
    Mysql,
    Mssql,
    Mongo,
}

impl From<DbKind> for TemplateLanguage {
    fn from(kind: DbKind) -> Self {
        match kind {
            DbKind::Sqlite => Self::Sqlite,
            DbKind::Postgres => Self::Postgres,
            DbKind::Mysql => Self::Mysql,
            DbKind::Mssql => Self::Mssql,
            DbKind::Mongo => Self::Mongo,
        }
    }
}

/// Built-in read-only-safe query template bundled directly inside the application binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryTemplate {
    pub id: String,
    pub language: TemplateLanguage,
    pub title: String,
    pub description: String,
    pub preview: String,
    pub body: String,
}

/// Tree-selection context used to substitute placeholders safely per dialect.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateContext {
    pub database: Option<String>,
    pub schema: Option<String>,
    pub table: Option<String>,
    pub column: Option<String>,
    pub limit: Option<u32>,
}

fn all_templates() -> &'static [QueryTemplate] {
    BUNDLED_TEMPLATES.get_or_init(|| {
        let sources = [
            ("sql.json", RAW_SQL_TEMPLATES),
            ("sqlite.json", RAW_SQLITE_TEMPLATES),
            ("postgres.json", RAW_POSTGRES_TEMPLATES),
            ("mysql.json", RAW_MYSQL_TEMPLATES),
            ("mssql.json", RAW_MSSQL_TEMPLATES),
            ("mongo.json", RAW_MONGO_TEMPLATES),
        ];
        let mut all = Vec::new();
        for (name, raw) in sources {
            let parsed: Vec<QueryTemplate> = serde_json::from_str(raw)
                .unwrap_or_else(|e| panic!("bundled template file '{name}' must be valid JSON: {e}"));
            all.extend(parsed);
        }
        all
    })
}

/// Lists built-in templates, optionally filtered to a single [`TemplateLanguage`].
pub fn list_templates(language: Option<TemplateLanguage>) -> Vec<QueryTemplate> {
    match language {
        Some(lang) => all_templates()
            .iter()
            .filter(|t| t.language == lang)
            .cloned()
            .collect(),
        None => all_templates().to_vec(),
    }
}

/// Lists templates matching `kind`, optionally appending Generic SQL templates for SQL engines.
pub fn list_templates_for_driver(kind: DbKind, include_generic_sql: bool) -> Vec<QueryTemplate> {
    let primary = TemplateLanguage::from(kind);
    let mut out: Vec<QueryTemplate> = all_templates()
        .iter()
        .filter(|t| t.language == primary)
        .cloned()
        .collect();

    if include_generic_sql && kind != DbKind::Mongo {
        out.extend(
            all_templates()
                .iter()
                .filter(|t| t.language == TemplateLanguage::Sql)
                .cloned(),
        );
    }

    out
}

/// Renders the template matching `template_id` by filling all placeholders safely for its dialect.
///
/// Returns [`DbError::NotFound`] when `template_id` does not match any bundled template.
pub fn render_template(template_id: &str, ctx: &TemplateContext) -> Result<String, DbError> {
    let tpl = all_templates()
        .iter()
        .find(|t| t.id == template_id)
        .ok_or_else(|| DbError::not_found(format!("template '{template_id}' not found"), &[]))?;

    Ok(render_template_body(tpl.language, &tpl.body, ctx))
}

fn render_template_body(lang: TemplateLanguage, body: &str, ctx: &TemplateContext) -> String {
    let raw_table = trim_non_empty(ctx.table.as_deref()).unwrap_or_else(|| {
        if lang == TemplateLanguage::Mongo {
            "items"
        } else {
            "orders"
        }
    });

    let raw_schema = trim_non_empty(ctx.schema.as_deref()).unwrap_or(match lang {
        TemplateLanguage::Postgres => "public",
        TemplateLanguage::Mssql => "dbo",
        TemplateLanguage::Sqlite => "main",
        _ => "",
    });

    let raw_database = trim_non_empty(ctx.database.as_deref()).unwrap_or("");

    let raw_column = trim_non_empty(ctx.column.as_deref()).unwrap_or_else(|| {
        if lang == TemplateLanguage::Mongo {
            "_id"
        } else {
            "id"
        }
    });

    let limit = ctx
        .limit
        .unwrap_or(DEFAULT_TEMPLATE_LIMIT)
        .clamp(MIN_TEMPLATE_LIMIT, MAX_TEMPLATE_LIMIT)
        .to_string();

    let table_ident = format_table_ident(lang, raw_schema, raw_table);
    let table_raw_lit = escape_sql_literal(raw_table);
    let schema_lit = escape_sql_literal(raw_schema);
    let database_lit = escape_sql_literal(raw_database);
    let collection_json = escape_json_string(raw_table);
    let column_val = format_column_placeholder(lang, raw_column);

    body.replace("{{table}}", &table_ident)
        .replace("{{table_raw}}", &table_raw_lit)
        .replace("{{schema}}", &schema_lit)
        .replace("{{database}}", &database_lit)
        .replace("{{collection}}", &collection_json)
        .replace("{{column}}", &column_val)
        .replace("{{limit}}", &limit)
}

fn trim_non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn format_table_ident(lang: TemplateLanguage, schema: &str, table: &str) -> String {
    match lang {
        TemplateLanguage::Sql => {
            if schema.is_empty() {
                quote_double(table)
            } else {
                format!("{}.{}", quote_double(schema), quote_double(table))
            }
        }
        TemplateLanguage::Sqlite => quote_double(table),
        TemplateLanguage::Postgres => {
            let s = if schema.is_empty() { "public" } else { schema };
            format!("{}.{}", quote_double(s), quote_double(table))
        }
        TemplateLanguage::Mysql => quote_backtick(table),
        TemplateLanguage::Mssql => {
            let s = if schema.is_empty() { "dbo" } else { schema };
            format!("{}.{}", quote_bracket(s), quote_bracket(table))
        }
        TemplateLanguage::Mongo => escape_json_string(table),
    }
}

fn format_column_placeholder(lang: TemplateLanguage, column: &str) -> String {
    match lang {
        TemplateLanguage::Sql | TemplateLanguage::Sqlite | TemplateLanguage::Postgres => {
            quote_double(column)
        }
        TemplateLanguage::Mysql => quote_backtick(column),
        TemplateLanguage::Mssql => quote_bracket(column),
        TemplateLanguage::Mongo => escape_json_string(column),
    }
}

fn quote_double(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn quote_backtick(ident: &str) -> String {
    format!("`{}`", ident.replace('`', "``"))
}

fn quote_bracket(ident: &str) -> String {
    format!("[{}]", ident.replace(']', "]]"))
}

fn escape_sql_literal(val: &str) -> String {
    val.replace('\'', "''")
}

fn escape_json_string(val: &str) -> String {
    let quoted = serde_json::to_string(val).unwrap_or_else(|_| "\"\"".to_string());
    quoted
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or("")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn all_six_languages_have_at_least_five_unique_bundled_templates() {
        let languages = [
            TemplateLanguage::Sql,
            TemplateLanguage::Sqlite,
            TemplateLanguage::Postgres,
            TemplateLanguage::Mysql,
            TemplateLanguage::Mssql,
            TemplateLanguage::Mongo,
        ];

        let mut ids = HashSet::new();
        for lang in languages {
            let list = list_templates(Some(lang));
            assert!(
                list.len() >= 5,
                "expected at least 5 templates for {lang:?}, found {}",
                list.len()
            );
            for tpl in list {
                assert_eq!(tpl.language, lang);
                assert!(!tpl.id.trim().is_empty());
                assert!(!tpl.title.trim().is_empty());
                assert!(!tpl.body.trim().is_empty());
                assert!(ids.insert(tpl.id.clone()), "duplicate template id: {}", tpl.id);
            }
        }

        // Verify list_templates_for_driver includes Generic SQL for SQL engines, not MongoDB.
        let pg_plus_sql = list_templates_for_driver(DbKind::Postgres, true);
        assert!(pg_plus_sql.iter().any(|t| t.language == TemplateLanguage::Postgres));
        assert!(pg_plus_sql.iter().any(|t| t.language == TemplateLanguage::Sql));

        let mongo_only = list_templates_for_driver(DbKind::Mongo, true);
        assert!(mongo_only.iter().all(|t| t.language == TemplateLanguage::Mongo));
    }

    #[test]
    fn renders_all_templates_without_leftovers_and_escapes_adversarial_identifiers() {
        let default_ctx = TemplateContext::default();
        let weird_ctx = TemplateContext {
            database: Some("shop'db".to_string()),
            schema: Some("o'reilly \"s\" ]".to_string()),
            table: Some("my \"order\" `tbl` ] o'neil \\".to_string()),
            column: Some("col \"a\" `b` ] \\".to_string()),
            limit: Some(50_000),
        };

        for tpl in list_templates(None) {
            for ctx in [&default_ctx, &weird_ctx] {
                let rendered = render_template(&tpl.id, ctx).expect("render template");
                assert!(
                    !rendered.contains("{{") && !rendered.contains("}}"),
                    "unreplaced placeholder in {}: {rendered}",
                    tpl.id
                );
            }
        }

        // Verify limit clamping (0 -> 1, None -> 100, 50_000 -> 10_000).
        let min_sql = render_template(
            "sql-select-limit",
            &TemplateContext {
                limit: Some(0),
                ..Default::default()
            },
        )
        .expect("min limit");
        assert!(min_sql.contains("LIMIT 1;"), "got: {min_sql}");

        let def_sql = render_template("sql-select-limit", &TemplateContext::default())
            .expect("default limit");
        assert!(def_sql.contains("LIMIT 100;"), "got: {def_sql}");

        let max_sql = render_template(
            "sql-select-limit",
            &TemplateContext {
                limit: Some(999_999),
                ..Default::default()
            },
        )
        .expect("max limit");
        assert!(max_sql.contains("LIMIT 10000;"), "got: {max_sql}");

        // Verify dialect-specific escaping.
        let pg_q = render_template(
            "pg-select-limit",
            &TemplateContext {
                schema: Some("my\"schema".to_string()),
                table: Some("my\"table".to_string()),
                ..Default::default()
            },
        )
        .expect("pg render");
        assert!(pg_q.contains("\"my\"\"schema\".\"my\"\"table\""), "got: {pg_q}");

        let mysql_q = render_template(
            "mysql-select-limit",
            &TemplateContext {
                table: Some("my`table".to_string()),
                ..Default::default()
            },
        )
        .expect("mysql render");
        assert!(mysql_q.contains("`my``table`"), "got: {mysql_q}");

        let mssql_q = render_template(
            "mssql-select-top",
            &TemplateContext {
                schema: Some("my]schema".to_string()),
                table: Some("my]table".to_string()),
                ..Default::default()
            },
        )
        .expect("mssql render");
        assert!(mssql_q.contains("[my]]schema].[my]]table]"), "got: {mssql_q}");

        let pg_idx = render_template(
            "pg-list-indexes",
            &TemplateContext {
                schema: Some("o'schema".to_string()),
                table: Some("o'table".to_string()),
                ..Default::default()
            },
        )
        .expect("pg literal escape");
        assert!(pg_idx.contains("schemaname = 'o''schema'"), "got: {pg_idx}");
        assert!(pg_idx.contains("tablename = 'o''table'"), "got: {pg_idx}");
    }

    #[test]
    fn unknown_template_id_returns_not_found() {
        let err = render_template("does-not-exist", &TemplateContext::default())
            .expect_err("unknown template must fail");
        assert_eq!(err.code(), "not_found");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn all_sqlite_and_generic_sql_templates_execute_cleanly_on_read_only_sqlite() {
        use crate::driver::{connect, DbDriver};
        use crate::types::ConnectionProfile;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "db_browser_m8_tpl_{}_{}.sqlite",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);
        let path_str = path.display().to_string();

        // Seed a temp SQLite database with a table, index, duplicate values, and NULLs.
        {
            let conn = rusqlite::Connection::open(&path).expect("open seed sqlite");
            conn.execute_batch(
                "CREATE TABLE orders (id INTEGER PRIMARY KEY, coupon_code TEXT, total INTEGER);
                 CREATE INDEX idx_orders_coupon ON orders (coupon_code);
                 INSERT INTO orders (id, coupon_code, total) VALUES
                   (1, 'SAVE10', 100),
                   (2, 'SAVE10', 200),
                   (3, NULL, 300);",
            )
            .expect("seed sqlite");
        }

        let ro_profile = ConnectionProfile {
            id: "m8-sqlite-ro".to_string(),
            name: "M8 SQLite RO".to_string(),
            kind: DbKind::Sqlite,
            file_path: Some(path_str),
            read_only: true,
            ..Default::default()
        };
        let driver: Box<dyn DbDriver> = connect(&ro_profile).await.expect("connect sqlite ro");

        let ctx = TemplateContext {
            database: Some("main".to_string()),
            schema: None,
            table: Some("orders".to_string()),
            column: Some("coupon_code".to_string()),
            limit: Some(50),
        };

        for tpl in list_templates_for_driver(DbKind::Sqlite, true) {
            let sql = render_template(&tpl.id, &ctx).expect("render sqlite/sql template");
            let res = driver.execute(&sql, Some(100)).await.unwrap_or_else(|e| {
                panic!("template '{}' failed on read-only SQLite ({sql}): {e}", tpl.id)
            });
            assert_eq!(res.kind, crate::types::ResultKind::Tabular);
        }

        driver.close().await.expect("close sqlite");
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(feature = "postgres")]
    #[test]
    fn all_postgres_and_generic_sql_templates_pass_pg_read_only_guard() {
        let ctx = TemplateContext {
            database: Some("shop_demo".to_string()),
            schema: Some("public".to_string()),
            table: Some("orders".to_string()),
            column: Some("coupon_code".to_string()),
            limit: Some(100),
        };
        for tpl in list_templates_for_driver(DbKind::Postgres, true) {
            let sql = render_template(&tpl.id, &ctx).expect("render pg/sql template");
            assert!(
                !crate::drivers::postgres::attempts_pg_read_only_bypass(&sql),
                "PG read-only guard rejected template '{}': {sql}",
                tpl.id
            );
        }
    }

    #[cfg(feature = "mysql")]
    #[test]
    fn all_mysql_and_generic_sql_templates_pass_mysql_read_only_guard() {
        let ctx = TemplateContext {
            database: Some("shop_demo".to_string()),
            schema: None,
            table: Some("orders".to_string()),
            column: Some("coupon_code".to_string()),
            limit: Some(100),
        };
        for tpl in list_templates_for_driver(DbKind::Mysql, true) {
            let sql = render_template(&tpl.id, &ctx).expect("render mysql/sql template");
            assert!(
                !crate::drivers::mysql::attempts_mysql_read_only_bypass(&sql),
                "MySQL read-only guard rejected template '{}': {sql}",
                tpl.id
            );
        }
    }

    #[cfg(feature = "mssql")]
    #[test]
    fn all_mssql_templates_pass_tsql_read_only_guard() {
        let ctx = TemplateContext {
            database: Some("shop_demo".to_string()),
            schema: Some("dbo".to_string()),
            table: Some("orders".to_string()),
            column: Some("coupon_code".to_string()),
            limit: Some(100),
        };
        for tpl in list_templates(Some(TemplateLanguage::Mssql)) {
            let sql = render_template(&tpl.id, &ctx).expect("render mssql template");
            assert!(
                crate::drivers::mssql::is_tsql_read_only_safe(&sql),
                "T-SQL read-only guard rejected template '{}': {sql}",
                tpl.id
            );
        }
    }

    #[cfg(feature = "mongo")]
    #[test]
    fn all_mongo_templates_parse_cleanly_in_read_only_mode_including_special_chars() {
        let contexts = [
            TemplateContext {
                database: Some("catalog".to_string()),
                schema: None,
                table: Some("items".to_string()),
                column: Some("sku".to_string()),
                limit: Some(50),
            },
            TemplateContext {
                database: Some("catalog".to_string()),
                schema: None,
                table: Some("weird\"coll\\name".to_string()),
                column: Some("weird\"field\\name".to_string()),
                limit: Some(25),
            },
        ];

        for ctx in &contexts {
            for tpl in list_templates(Some(TemplateLanguage::Mongo)) {
                let query = render_template(&tpl.id, ctx).expect("render mongo template");
                crate::drivers::mongo::parse_mongo_query(&query, true, &[]).unwrap_or_else(|e| {
                    panic!(
                        "MongoDB read-only parser rejected template '{}' ({query}): {e}",
                        tpl.id
                    )
                });
            }
        }
    }
}
