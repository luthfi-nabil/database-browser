use crate::error::{is_sensitive_key, DbError};
use crate::types::{ConnectionProfile, DbKind, TlsMode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const PROFILES_FILE_NAME: &str = "profiles.json";
const KEYCHAIN_SERVICE: &str = "com.databasebrowser.app";

static ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Abstraction over OS credential storage so production uses the OS keychain
/// (Windows Credential Manager on Windows) while unit tests remain isolated.
pub trait SecretStore: Send + Sync {
    fn get_secret(&self, key: &str) -> Result<Option<String>, DbError>;
    fn set_secret(&self, key: &str, secret: &str) -> Result<(), DbError>;
    fn delete_secret(&self, key: &str) -> Result<(), DbError>;
}

/// Production OS keychain store backed by `keyring` (Windows Credential Manager on Windows).
pub struct OsKeychainSecretStore {
    service: String,
}

impl Default for OsKeychainSecretStore {
    fn default() -> Self {
        Self::new(KEYCHAIN_SERVICE)
    }
}

impl OsKeychainSecretStore {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }
}

impl SecretStore for OsKeychainSecretStore {
    fn get_secret(&self, key: &str) -> Result<Option<String>, DbError> {
        let entry = keyring::Entry::new(&self.service, key)
            .map_err(|e| DbError::internal(format!("OS keychain entry error: {e}"), &[]))?;
        match entry.get_password() {
            Ok(pw) => Ok(Some(pw)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(DbError::internal(
                format!("OS keychain read error: {e}"),
                &[],
            )),
        }
    }

    fn set_secret(&self, key: &str, secret: &str) -> Result<(), DbError> {
        let entry = keyring::Entry::new(&self.service, key)
            .map_err(|e| DbError::internal(format!("OS keychain entry error: {e}"), &[secret]))?;
        entry.set_password(secret).map_err(|e| {
            DbError::internal(format!("OS keychain write error: {e}"), &[secret])
        })
    }

    fn delete_secret(&self, key: &str) -> Result<(), DbError> {
        let entry = keyring::Entry::new(&self.service, key)
            .map_err(|e| DbError::internal(format!("OS keychain entry error: {e}"), &[]))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(DbError::internal(
                format!("OS keychain delete error: {e}"),
                &[],
            )),
        }
    }
}

/// Safe public summary of a saved profile returned to the frontend (never contains secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileSummary {
    pub id: String,
    pub name: String,
    pub kind: DbKind,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub database: Option<String>,
    pub file_path: Option<String>,
    pub username: Option<String>,
    pub has_password: bool,
    pub read_only: bool,
    pub tls: TlsMode,
    pub options: BTreeMap<String, String>,
}

