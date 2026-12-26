use crate::error::DbError;
use crate::types::{ConnectionProfile, DbKind, EntityRef, EntitySchema, PageRequest, ResultSet};
use async_trait::async_trait;

/// Object-safe asynchronous interface implemented by every database driver.
#[async_trait]
pub trait DbDriver: Send + Sync {
    fn kind(&self) -> DbKind;
    fn is_read_only(&self) -> bool;

    async fn ping(&self) -> Result<(), DbError>;
    async fn close(&self) -> Result<(), DbError>;

    async fn list_databases(&self) -> Result<Vec<String>, DbError>;
    async fn list_schemas(&self, database: Option<&str>) -> Result<Vec<String>, DbError>;
    async fn list_entities(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
    ) -> Result<Vec<EntityRef>, DbError>;

    async fn describe(&self, entity: &EntityRef) -> Result<EntitySchema, DbError>;
    async fn fetch(&self, entity: &EntityRef, page: PageRequest) -> Result<ResultSet, DbError>;
    async fn execute(&self, query: &str, max_rows: Option<u32>) -> Result<ResultSet, DbError>;
    async fn cancel(&self) -> Result<(), DbError>;
}

/// Returns the list of database drivers compiled into this binary via Cargo features.
pub fn enabled_drivers() -> Vec<DbKind> {
    let mut list = Vec::new();
    if cfg!(feature = "sqlite") {
        list.push(DbKind::Sqlite);
    }
    if cfg!(feature = "postgres") {
        list.push(DbKind::Postgres);
    }
    if cfg!(feature = "mysql") {
        list.push(DbKind::Mysql);
    }
    if cfg!(feature = "mssql") {
        list.push(DbKind::Mssql);
    }
    if cfg!(feature = "mongo") {
        list.push(DbKind::Mongo);
    }
    list
}

/// Opens a database connection using the driver matching `profile.kind`.
///
/// Returns [`DbError::Unsupported`] when the corresponding Cargo feature is not compiled in.
pub async fn connect(profile: &ConnectionProfile) -> Result<Box<dyn DbDriver>, DbError> {
    match profile.kind {
        #[cfg(feature = "sqlite")]
        DbKind::Sqlite => {
            let driver = crate::drivers::sqlite::SqliteDriver::connect(profile).await?;
            Ok(Box::new(driver))
        }
        #[cfg(feature = "postgres")]
        DbKind::Postgres => {
            let driver = crate::drivers::postgres::PostgresDriver::connect(profile).await?;
            Ok(Box::new(driver))
        }
        #[cfg(feature = "mysql")]
        DbKind::Mysql => {
            let driver = crate::drivers::mysql::MysqlDriver::connect(profile).await?;
            Ok(Box::new(driver))
        }
        #[cfg(feature = "mssql")]
        DbKind::Mssql => {
            let driver = crate::drivers::mssql::MssqlDriver::connect(profile).await?;
            Ok(Box::new(driver))
        }
        #[cfg(feature = "mongo")]
        DbKind::Mongo => {
            let driver = crate::drivers::mongo::MongoDriver::connect(profile).await?;
            Ok(Box::new(driver))
        }
        #[allow(unreachable_patterns)]
        kind => {
            let secrets = profile.known_secrets();
            Err(DbError::unsupported(
                format!("driver '{kind}' is not enabled in this build"),
                &secrets,
            ))
        }
    }
}

/// Tests a connection profile by connecting, running `ping()`, and closing the connection.
///
/// Any error returned has credentials masked.
pub async fn test_connection(profile: &ConnectionProfile) -> Result<(), DbError> {
    let driver = connect(profile).await?;
    let ping_res = driver.ping().await;
    let close_res = driver.close().await;
    ping_res.and(close_res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "mongo"))]
    #[tokio::test]
    async fn connect_and_test_connection_return_unsupported_when_feature_disabled() {
        let profile = ConnectionProfile {
            id: "test-disabled".to_string(),
            name: "Disabled Mongo".to_string(),
            kind: DbKind::Mongo,
            host: Some("localhost".to_string()),
            port: Some(27017),
            ..Default::default()
        };

        let err = match connect(&profile).await {
            Ok(_) => panic!("disabled driver must not connect"),
            Err(e) => e,
        };
        assert_eq!(err.code(), "unsupported");

        let test_err = test_connection(&profile)
            .await
            .expect_err("test_connection should propagate unsupported error");
        assert_eq!(test_err.code(), "unsupported");
    }

    #[cfg(not(feature = "mssql"))]
    #[tokio::test]
    async fn mssql_returns_unsupported_when_feature_disabled() {
        let profile = ConnectionProfile {
            id: "test-mssql-disabled".to_string(),
            name: "Disabled MSSQL".to_string(),
            kind: DbKind::Mssql,
            host: Some("localhost".to_string()),
            port: Some(1433),
            ..Default::default()
        };

        let err = match connect(&profile).await {
            Ok(_) => panic!("disabled mssql feature must not connect"),
            Err(e) => e,
        };
        assert_eq!(err.code(), "unsupported");
    }

    #[cfg(not(feature = "mysql"))]
    #[tokio::test]
    async fn mysql_returns_unsupported_when_feature_disabled() {
        let profile = ConnectionProfile {
            id: "test-mysql-disabled".to_string(),
            name: "Disabled MySQL".to_string(),
            kind: DbKind::Mysql,
            host: Some("localhost".to_string()),
            port: Some(3306),
            ..Default::default()
        };

        let err = match connect(&profile).await {
            Ok(_) => panic!("disabled mysql feature must not connect"),
            Err(e) => e,
        };
        assert_eq!(err.code(), "unsupported");
    }

    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn postgres_returns_unsupported_when_feature_disabled() {
        let profile = ConnectionProfile {
            id: "test-pg-disabled".to_string(),
            name: "Disabled Postgres".to_string(),
            kind: DbKind::Postgres,
            host: Some("localhost".to_string()),
            port: Some(5432),
            ..Default::default()
        };

        let err = match connect(&profile).await {
            Ok(_) => panic!("disabled postgres feature must not connect"),
            Err(e) => e,
        };
        assert_eq!(err.code(), "unsupported");
    }

    #[cfg(not(feature = "sqlite"))]
    #[tokio::test]
    async fn sqlite_returns_unsupported_when_feature_disabled() {
        let profile = ConnectionProfile {
            id: "test-sqlite-disabled".to_string(),
            name: "Disabled SQLite".to_string(),
            kind: DbKind::Sqlite,
            file_path: Some(":memory:".to_string()),
            ..Default::default()
        };

        let err = match connect(&profile).await {
            Ok(_) => panic!("disabled sqlite feature must not connect"),
            Err(e) => e,
        };
        assert_eq!(err.code(), "unsupported");
    }

    #[test]
    fn trait_is_object_safe() {
        fn _assert_object_safe(_: &dyn DbDriver) {}
    }
}
