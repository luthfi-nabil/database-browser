use crate::error::{is_sensitive_key, mask_credentials, MASK_TOKEN};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Supported database engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbKind {
    Sqlite,
    Postgres,
    Mysql,
    Mssql,
    Mongo,
}

impl fmt::Display for DbKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Sqlite => "sqlite",
            Self::Postgres => "postgres",
            Self::Mysql => "mysql",
            Self::Mssql => "mssql",
            Self::Mongo => "mongo",
        };
        f.write_str(label)
    }
}

/// TLS verification mode for networked database connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    Disabled,
    #[default]
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

fn default_read_only() -> bool {
    true
}

/// Connection profile passed from the UI or connection store into a driver.
///
/// `read_only` defaults to `true`. `Debug` masks `password` and any sensitive
/// `options` values as `***` so secrets are never printed in logs or diagnostics.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionProfile {
    pub id: String,
    pub name: String,
    pub kind: DbKind,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub database: Option<String>,
    pub file_path: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    #[serde(default = "default_read_only")]
    pub read_only: bool,
    #[serde(default)]
    pub tls: TlsMode,
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

impl Default for ConnectionProfile {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            kind: DbKind::Sqlite,
            host: None,
            port: None,
            database: None,
            file_path: None,
            username: None,
            password: None,
            read_only: default_read_only(),
            tls: TlsMode::default(),
            options: BTreeMap::new(),
        }
    }
}

impl ConnectionProfile {
    /// Collects all non-empty secret strings from this profile for error masking.
    pub fn known_secrets(&self) -> Vec<&str> {
        let mut secrets = Vec::new();
        if let Some(pw) = self.password.as_deref() {
            if !pw.is_empty() {
                secrets.push(pw);
            }
        }
        for (k, v) in &self.options {
            if is_sensitive_key(k) && !v.is_empty() {
                secrets.push(v.as_str());
            }
        }
        secrets
    }
}

impl fmt::Debug for ConnectionProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let masked_password = self.password.as_ref().map(|_| MASK_TOKEN);
        let masked_host = self.host.as_deref().map(|h| mask_credentials(h, &[]));
        let masked_database = self.database.as_deref().map(|d| mask_credentials(d, &[]));
        let masked_file_path = self.file_path.as_deref().map(|p| mask_credentials(p, &[]));
        let masked_options: BTreeMap<&str, String> = self
            .options
            .iter()
            .map(|(k, v)| {
                let value = if is_sensitive_key(k) {
                    MASK_TOKEN.to_string()
                } else {
                    mask_credentials(v, &[])
                };
                (k.as_str(), value)
            })
            .collect();

        f.debug_struct("ConnectionProfile")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("host", &masked_host)
            .field("port", &self.port)
            .field("database", &masked_database)
            .field("file_path", &masked_file_path)
            .field("username", &self.username)
            .field("password", &masked_password)
            .field("read_only", &self.read_only)
            .field("tls", &self.tls)
            .field("options", &masked_options)
            .finish()
    }
}

/// Kind of browsable database entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Table,
    View,
    Collection,
}

/// Reference to a table, view, or collection.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EntityRef {
    pub database: Option<String>,
    pub schema: Option<String>,
    pub name: String,
    pub kind: EntityKind,
}

/// Column or sampled field metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub default_value: Option<String>,
}

/// Index metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub is_unique: bool,
    pub is_primary: bool,
}

/// Structural description of a table, view, or collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntitySchema {
    pub entity: EntityRef,
    pub columns: Vec<ColumnInfo>,
    pub indexes: Vec<IndexInfo>,
    pub primary_key: Vec<String>,
    pub row_count_estimate: Option<u64>,
}

/// JSON-friendly tagged cell value shared across all SQL and NoSQL drivers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    #[serde(with = "safe_f64")]
    Float(f64),
    String(String),
    /// Base64-encoded binary data.
    Bytes(String),
    Json(serde_json::Value),
}

impl Value {
    /// Creates a [`Value::Bytes`] by encoding raw bytes as standard RFC 4648 base64.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self::Bytes(encode_base64(bytes))
    }
}