/// Input payload from the frontend for creating, updating, or testing a profile.
#[derive(Clone, Deserialize)]
pub struct SaveProfileInput {
    pub id: Option<String>,
    pub name: String,
    pub kind: DbKind,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub database: Option<String>,
    pub file_path: Option<String>,
    pub username: Option<String>,
    /// `None` preserves an existing keychain password when editing; `Some(pw)` sets/updates it.
    pub password: Option<String>,
    /// When `true`, removes any stored password from the OS keychain.
    #[serde(default)]
    pub clear_password: bool,
    #[serde(default = "default_read_only")]
    pub read_only: bool,
    #[serde(default)]
    pub tls: TlsMode,
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

fn default_read_only() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredProfile {
    id: String,
    name: String,
    kind: DbKind,
    host: Option<String>,
    port: Option<u16>,
    database: Option<String>,
    file_path: Option<String>,
    username: Option<String>,
    has_password: bool,
    read_only: bool,
    tls: TlsMode,
    #[serde(default)]
    options: BTreeMap<String, String>,
    #[serde(default)]
    secret_option_keys: Vec<String>,
}

impl From<&StoredProfile> for ProfileSummary {
    fn from(stored: &StoredProfile) -> Self {
        Self {
            id: stored.id.clone(),
            name: stored.name.clone(),
            kind: stored.kind,
            host: stored.host.clone(),
            port: stored.port,
            database: stored.database.clone(),
            file_path: stored.file_path.clone(),
            username: stored.username.clone(),
            has_password: stored.has_password,
            read_only: stored.read_only,
            tls: stored.tls,
            options: stored.options.clone(),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ProfilesFile {
    version: u32,
    profiles: Vec<StoredProfile>,
}

/// Persists connection profile metadata in `<app_data_dir>/profiles.json` and stores
/// all passwords and sensitive options exclusively in the OS keychain.
pub struct ConnectionStore {
    profiles_path: PathBuf,
    secrets: Arc<dyn SecretStore>,
    lock: Mutex<()>,
}

impl ConnectionStore {
    pub fn new(app_data_dir: impl AsRef<Path>, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            profiles_path: app_data_dir.as_ref().join(PROFILES_FILE_NAME),
            secrets,
            lock: Mutex::new(()),
        }
    }

    pub fn profiles_path(&self) -> &Path {
        &self.profiles_path
    }

    /// Lists all saved profiles without secrets.
    pub fn list(&self) -> Result<Vec<ProfileSummary>, DbError> {
        let _guard = self.lock.lock().expect("connection store mutex");
        let file = self.read_file()?;
        Ok(file.profiles.iter().map(ProfileSummary::from).collect())
    }

    /// Creates or updates a saved profile in `app_data_dir/profiles.json`, storing any
    /// password or sensitive option strictly in the OS keychain.
    pub fn save(&self, input: SaveProfileInput) -> Result<ProfileSummary, DbError> {
        let _guard = self.lock.lock().expect("connection store mutex");
        let name = input.name.trim().to_string();
        if name.is_empty() {
            return Err(DbError::invalid_config(
                "profile name must not be empty",
                &[],
            ));
        }

        let mut file = self.read_file()?;
        let id = input
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(generate_profile_id);

        let existing = file.profiles.iter().find(|p| p.id == id).cloned();

        // Manage password in OS keychain.
        let pw_key = password_key(&id);
        let has_password = if input.kind == DbKind::Sqlite || input.clear_password {
            self.secrets.delete_secret(&pw_key)?;
            false
        } else if let Some(pw) = input.password.as_deref().filter(|s| !s.is_empty()) {
            self.secrets.set_secret(&pw_key, pw)?;
            true
        } else {
            existing.as_ref().map(|e| e.has_password).unwrap_or(false)
        };

        // Partition non-sensitive vs sensitive options so no secret ever touches profiles.json.
        let mut plain_options = BTreeMap::new();
        let mut secret_option_keys: Vec<String> = existing
            .as_ref()
            .map(|e| e.secret_option_keys.clone())
            .unwrap_or_default();

        for (k, v) in input.options {
            let trimmed_k = k.trim().to_string();
            if trimmed_k.is_empty() {
                continue;
            }
            if is_sensitive_key(&trimmed_k) {
                let opt_key = option_secret_key(&id, &trimmed_k);
                if v.is_empty() {
                    self.secrets.delete_secret(&opt_key)?;
                    secret_option_keys.retain(|x| x != &trimmed_k);
                } else {
                    self.secrets.set_secret(&opt_key, &v)?;
                    if !secret_option_keys.contains(&trimmed_k) {
                        secret_option_keys.push(trimmed_k);
                    }
                }
            } else {
                plain_options.insert(trimmed_k, v);
            }
        }
        secret_option_keys.sort();

        let stored = StoredProfile {
            id: id.clone(),
            name,
            kind: input.kind,
            host: normalize_opt(input.host),
            port: input.port,
            database: normalize_opt(input.database),
            file_path: normalize_opt(input.file_path),
            username: normalize_opt(input.username),
            has_password,
            read_only: input.read_only,
            tls: input.tls,
            options: plain_options,
            secret_option_keys,
        };

        let summary = ProfileSummary::from(&stored);
        if let Some(slot) = file.profiles.iter_mut().find(|p| p.id == id) {
            *slot = stored;
        } else {
            file.profiles.push(stored);
        }

        self.write_file(&file)?;
        Ok(summary)
    }

    /// Deletes a saved profile and removes its credentials from the OS keychain.
    pub fn delete(&self, id: &str) -> Result<(), DbError> {
        let _guard = self.lock.lock().expect("connection store mutex");
        let mut file = self.read_file()?;
        let Some(pos) = file.profiles.iter().position(|p| p.id == id) else {
            return Err(DbError::not_found(
                format!("profile '{id}' not found"),
                &[],
            ));
        };
        let removed = file.profiles.remove(pos);

        self.secrets.delete_secret(&password_key(&removed.id))?;
        for opt_name in &removed.secret_option_keys {
            self.secrets
                .delete_secret(&option_secret_key(&removed.id, opt_name))?;
        }

        self.write_file(&file)?;
        Ok(())
    }

    /// Loads a saved profile together with its keychain secrets in memory for connecting.
    pub fn resolve_for_connect(&self, id: &str) -> Result<ConnectionProfile, DbError> {
        let _guard = self.lock.lock().expect("connection store mutex");
        let file = self.read_file()?;
        let stored = file
            .profiles
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| DbError::not_found(format!("profile '{id}' not found"), &[]))?;

        let password = if stored.has_password {
            self.secrets.get_secret(&password_key(&stored.id))?
        } else {
            None
        };

        let mut options = stored.options;
        for opt_name in &stored.secret_option_keys {
            if let Some(val) = self
                .secrets
                .get_secret(&option_secret_key(&stored.id, opt_name))?
            {
                options.insert(opt_name.clone(), val);
            }
        }

        Ok(ConnectionProfile {
            id: stored.id,
            name: stored.name,
            kind: stored.kind,
            host: stored.host,
            port: stored.port,
            database: stored.database,
            file_path: stored.file_path,
            username: stored.username,
            password,
            read_only: stored.read_only,
            tls: stored.tls,
            options,
        })
    }

    /// Builds an in-memory [`ConnectionProfile`] for testing a form submission.
    ///
    /// When editing an existing profile and `input.password` is `None` (and `clear_password` is
    /// `false`), resolves the saved password from the OS keychain so users can test without
    /// re-entering their credential.
    pub fn resolve_for_test(&self, input: SaveProfileInput) -> Result<ConnectionProfile, DbError> {
        let _guard = self.lock.lock().expect("connection store mutex");
        let id = input
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let password = if input.kind == DbKind::Sqlite || input.clear_password {
            None
        } else if let Some(pw) = input.password.filter(|s| !s.is_empty()) {
            Some(pw)
        } else if let Some(ref existing_id) = id {
            self.secrets.get_secret(&password_key(existing_id))?
        } else {
            None
        };

        Ok(ConnectionProfile {
            id: id.unwrap_or_else(|| "test-profile".to_string()),
            name: input.name.trim().to_string(),
            kind: input.kind,
            host: normalize_opt(input.host),
            port: input.port,
            database: normalize_opt(input.database),
            file_path: normalize_opt(input.file_path),
            username: normalize_opt(input.username),
            password,
            read_only: input.read_only,
            tls: input.tls,
            options: input.options,
        })
    }

    fn read_file(&self) -> Result<ProfilesFile, DbError> {
        if !self.profiles_path.exists() {
            return Ok(ProfilesFile {
                version: 1,
                profiles: Vec::new(),
            });
        }
        let raw = fs::read_to_string(&self.profiles_path).map_err(|e| {
            DbError::internal(format!("failed to read profiles file: {e}"), &[])
        })?;
        serde_json::from_str(&raw).map_err(|e| {
            DbError::internal(format!("failed to parse profiles file: {e}"), &[])
        })
    }

    fn write_file(&self, file: &ProfilesFile) -> Result<(), DbError> {
        if let Some(parent) = self.profiles_path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                DbError::internal(format!("failed to create app_data_dir: {e}"), &[])
            })?;
        }
        let payload = serde_json::to_string_pretty(&ProfilesFile {
            version: 1,
            profiles: file.profiles.clone(),
        })
        .map_err(|e| DbError::internal(format!("failed to serialize profiles: {e}"), &[]))?;

