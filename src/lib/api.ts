import { invoke } from "@tauri-apps/api/core";
import type {
  ActiveConnection,
  AppInfo,
  AppearanceSettings,
  DbKind,
  EntityRef,
  EntitySchema,
  PageRequest,
  ProfileSummary,
  QueryTemplate,
  ResultSet,
  SaveProfileInput,
  StoragePaths,
  TemplateContext,
  TemplateLanguage,
  TestConnectionResult,
} from "./types";

export const api = {
  appInfo(): Promise<AppInfo> {
    return invoke<AppInfo>("app_info");
  },

  getStoragePaths(): Promise<StoragePaths> {
    return invoke<StoragePaths>("get_storage_paths");
  },

  listProfiles(): Promise<ProfileSummary[]> {
    return invoke<ProfileSummary[]>("list_profiles");
  },

  saveProfile(input: SaveProfileInput): Promise<ProfileSummary> {
    return invoke<ProfileSummary>("save_profile", { input });
  },

  deleteProfile(id: string): Promise<void> {
    return invoke<void>("delete_profile", { id });
  },

  testProfileConnection(input: SaveProfileInput): Promise<TestConnectionResult> {
    return invoke<TestConnectionResult>("test_profile_connection", { input });
  },

  connectProfile(id: string): Promise<ActiveConnection> {
    return invoke<ActiveConnection>("connect_profile", { id });
  },

  disconnectConnection(connectionId: string): Promise<void> {
    return invoke<void>("disconnect_connection", { connectionId });
  },

  listConnections(): Promise<ActiveConnection[]> {
    return invoke<ActiveConnection[]>("list_connections");
  },

  listDatabases(connectionId: string): Promise<string[]> {
    return invoke<string[]>("db_list_databases", { connectionId });
  },

  listSchemas(connectionId: string, database: string | null): Promise<string[]> {
    return invoke<string[]>("db_list_schemas", { connectionId, database });
  },

  listEntities(
    connectionId: string,
    database: string | null,
    schema: string | null,
  ): Promise<EntityRef[]> {
    return invoke<EntityRef[]>("db_list_entities", {
      connectionId,
      database,
      schema,
    });
  },

  describe(connectionId: string, entity: EntityRef): Promise<EntitySchema> {
    return invoke<EntitySchema>("db_describe", { connectionId, entity });
  },

  fetch(
    connectionId: string,
    entity: EntityRef,
    page: PageRequest,
  ): Promise<ResultSet> {
    return invoke<ResultSet>("db_fetch", { connectionId, entity, page });
  },

  execute(
    connectionId: string,
    query: string,
    maxRows: number | null,
  ): Promise<ResultSet> {
    return invoke<ResultSet>("db_execute", { connectionId, query, maxRows });
  },

  cancel(connectionId: string): Promise<void> {
    return invoke<void>("db_cancel", { connectionId });
  },

  loadAppearance(): Promise<AppearanceSettings> {
    return invoke<AppearanceSettings>("load_appearance");
  },

  saveAppearance(settings: AppearanceSettings): Promise<AppearanceSettings> {
    return invoke<AppearanceSettings>("save_appearance", { settings });
  },

  resetAppearance(): Promise<AppearanceSettings> {
    return invoke<AppearanceSettings>("reset_appearance");
  },

  listTemplates(language: TemplateLanguage | null): Promise<QueryTemplate[]> {
    return invoke<QueryTemplate[]>("list_templates", { language });
  },

  listTemplatesForDriver(
    kind: DbKind,
    includeGenericSql: boolean,
  ): Promise<QueryTemplate[]> {
    return invoke<QueryTemplate[]>("list_templates_for_driver", {
      kind,
      includeGenericSql,
    });
  },

  renderTemplate(
    templateId: string,
    context: TemplateContext,
  ): Promise<string> {
    return invoke<string>("render_template", { templateId, context });
  },
};