/// Encodes raw bytes using standard RFC 4648 base64 with `=` padding.
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);

    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }

    out
}

mod safe_f64 {
    use serde::de::{self, Visitor};
    use serde::{Deserializer, Serializer};
    use std::fmt;

    pub fn serialize<S>(value: &f64, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if value.is_finite() {
            serializer.serialize_f64(*value)
        } else if value.is_nan() {
            serializer.serialize_str("NaN")
        } else if value.is_sign_positive() {
            serializer.serialize_str("Infinity")
        } else {
            serializer.serialize_str("-Infinity")
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<f64, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct SafeF64Visitor;

        impl<'de> Visitor<'de> for SafeF64Visitor {
            type Value = f64;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a finite float or \"NaN\" / \"Infinity\" / \"-Infinity\"")
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(v)
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(v as f64)
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(v as f64)
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                match v {
                    "NaN" => Ok(f64::NAN),
                    "Infinity" => Ok(f64::INFINITY),
                    "-Infinity" => Ok(f64::NEG_INFINITY),
                    other => Err(E::custom(format!("invalid float marker: {other}"))),
                }
            }
        }

        deserializer.deserialize_any(SafeF64Visitor)
    }
}

fn default_page_size() -> u32 {
    PageRequest::DEFAULT_PAGE_SIZE
}

/// Paging parameters for browsing tables or collections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRequest {
    #[serde(default)]
    pub page: u64,
    #[serde(default = "default_page_size")]
    pub page_size: u32,
}

impl PageRequest {
    pub const MIN_PAGE_SIZE: u32 = 1;
    pub const MAX_PAGE_SIZE: u32 = 1000;
    pub const DEFAULT_PAGE_SIZE: u32 = 100;

    /// Returns `page_size` clamped into the safe range `1..=1000`.
    pub fn clamped_page_size(&self) -> u32 {
        self.page_size.clamp(Self::MIN_PAGE_SIZE, Self::MAX_PAGE_SIZE)
    }

    /// Computes the 0-based row offset for this page using saturating arithmetic.
    pub fn offset(&self) -> u64 {
        self.page.saturating_mul(u64::from(self.clamped_page_size()))
    }
}

impl Default for PageRequest {
    fn default() -> Self {
        Self {
            page: 0,
            page_size: Self::DEFAULT_PAGE_SIZE,
        }
    }
}

/// Shape of data returned in a [`ResultSet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultKind {
    Tabular,
    Document,
    Affected,
}

