use crate::driver::{self, DbDriver};
use crate::error::DbError;
use crate::types::{ConnectionProfile, DbKind};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;

static CONN_SEQ: AtomicU64 = AtomicU64::new(1);

/// Public metadata for an active open connection (never exposes credentials).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActiveConnection {
    pub connection_id: String,
    pub profile_id: String,
    pub name: String,
    pub kind: DbKind,
    pub database: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub file_path: Option<String>,
    pub read_only: bool,
}

struct ConnectionEntry {
    info: ActiveConnection,
    driver: Arc<dyn DbDriver>,
}

/// Thread-safe registry of currently open database connections keyed by `connection_id`.
#[derive(Default)]
pub struct ConnectionRegistry {
    entries: RwLock<HashMap<String, ConnectionEntry>>,
}

impl ConnectionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Connects to the database described by `profile` and registers the open session.
    pub async fn open(&self, profile: &ConnectionProfile) -> Result<ActiveConnection, DbError> {
        let boxed = driver::connect(profile).await?;
        let driver: Arc<dyn DbDriver> = Arc::from(boxed);
        let seq = CONN_SEQ.fetch_add(1, Ordering::Relaxed);
        let connection_id = format!("conn-{seq}");

        let info = ActiveConnection {
            connection_id: connection_id.clone(),
            profile_id: profile.id.clone(),
            name: profile.name.clone(),
            kind: profile.kind,
            database: profile.database.clone(),
            host: profile.host.clone(),
            port: profile.port,
            file_path: profile.file_path.clone(),
            read_only: profile.read_only,
        };

        let mut guard = self.entries.write().await;
        guard.insert(
            connection_id,
            ConnectionEntry {
                info: info.clone(),
                driver,
            },
        );
        Ok(info)
    }

    /// Looks up the driver handle for an open `connection_id`.
    pub async fn get(&self, connection_id: &str) -> Result<Arc<dyn DbDriver>, DbError> {
        let guard = self.entries.read().await;
        guard
            .get(connection_id)
            .map(|entry| Arc::clone(&entry.driver))
            .ok_or_else(|| {
                DbError::not_found(format!("active connection '{connection_id}' not found"), &[])
            })
    }

    /// Closes and removes an active connection by `connection_id`.
    pub async fn close(&self, connection_id: &str) -> Result<(), DbError> {
        let removed = {
            let mut guard = self.entries.write().await;
            guard.remove(connection_id)
        };
        if let Some(entry) = removed {
            entry.driver.close().await?;
        }
        Ok(())
    }

    /// Returns metadata for all currently open connections, ordered by `connection_id`.
    pub async fn list(&self) -> Vec<ActiveConnection> {
        let guard = self.entries.read().await;
        let mut items: Vec<ActiveConnection> =
            guard.values().map(|entry| entry.info.clone()).collect();
        items.sort_by(|a, b| a.connection_id.cmp(&b.connection_id));
        items
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn registry_opens_queries_and_closes_sqlite_connection() {
        let registry = ConnectionRegistry::new();
        let profile = ConnectionProfile {
            id: "mem-1".to_string(),
            name: "In-Memory SQLite".to_string(),
            kind: DbKind::Sqlite,
            file_path: Some(":memory:".to_string()),
            read_only: true,
            ..Default::default()
        };

        let opened = registry.open(&profile).await.expect("open connection");
        assert_eq!(opened.profile_id, "mem-1");
        assert_eq!(registry.list().await.len(), 1);

        let driver = registry
            .get(&opened.connection_id)
            .await
            .expect("get open driver");
        let rs = driver.execute("SELECT 42 AS answer", None).await.expect("query");
        assert_eq!(rs.row_count, 1);

        registry
            .close(&opened.connection_id)
            .await
            .expect("close connection");
        assert!(registry.list().await.is_empty());
        assert_eq!(
            registry
                .get(&opened.connection_id)
                .await
                .err()
                .expect("missing after close")
                .code(),
            "not_found"
        );
    }
}
