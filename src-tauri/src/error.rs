use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use std::fmt;

/// Replacement token used whenever credentials or secrets are masked.
pub const MASK_TOKEN: &str = "***";

const SENSITIVE_KEYS: &[&str] = &["password", "secret", "token", "auth", "pass", "pwd"];

/// Unified error type for all database reader operations.
///
/// Every constructor masks secrets via [`mask_credentials`] before storing the message.
/// As defense-in-depth, `Display`, `Debug`, and `Serialize` also mask URI and key-value
/// credential patterns in case a variant is ever constructed directly.
#[derive(Clone, PartialEq, Eq, thiserror::Error)]
pub enum DbError {
    #[error("connection failed: {}", mask_credentials(.0, &[]))]
    ConnectionFailed(String),
    #[error("authentication failed: {}", mask_credentials(.0, &[]))]
    AuthenticationFailed(String),
    #[error("invalid configuration: {}", mask_credentials(.0, &[]))]
    InvalidConfig(String),
    #[error("not found: {}", mask_credentials(.0, &[]))]
    NotFound(String),
    #[error("query failed: {}", mask_credentials(.0, &[]))]
    QueryFailed(String),
    #[error("read-only violation: {}", mask_credentials(.0, &[]))]
    ReadOnlyViolation(String),
    #[error("operation cancelled")]
    Cancelled,
    #[error("unsupported: {}", mask_credentials(.0, &[]))]
    Unsupported(String),
    #[error("internal error: {}", mask_credentials(.0, &[]))]
    Internal(String),
}

impl DbError {
    pub fn connection_failed(msg: impl AsRef<str>, secrets: &[&str]) -> Self {
        Self::ConnectionFailed(mask_credentials(msg.as_ref(), secrets))
    }

    pub fn authentication_failed(msg: impl AsRef<str>, secrets: &[&str]) -> Self {
        Self::AuthenticationFailed(mask_credentials(msg.as_ref(), secrets))
    }

    pub fn invalid_config(msg: impl AsRef<str>, secrets: &[&str]) -> Self {
        Self::InvalidConfig(mask_credentials(msg.as_ref(), secrets))
    }

    pub fn not_found(msg: impl AsRef<str>, secrets: &[&str]) -> Self {
        Self::NotFound(mask_credentials(msg.as_ref(), secrets))
    }

    pub fn query_failed(msg: impl AsRef<str>, secrets: &[&str]) -> Self {
        Self::QueryFailed(mask_credentials(msg.as_ref(), secrets))
    }

    pub fn read_only_violation(msg: impl AsRef<str>, secrets: &[&str]) -> Self {
        Self::ReadOnlyViolation(mask_credentials(msg.as_ref(), secrets))
    }

    pub fn cancelled() -> Self {
        Self::Cancelled
    }

    pub fn unsupported(msg: impl AsRef<str>, secrets: &[&str]) -> Self {
        Self::Unsupported(mask_credentials(msg.as_ref(), secrets))
    }

    pub fn internal(msg: impl AsRef<str>, secrets: &[&str]) -> Self {
        Self::Internal(mask_credentials(msg.as_ref(), secrets))
    }

    /// Machine-readable error code serialized to the frontend.
    pub fn code(&self) -> &'static str {
        match self {
            Self::ConnectionFailed(_) => "connection_failed",
            Self::AuthenticationFailed(_) => "authentication_failed",
            Self::InvalidConfig(_) => "invalid_config",
            Self::NotFound(_) => "not_found",
            Self::QueryFailed(_) => "query_failed",
            Self::ReadOnlyViolation(_) => "read_only_violation",
            Self::Cancelled => "cancelled",
            Self::Unsupported(_) => "unsupported",
            Self::Internal(_) => "internal",
        }
    }

    /// Masked detail message associated with this error.
    pub fn message(&self) -> String {
        match self {
            Self::ConnectionFailed(m)
            | Self::AuthenticationFailed(m)
            | Self::InvalidConfig(m)
            | Self::NotFound(m)
            | Self::QueryFailed(m)
            | Self::ReadOnlyViolation(m)
            | Self::Unsupported(m)
            | Self::Internal(m) => mask_credentials(m, &[]),
            Self::Cancelled => "operation cancelled".to_string(),
        }
    }
}