/// Normalized query or fetch result returned to the frontend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResultSet {
    pub kind: ResultKind,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub documents: Vec<serde_json::Value>,
    pub row_count: usize,
    pub affected_rows: Option<u64>,
    pub total_count: Option<u64>,
    pub has_more: bool,
    pub elapsed_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_profile_defaults_to_read_only_and_prefer_tls() {
        let profile = ConnectionProfile::default();
        assert!(profile.read_only);
        assert_eq!(profile.tls, TlsMode::Prefer);
        assert!(profile.options.is_empty());

        // Also verify serde defaults when omitted from JSON input.
        let json = r#"{
            "id": "p1",
            "name": "Local",
            "kind": "sqlite",
            "host": null,
            "port": null,
            "database": null,
            "file_path": ":memory:",
            "username": null,
            "password": null
        }"#;
        let deserialized: ConnectionProfile =
            serde_json::from_str(json).expect("deserialize profile");
        assert!(deserialized.read_only);
        assert_eq!(deserialized.tls, TlsMode::Prefer);
    }

    #[test]
    fn connection_profile_debug_masks_password_and_sensitive_options() {
        let secret_pw = "ephemeral-debug-pw-7712";
        let secret_tok = "ephemeral-debug-tok-8831";
        let mut options = BTreeMap::new();
        options.insert("auth_token".to_string(), secret_tok.to_string());
        options.insert("application_name".to_string(), "db-browser".to_string());

        let profile = ConnectionProfile {
            id: "prof-1".to_string(),
            name: "Dev".to_string(),
            kind: DbKind::Postgres,
            host: Some("localhost".to_string()),
            port: Some(5432),
            database: Some("app".to_string()),
            file_path: None,
            username: Some("alice".to_string()),
            password: Some(secret_pw.to_string()),
            read_only: true,
            tls: TlsMode::Prefer,
            options,
        };

        let dbg = format!("{profile:?}");
        assert!(!dbg.contains(secret_pw), "Debug leaked password: {dbg}");
        assert!(!dbg.contains(secret_tok), "Debug leaked option token: {dbg}");
        assert!(dbg.contains("password: Some(\"***\")"), "Expected masked password: {dbg}");
        assert!(dbg.contains("db-browser"));
    }

    #[test]
    fn value_and_result_set_serialize_including_edge_cases() {
        let values = vec![
            Value::Null,
            Value::Bool(true),
            Value::Int(-42),
            Value::Float(3.5),
            Value::Float(f64::NAN),
            Value::Float(f64::INFINITY),
            Value::Float(f64::NEG_INFINITY),
            Value::String("hello".to_string()),
            Value::from_bytes(b"abc"),
            Value::Json(serde_json::json!({ "nested": [1, 2] })),
        ];

        let rs = ResultSet {
            kind: ResultKind::Tabular,
            columns: vec![
                "c_null".into(),
                "c_bool".into(),
                "c_int".into(),
                "c_float".into(),
                "c_nan".into(),
                "c_inf".into(),
                "c_ninf".into(),
                "c_str".into(),
                "c_bytes".into(),
                "c_json".into(),
            ],
            rows: vec![values],
            documents: vec![],
            row_count: 1,
            affected_rows: None,
            total_count: Some(1),
            has_more: false,
            elapsed_ms: 4,
        };

        let json_str = serde_json::to_string(&rs).expect("ResultSet must serialize to JSON");
        let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("valid JSON");

        assert_eq!(parsed["kind"], "tabular");
        assert_eq!(parsed["rows"][0][0], serde_json::json!({"kind": "null"}));
        assert_eq!(
            parsed["rows"][0][4],
            serde_json::json!({"kind": "float", "value": "NaN"})
        );
        assert_eq!(
            parsed["rows"][0][5],
            serde_json::json!({"kind": "float", "value": "Infinity"})
        );
        assert_eq!(
            parsed["rows"][0][6],
            serde_json::json!({"kind": "float", "value": "-Infinity"})
        );
        assert_eq!(
            parsed["rows"][0][8],
            serde_json::json!({"kind": "bytes", "value": "YWJj"})
        );
        assert_eq!(
            parsed["rows"][0][9],
            serde_json::json!({"kind": "json", "value": {"nested": [1, 2]}})
        );

        // Round-trip non-finite floats back into Value.
        let round_tripped: ResultSet =
            serde_json::from_str(&json_str).expect("ResultSet must deserialize");
        match &round_tripped.rows[0][4] {
            Value::Float(v) => assert!(v.is_nan()),
            other => panic!("expected Float(NaN), got {other:?}"),
        }
        assert_eq!(round_tripped.rows[0][5], Value::Float(f64::INFINITY));
        assert_eq!(round_tripped.rows[0][6], Value::Float(f64::NEG_INFINITY));
    }

    #[test]
    fn base64_encoder_matches_rfc4648_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn page_request_clamps_page_size_safely() {
        assert_eq!(PageRequest::default().page, 0);
        assert_eq!(PageRequest::default().page_size, 100);
        assert_eq!(
            PageRequest {
                page: 0,
                page_size: 0
            }
            .clamped_page_size(),
            1
        );
        assert_eq!(
            PageRequest {
                page: 2,
                page_size: 50
            }
            .clamped_page_size(),
            50
        );
        assert_eq!(
            PageRequest {
                page: 2,
                page_size: 50
            }
            .offset(),
            100
        );
        assert_eq!(
            PageRequest {
                page: 0,
                page_size: 50_000
            }
            .clamped_page_size(),
            1000
        );
    }
}
