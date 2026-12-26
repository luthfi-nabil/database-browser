use crate::error::DbError;
use crate::types::ConnectionProfile;
use std::time::Duration;

pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;
pub const DEFAULT_MAX_ROWS: u32 = 1000;
pub const MAX_ALLOWED_ROWS: u32 = 10_000;

/// Extracts and validates the host from `profile`, rejecting missing or empty values.
pub fn require_host(profile: &ConnectionProfile, secrets: &[&str]) -> Result<String, DbError> {
    let host = profile.host.as_deref().map(str::trim).unwrap_or("");
    if host.is_empty() {
        return Err(DbError::invalid_config(
            format!("{} connection requires a non-empty host", profile.kind),
            secrets,
        ));
    }
    Ok(host.to_string())
}

/// Parses `profile.options["connect_timeout_secs"]` or returns [`DEFAULT_CONNECT_TIMEOUT_SECS`].
pub fn parse_connect_timeout(
    profile: &ConnectionProfile,
    secrets: &[&str],
) -> Result<Duration, DbError> {
    match profile.options.get("connect_timeout_secs") {
        None => Ok(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS)),
        Some(raw) => {
            let trimmed = raw.trim();
            let secs: u64 = trimmed.parse().map_err(|_| {
                DbError::invalid_config(
                    format!("invalid connect_timeout_secs '{trimmed}': must be a positive integer"),
                    secrets,
                )
            })?;
            if secs == 0 {
                return Err(DbError::invalid_config(
                    "invalid connect_timeout_secs '0': must be greater than zero",
                    secrets,
                ));
            }
            Ok(Duration::from_secs(secs))
        }
    }
}

/// Clamps `max_rows` for `execute()` into `1..=10_000` (default `1000`).
pub fn clamp_max_rows(max_rows: Option<u32>) -> usize {
    max_rows
        .unwrap_or(DEFAULT_MAX_ROWS)
        .clamp(1, MAX_ALLOWED_ROWS) as usize
}

/// Strips SQL `--` line comments and `/* ... */` block comments (respecting quoted strings)
/// and collapses whitespace to single ASCII spaces for reliable statement-guard inspection.
#[cfg(any(feature = "postgres", feature = "mysql", feature = "mssql"))]
pub fn normalize_sql_for_guard(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        // Line comment: -- ... \n
        if i + 1 < len && bytes[i] == b'-' && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            out.push(' ');
            continue;
        }

        // Block comment: /* ... */ (supports nesting)
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i + 1 < len && depth > 0 {
                if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                i = len;
            }
            out.push(' ');
            continue;
        }

        // Single-quoted string literal: preserve placeholder so keywords inside strings don't trigger false positives.
        if bytes[i] == b'\'' {
            i += 1;
            while i < len {
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(" '' ");
            continue;
        }

        let ch = sql[i..].chars().next().expect("valid utf-8");
        if ch.is_whitespace() {
            out.push(' ');
        } else {
            out.push(ch.to_ascii_lowercase());
        }
        i += ch.len_utf8();
    }

    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Converts owned secret strings into `&str` slices for [`DbError`] constructors.
pub fn secret_refs(secrets: &[String]) -> Vec<&str> {
    secrets.iter().map(String::as_str).collect()
}

/// Pure-Rust `rustls` helpers shared by network drivers.
#[cfg(any(feature = "postgres", feature = "mysql", feature = "mssql"))]
pub mod tls {
    use std::sync::Once;

    static RING_INIT: Once = Once::new();

    /// Returns the pure-Rust `ring` CryptoProvider (portable on Windows GNU without NASM/CMake).
    #[allow(deprecated)]
    fn ring_provider() -> rustls::crypto::CryptoProvider {
        rustls::crypto::ring::default_provider()
    }

    /// Ensures the pure-Rust `ring` CryptoProvider is installed once per process.
    pub fn ensure_ring_provider() {
        RING_INIT.call_once(|| {
            let _ = ring_provider().install_default();
        });
    }

    #[cfg(feature = "postgres")]
    pub use pg_tls::build_rustls_config;

    #[cfg(feature = "postgres")]
    mod pg_tls {
        use super::{ensure_ring_provider, ring_provider};
        use crate::error::DbError;
        use crate::types::TlsMode;
        use rustls::client::danger::{
            HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
        };
        use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
        use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
        use std::sync::Arc;

        /// Builds a `rustls::ClientConfig` matching [`TlsMode`].
        ///
        /// - `VerifyCa` / `VerifyFull`: validates server certificates against Mozilla `webpki-roots`.
        /// - `Prefer` / `Require`: encrypts transport without rejecting self-signed server certificates
        ///   (matching libpq `prefer`/`require` semantics).
        pub fn build_rustls_config(mode: TlsMode, secrets: &[&str]) -> Result<ClientConfig, DbError> {
            ensure_ring_provider();

            let provider = Arc::new(ring_provider());
            let builder = ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| {
                    DbError::invalid_config(format!("TLS configuration error: {e}"), secrets)
                })?;

            match mode {
                TlsMode::Disabled => Err(DbError::invalid_config(
                    "cannot build TLS config when TlsMode::Disabled",
                    secrets,
                )),
                TlsMode::VerifyCa | TlsMode::VerifyFull => {
                    let mut roots = RootCertStore::empty();
                    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                    Ok(builder.with_root_certificates(roots).with_no_client_auth())
                }
                TlsMode::Prefer | TlsMode::Require => Ok(builder
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(AcceptAnyCertVerifier))
                    .with_no_client_auth()),
            }
        }

        #[derive(Debug)]
        struct AcceptAnyCertVerifier;

        impl ServerCertVerifier for AcceptAnyCertVerifier {
            fn verify_server_cert(
                &self,
                _end_entity: &CertificateDer<'_>,
                _intermediates: &[CertificateDer<'_>],
                _server_name: &ServerName<'_>,
                _ocsp_response: &[u8],
                _now: UnixTime,
            ) -> Result<ServerCertVerified, rustls::Error> {
                Ok(ServerCertVerified::assertion())
            }

            fn verify_tls12_signature(
                &self,
                _message: &[u8],
                _cert: &CertificateDer<'_>,
                _dss: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, rustls::Error> {
                Ok(HandshakeSignatureValid::assertion())
            }

            fn verify_tls13_signature(
                &self,
                _message: &[u8],
                _cert: &CertificateDer<'_>,
                _dss: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, rustls::Error> {
                Ok(HandshakeSignatureValid::assertion())
            }

            fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
                ring_provider()
                    .signature_verification_algorithms
                    .supported_schemes()
            }
        }
    }
}

#[cfg(test)]
pub mod test_support {
    /// Binds a temporary TCP listener on `127.0.0.1:0`, captures the ephemeral port,
    /// and immediately drops the listener so connecting to that port is refused.
    pub async fn unused_localhost_port() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral localhost port");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        port
    }
}