impl fmt::Debug for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConnectionFailed(m) => f
                .debug_tuple("ConnectionFailed")
                .field(&mask_credentials(m, &[]))
                .finish(),
            Self::AuthenticationFailed(m) => f
                .debug_tuple("AuthenticationFailed")
                .field(&mask_credentials(m, &[]))
                .finish(),
            Self::InvalidConfig(m) => f
                .debug_tuple("InvalidConfig")
                .field(&mask_credentials(m, &[]))
                .finish(),
            Self::NotFound(m) => f
                .debug_tuple("NotFound")
                .field(&mask_credentials(m, &[]))
                .finish(),
            Self::QueryFailed(m) => f
                .debug_tuple("QueryFailed")
                .field(&mask_credentials(m, &[]))
                .finish(),
            Self::ReadOnlyViolation(m) => f
                .debug_tuple("ReadOnlyViolation")
                .field(&mask_credentials(m, &[]))
                .finish(),
            Self::Cancelled => f.write_str("Cancelled"),
            Self::Unsupported(m) => f
                .debug_tuple("Unsupported")
                .field(&mask_credentials(m, &[]))
                .finish(),
            Self::Internal(m) => f
                .debug_tuple("Internal")
                .field(&mask_credentials(m, &[]))
                .finish(),
        }
    }
}

impl Serialize for DbError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("DbError", 2)?;
        state.serialize_field("code", self.code())?;
        state.serialize_field("message", &self.message())?;
        state.end()
    }
}

/// Returns `true` if the given option/parameter key name refers to a credential.
pub(crate) fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SENSITIVE_KEYS.iter().any(|k| {
        lower == *k
            || lower.ends_with(&format!("_{k}"))
            || lower.ends_with(&format!("-{k}"))
    })
}

/// Masks credentials and secrets in `input` by replacing them with `***`.
///
/// Masking runs in three passes:
/// 1. Replaces every non-empty string in `known_secrets` (longest first) with `***`.
/// 2. Masks URI userinfo passwords (`scheme://user:***@host...`), preserving scheme,
///    username, and host.
/// 3. Masks key-value credential pairs (`password`, `pwd`, `pass`, `secret`, `token`,
///    `auth`, case-insensitive) separated by `=` up to `;`, `&`, whitespace, or end of string.
pub fn mask_credentials(input: &str, known_secrets: &[&str]) -> String {
    let mut masked = input.to_string();

    // Pass 1: explicit known secrets (longest first to avoid partial replacements).
    let mut secrets: Vec<&str> = known_secrets
        .iter()
        .copied()
        .filter(|s| !s.is_empty())
        .collect();
    secrets.sort_unstable_by_key(|s| std::cmp::Reverse(s.len()));
    secrets.dedup();

    for secret in secrets {
        if masked.contains(secret) {
            masked = masked.replace(secret, MASK_TOKEN);
        }
    }

    // Pass 2: URI userinfo credentials (`scheme://user:secret@host`).
    masked = mask_uri_credentials(&masked);

    // Pass 3: key-value credential pairs (`Password=secret`, `Pwd=secret`, etc.).
    mask_kv_credentials(&masked)
}

fn mask_uri_credentials(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel_sep) = input[cursor..].find("://") {
        let sep_idx = cursor + rel_sep;

        if has_valid_scheme_before(bytes, sep_idx) {
            let auth_start = sep_idx + 3;
            let auth_end = find_authority_end(input, auth_start);
            let authority = &input[auth_start..auth_end];

            // Use the last '@' in the authority so passwords containing '@' are masked fully.
            if let Some(at_rel) = authority.rfind('@') {
                let userinfo = &authority[..at_rel];
                let host_part = &authority[at_rel..];

                if let Some(colon_rel) = userinfo.find(':') {
                    let user_with_colon = &userinfo[..=colon_rel];
                    let secret_part = &userinfo[colon_rel + 1..];

                    out.push_str(&input[cursor..auth_start]);
                    out.push_str(user_with_colon);
                    if !secret_part.is_empty() {
                        out.push_str(MASK_TOKEN);
                    }
                    out.push_str(host_part);
                    cursor = auth_end;
                    continue;
                }
            }
        }

        out.push_str(&input[cursor..sep_idx + 3]);
        cursor = sep_idx + 3;
    }

    out.push_str(&input[cursor..]);
    out
}