        let tmp_path = self.profiles_path.with_extension("json.tmp");
        fs::write(&tmp_path, payload).map_err(|e| {
            DbError::internal(format!("failed to write temporary profiles file: {e}"), &[])
        })?;
        // Windows `rename` fails if destination exists, so remove target first if present.
        if self.profiles_path.exists() {
            let _ = fs::remove_file(&self.profiles_path);
        }
        fs::rename(&tmp_path, &self.profiles_path).map_err(|e| {
            DbError::internal(format!("failed to replace profiles file: {e}"), &[])
        })
    }
}

fn normalize_opt(val: Option<String>) -> Option<String> {
    val.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn password_key(profile_id: &str) -> String {
    format!("profile:{profile_id}:password")
}

fn option_secret_key(profile_id: &str, opt_name: &str) -> String {
    format!("profile:{profile_id}:opt:{opt_name}")
}

fn generate_profile_id() -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("prof-{ts}-{seq}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct MemorySecretStore {
        map: Mutex<HashMap<String, String>>,
    }

    impl SecretStore for MemorySecretStore {
        fn get_secret(&self, key: &str) -> Result<Option<String>, DbError> {
            Ok(self.map.lock().expect("mem secrets").get(key).cloned())
        }

        fn set_secret(&self, key: &str, secret: &str) -> Result<(), DbError> {
            self.map
                .lock()
                .expect("mem secrets")
                .insert(key.to_string(), secret.to_string());
            Ok(())
        }

        fn delete_secret(&self, key: &str) -> Result<(), DbError> {
            self.map.lock().expect("mem secrets").remove(key);
            Ok(())
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "db_browser_store_{label}_{}_{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_input(pw: Option<&str>) -> SaveProfileInput {
        SaveProfileInput {
            id: None,
            name: "Staging Postgres".to_string(),
            kind: DbKind::Postgres,
            host: Some("pg.example.internal".to_string()),
            port: Some(5432),
            database: Some("shop_demo".to_string()),
            file_path: None,
            username: Some("demo_reader".to_string()),
            password: pw.map(ToOwned::to_owned),
            clear_password: false,
            read_only: true,
            tls: TlsMode::Require,
            options: BTreeMap::new(),
        }
    }

    #[test]
    fn saves_metadata_in_app_data_dir_and_never_writes_secrets_in_plain_text() {
        let dir = TempDir::new("no_plaintext");
        let secrets = Arc::new(MemorySecretStore::default());
        let store = ConnectionStore::new(&dir.0, secrets.clone());

        let fake_pw = "ephemeral-keychain-secret-8472";
        let fake_token = "ephemeral-option-token-9910";
        let mut input = sample_input(Some(fake_pw));
        input
            .options
            .insert("auth_token".to_string(), fake_token.to_string());
        input
            .options
            .insert("connect_timeout_secs".to_string(), "5".to_string());

        let saved = store.save(input).expect("save profile");
        assert!(saved.has_password);
        assert_eq!(saved.options.get("connect_timeout_secs").map(String::as_str), Some("5"));
        assert!(!saved.options.contains_key("auth_token"));

        // Verify profiles.json on disk contains ZERO plain-text secrets.
        let disk_json = fs::read_to_string(store.profiles_path()).expect("read profiles.json");
        assert!(
            !disk_json.contains(fake_pw),
            "profiles.json leaked password!"
        );
        assert!(
            !disk_json.contains(fake_token),
            "profiles.json leaked sensitive option!"
        );

        // Verify resolve_for_connect hydrates secrets from OS keychain store.
        let resolved = store
            .resolve_for_connect(&saved.id)
            .expect("resolve for connect");
        assert_eq!(resolved.password.as_deref(), Some(fake_pw));
        assert_eq!(
            resolved.options.get("auth_token").map(String::as_str),
            Some(fake_token)
        );
        assert_eq!(
            resolved
                .options
                .get("connect_timeout_secs")
                .map(String::as_str),
            Some("5")
        );
    }

    #[test]
    fn edit_preserves_password_clear_removes_it_and_delete_cleans_keychain() {
        let dir = TempDir::new("lifecycle");
        let secrets = Arc::new(MemorySecretStore::default());
        let store = ConnectionStore::new(&dir.0, secrets.clone());

        let pw = "ephemeral-keychain-pw-5511";
        let saved = store.save(sample_input(Some(pw))).expect("save");
        assert!(saved.has_password);

        // Edit without re-entering password preserves existing keychain secret.
        let mut edit = sample_input(None);
        edit.id = Some(saved.id.clone());
        edit.name = "Renamed Staging".to_string();
        let updated = store.save(edit).expect("update");
        assert!(updated.has_password);
        assert_eq!(updated.name, "Renamed Staging");
        let for_test = store
            .resolve_for_test(SaveProfileInput {
                id: Some(saved.id.clone()),
                ..sample_input(None)
            })
            .expect("resolve for test");
        assert_eq!(for_test.password.as_deref(), Some(pw));

        // Clear password removes it from secret store.
        let mut clear = sample_input(None);
        clear.id = Some(saved.id.clone());
        clear.clear_password = true;
        let cleared = store.save(clear).expect("clear password");
        assert!(!cleared.has_password);
        assert_eq!(
            secrets
                .get_secret(&password_key(&saved.id))
                .expect("read secret"),
            None
        );

        // Re-set password, then delete profile -> keychain entry cleaned up.
        let mut reset = sample_input(Some("ephemeral-temp-pw-3321"));
        reset.id = Some(saved.id.clone());
        store.save(reset).expect("re-set");
        store.delete(&saved.id).expect("delete");

        assert!(store.list().expect("list").is_empty());
        assert_eq!(
            secrets
                .get_secret(&password_key(&saved.id))
                .expect("secret gone"),
            None
        );
        assert_eq!(
            store
                .resolve_for_connect(&saved.id)
                .expect_err("missing")
                .code(),
            "not_found"
        );
    }

    #[test]
    fn rejects_empty_profile_name() {
        let dir = TempDir::new("empty_name");
        let store = ConnectionStore::new(&dir.0, Arc::new(MemorySecretStore::default()));
        let mut input = sample_input(None);
        input.name = "   ".to_string();
        let err = store.save(input).expect_err("empty name must fail");
        assert_eq!(err.code(), "invalid_config");
    }
}
