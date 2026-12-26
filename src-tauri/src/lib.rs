pub mod appearance_store;
pub mod connection_store;
pub mod driver;
pub mod drivers;
pub mod error;
pub mod registry;
pub mod templates;
pub mod types;

use appearance_store::{AppearanceSettings, AppearanceStore};
use connection_store::{ConnectionStore, OsKeychainSecretStore, ProfileSummary, SaveProfileInput};
use error::DbError;
use registry::{ActiveConnection, ConnectionRegistry};
use serde::Serialize;
use std::sync::Arc;
use std::time::Instant;
use tauri::{Manager, State};
use templates::{QueryTemplate, TemplateContext, TemplateLanguage};
use types::{DbKind, EntityRef, EntitySchema, PageRequest, ResultSet};

/// Basic application metadata returned to the webview shell.
#[derive(Debug, Clone, Serialize)]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    pub enabled_drivers: Vec<DbKind>,
}

/// Real `app_data_dir` file paths displayed in the UI.
#[derive(Debug, Clone, Serialize)]
pub struct StoragePaths {
    pub profiles_path: String,
    pub appearance_path: String,
}

/// Result returned by `test_profile_connection`.
#[derive(Debug, Clone, Serialize)]
pub struct TestConnectionResult {
    pub ok: bool,
    pub elapsed_ms: u64,
    pub message: String,
}

pub struct AppState {
    pub connections: ConnectionStore,
    pub appearance: AppearanceStore,
    pub registry: ConnectionRegistry,
}

#[tauri::command]
fn app_info() -> AppInfo {
    AppInfo {
        name: "Database Browser".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        enabled_drivers: driver::enabled_drivers(),
    }
}

#[tauri::command]
fn get_storage_paths(state: State<'_, AppState>) -> StoragePaths {
    StoragePaths {
        profiles_path: state.connections.profiles_path().display().to_string(),
        appearance_path: state.appearance.path().display().to_string(),
    }
}

#[tauri::command]
fn list_profiles(state: State<'_, AppState>) -> Result<Vec<ProfileSummary>, DbError> {
    state.connections.list()
}

#[tauri::command]
fn save_profile(
    state: State<'_, AppState>,
    input: SaveProfileInput,
) -> Result<ProfileSummary, DbError> {
    state.connections.save(input)
}

#[tauri::command]
fn delete_profile(state: State<'_, AppState>, id: String) -> Result<(), DbError> {
    state.connections.delete(&id)
}

#[tauri::command]
async fn test_profile_connection(
    state: State<'_, AppState>,
    input: SaveProfileInput,
) -> Result<TestConnectionResult, DbError> {
    let profile = state.connections.resolve_for_test(input)?;
    let kind = profile.kind;
    let start = Instant::now();
    driver::test_connection(&profile).await?;
    let elapsed_ms = start.elapsed().as_millis() as u64;
    Ok(TestConnectionResult {
        ok: true,
        elapsed_ms,
        message: format!("Connection succeeded ({kind})"),
    })
}

#[tauri::command]
async fn connect_profile(
    state: State<'_, AppState>,
    id: String,
) -> Result<ActiveConnection, DbError> {
    let profile = state.connections.resolve_for_connect(&id)?;
    state.registry.open(&profile).await
}

#[tauri::command]
async fn disconnect_connection(
    state: State<'_, AppState>,
    connection_id: String,
) -> Result<(), DbError> {
    state.registry.close(&connection_id).await
}

#[tauri::command]
async fn list_connections(state: State<'_, AppState>) -> Result<Vec<ActiveConnection>, DbError> {
    Ok(state.registry.list().await)
}

#[tauri::command]
async fn db_list_databases(
    state: State<'_, AppState>,
    connection_id: String,
) -> Result<Vec<String>, DbError> {
    let driver = state.registry.get(&connection_id).await?;
    driver.list_databases().await
}

#[tauri::command]
async fn db_list_schemas(
    state: State<'_, AppState>,
    connection_id: String,
    database: Option<String>,
) -> Result<Vec<String>, DbError> {
    let driver = state.registry.get(&connection_id).await?;
    driver.list_schemas(database.as_deref()).await
}

#[tauri::command]
async fn db_list_entities(
    state: State<'_, AppState>,
    connection_id: String,
    database: Option<String>,
    schema: Option<String>,
) -> Result<Vec<EntityRef>, DbError> {
    let driver = state.registry.get(&connection_id).await?;
    driver
        .list_entities(database.as_deref(), schema.as_deref())
        .await
}

#[tauri::command]
async fn db_describe(
    state: State<'_, AppState>,
    connection_id: String,
    entity: EntityRef,
) -> Result<EntitySchema, DbError> {
    let driver = state.registry.get(&connection_id).await?;
    driver.describe(&entity).await
}

#[tauri::command]
async fn db_fetch(
    state: State<'_, AppState>,
    connection_id: String,
    entity: EntityRef,
    page: PageRequest,
) -> Result<ResultSet, DbError> {
    let driver = state.registry.get(&connection_id).await?;
    driver.fetch(&entity, page).await
}

#[tauri::command]
async fn db_execute(
    state: State<'_, AppState>,
    connection_id: String,
    query: String,
    max_rows: Option<u32>,
) -> Result<ResultSet, DbError> {
    let driver = state.registry.get(&connection_id).await?;
    driver.execute(&query, max_rows).await
}

#[tauri::command]
async fn db_cancel(state: State<'_, AppState>, connection_id: String) -> Result<(), DbError> {
    let driver = state.registry.get(&connection_id).await?;
    driver.cancel().await
}

#[tauri::command]
fn load_appearance(state: State<'_, AppState>) -> Result<AppearanceSettings, DbError> {
    state.appearance.load()
}

#[tauri::command]
fn save_appearance(
    state: State<'_, AppState>,
    settings: AppearanceSettings,
) -> Result<AppearanceSettings, DbError> {
    state.appearance.save(settings)
}

#[tauri::command]
fn reset_appearance(state: State<'_, AppState>) -> Result<AppearanceSettings, DbError> {
    state.appearance.reset()
}

#[tauri::command]
fn list_templates(language: Option<TemplateLanguage>) -> Vec<QueryTemplate> {
    templates::list_templates(language)
}

#[tauri::command]
fn list_templates_for_driver(kind: DbKind, include_generic_sql: bool) -> Vec<QueryTemplate> {
    templates::list_templates_for_driver(kind, include_generic_sql)
}

#[tauri::command]
fn render_template(template_id: String, context: TemplateContext) -> Result<String, DbError> {
    templates::render_template(&template_id, &context)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let app_data_dir = app.path().app_data_dir()?;
            let secret_store = Arc::new(OsKeychainSecretStore::default());
            let state = AppState {
                connections: ConnectionStore::new(&app_data_dir, secret_store),
                appearance: AppearanceStore::new(&app_data_dir),
                registry: ConnectionRegistry::new(),
            };
            app.manage(state);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            app_info,
            get_storage_paths,
            list_profiles,
            save_profile,
            delete_profile,
            test_profile_connection,
            connect_profile,
            disconnect_connection,
            list_connections,
            db_list_databases,
            db_list_schemas,
            db_list_entities,
            db_describe,
            db_fetch,
            db_execute,
            db_cancel,
            load_appearance,
            save_appearance,
            reset_appearance,
            list_templates,
            list_templates_for_driver,
            render_template,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Database Browser");
}