fn has_valid_scheme_before(bytes: &[u8], sep_idx: usize) -> bool {
    let mut start = sep_idx;
    while start > 0 {
        let b = bytes[start - 1];
        if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.') {
            start -= 1;
        } else {
            break;
        }
    }
    start < sep_idx && bytes[start].is_ascii_alphabetic()
}

fn find_authority_end(input: &str, start: usize) -> usize {
    for (rel, b) in input.as_bytes()[start..].iter().enumerate() {
        if b.is_ascii_whitespace()
            || matches!(
                b,
                b'/' | b'?'
                    | b'#'
                    | b'\''
                    | b'"'
                    | b'`'
                    | b'<'
                    | b'>'
                    | b')'
                    | b']'
                    | b'}'
                    | b','
                    | b';'
            )
        {
            return start + rel;
        }
    }
    input.len()
}

fn mask_kv_credentials(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < input.len() {
        let valid_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();

        if valid_boundary {
            if let Some((after_eq, val_start, val_end)) = match_kv_secret(input, i) {
                out.push_str(&input[i..after_eq]);
                out.push_str(&input[after_eq..val_start]);
                out.push_str(MASK_TOKEN);
                i = val_end;
                continue;
            }
        }

        let ch = input[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Attempts to match a sensitive `key=value` starting at `start`.
/// Returns `Some((index_after_eq, value_start, value_end))` when a non-empty value is matched.
fn match_kv_secret(input: &str, start: usize) -> Option<(usize, usize, usize)> {
    let bytes = input.as_bytes();
    let rest = &bytes[start..];

    let matched_key_len = SENSITIVE_KEYS.iter().find_map(|key| {
        let kb = key.as_bytes();
        if rest.len() >= kb.len() && rest[..kb.len()].eq_ignore_ascii_case(kb) {
            Some(kb.len())
        } else {
            None
        }
    })?;

    let mut pos = start + matched_key_len;
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }

    if pos >= bytes.len() || bytes[pos] != b'=' {
        return None;
    }

    let after_eq = pos + 1;
    let mut val_start = after_eq;
    while val_start < bytes.len() && matches!(bytes[val_start], b' ' | b'\t') {
        val_start += 1;
    }

    if val_start >= bytes.len() {
        return None;
    }

    let first = bytes[val_start];
    if first == b';' || first == b'&' || first.is_ascii_whitespace() {
        return None;
    }

    let val_end = if first == b'"' || first == b'\'' {
        let quote = first;
        let mut cur = val_start + 1;
        while cur < bytes.len() {
            if bytes[cur] == b'\\' && cur + 1 < bytes.len() {
                cur += 2;
                continue;
            }
            if bytes[cur] == quote {
                cur += 1;
                break;
            }
            cur += 1;
        }
        cur
    } else {
        let mut cur = val_start;
        while cur < bytes.len() {
            let b = bytes[cur];
            if b == b';' || b == b'&' || b.is_ascii_whitespace() {
                break;
            }
            cur += 1;
        }
        cur
    };

    if val_end == val_start {
        return None;
    }

    Some((after_eq, val_start, val_end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_explicit_known_secrets_in_display_debug_and_json() {
        let secret = "example-ephemeral-secret-9482";
        let err = DbError::connection_failed(
            format!("dial failed with credential {secret} on host db.local"),
            &[secret],
        );

        let display = err.to_string();
        let debug = format!("{err:?}");
        let json = serde_json::to_string(&err).expect("DbError must serialize");

        assert!(!display.contains(secret), "Display leaked secret: {display}");
        assert!(!debug.contains(secret), "Debug leaked secret: {debug}");
        assert!(!json.contains(secret), "JSON leaked secret: {json}");

        assert!(display.contains(MASK_TOKEN));
        assert!(debug.contains(MASK_TOKEN));

        let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(parsed["code"], "connection_failed");
        assert_eq!(
            parsed["message"],
            "dial failed with credential *** on host db.local"
        );
    }

    #[test]
    fn masks_overlapping_known_secrets_longest_first() {
        let out = mask_credentials("token is supersecret123", &["super", "supersecret123"]);
        assert_eq!(out, "token is ***");
    }

    #[test]
    fn masks_uri_credentials_automatically_across_schemes() {
        let cases = [
            (
                "postgres://alice:fake_pw_1@localhost:5432/app",
                "postgres://alice:***@localhost:5432/app",
            ),
            (
                "postgresql://bob:fake_pw_2@127.0.0.1:5432/db?sslmode=require",
                "postgresql://bob:***@127.0.0.1:5432/db?sslmode=require",
            ),
            (
                "mysql://root:fake_pw_3@db.internal:3306/shop",
                "mysql://root:***@db.internal:3306/shop",
            ),
            (
                "mongodb://admin:p@ss:with:colons@mongo.local:27017/admin",
                "mongodb://admin:***@mongo.local:27017/admin",
            ),
            (
                "mongodb+srv://svc:fake_pw_4@cluster0.example.net/db?authSource=admin",
                "mongodb+srv://svc:***@cluster0.example.net/db?authSource=admin",
            ),
            (
                "mssql://sa:fake_pw_5@127.0.0.1:1433/master",
                "mssql://sa:***@127.0.0.1:1433/master",
            ),
            (
                "sqlserver://sa:fake_pw_6@127.0.0.1:1433;database=master",
                "sqlserver://sa:***@127.0.0.1:1433;database=master",
            ),
            (
                "customdb://user:fake_pw_7@host.example/ns",
                "customdb://user:***@host.example/ns",
            ),
        ];

        for (raw, expected) in cases {
            let masked = mask_credentials(raw, &[]);
            assert_eq!(masked, expected, "failed for URI: {raw}");
        }
    }

    #[test]
    fn preserves_non_credential_uris() {
        assert_eq!(
            mask_credentials("postgres://alice@localhost:5432/app", &[]),
            "postgres://alice@localhost:5432/app"
        );
        assert_eq!(
            mask_credentials("https://example.com/user@domain", &[]),
            "https://example.com/user@domain"
        );
    }

    #[test]
    fn masks_key_value_credentials_automatically() {
        let raw = "Server=localhost;User Id=sa;Password=FakePass1;Pwd=FakePass2;Token=FakeTok3;secret=FakeSec4;auth=FakeAuth5;pass=FakePass6;Encrypt=true";
        let masked = mask_credentials(raw, &[]);
        assert_eq!(
            masked,
            "Server=localhost;User Id=sa;Password=***;Pwd=***;Token=***;secret=***;auth=***;pass=***;Encrypt=true"
        );
    }

    #[test]
    fn masks_query_string_and_quoted_kv_without_false_positives() {
        let raw = "authSource=admin&bypass=true&token=fake_tok&password=\"my secret value\"";
        let masked = mask_credentials(raw, &[]);
        assert_eq!(masked, "authSource=admin&bypass=true&token=***&password=***");
    }

    #[test]
    fn direct_variant_construction_still_masks_uri_and_kv_on_output() {
        let err = DbError::AuthenticationFailed(
            "failed for postgres://u:rawpass@host:5432/db Password=rawkv".to_string(),
        );
        assert!(!err.to_string().contains("rawpass"));
        assert!(!err.to_string().contains("rawkv"));
        assert!(!format!("{err:?}").contains("rawpass"));
        assert!(!format!("{err:?}").contains("rawkv"));
        let json = serde_json::to_string(&err).expect("serialize");
        assert!(!json.contains("rawpass"));
        assert!(!json.contains("rawkv"));
    }

    #[test]
    fn cancelled_serializes_cleanly() {
        let json = serde_json::to_value(DbError::cancelled()).expect("serialize");
        assert_eq!(json["code"], "cancelled");
        assert_eq!(json["message"], "operation cancelled");
    }
}
