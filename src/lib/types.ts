export type DbKind = "sqlite" | "postgres" | "mysql" | "mssql" | "mongo";

export type TlsMode =
  | "disabled"
  | "prefer"
  | "require"
  | "verify_ca"
  | "verify_full";

export type EntityKind = "table" | "view" | "collection";

export type ResultKind = "tabular" | "document" | "affected";

export interface AppInfo {
  name: string;
  version: string;
  enabled_drivers: DbKind[];
}

export interface StoragePaths {
  profiles_path: string;
  appearance_path: string;
}

export interface ProfileSummary {
  id: string;
  name: string;
  kind: DbKind;
  host: string | null;
  port: number | null;
  database: string | null;
  file_path: string | null;
  username: string | null;
  has_password: boolean;
  read_only: boolean;
  tls: TlsMode;
  options: Record<string, string>;
}

export interface SaveProfileInput {
  id: string | null;
  name: string;
  kind: DbKind;
  host: string | null;
  port: number | null;
  database: string | null;
  file_path: string | null;
  username: string | null;
  /** `null` preserves existing keychain password when editing; non-empty updates it. */
  password: string | null;
  /** Explicitly removes stored password from OS keychain when `true`. */
  clear_password?: boolean;
  read_only: boolean;
  tls: TlsMode;
  options: Record<string, string>;
}

export interface TestConnectionResult {
  ok: boolean;
  elapsed_ms: number;
  message: string;
}

export interface ActiveConnection {
  connection_id: string;
  profile_id: string;
  name: string;
  kind: DbKind;
  database: string | null;
  host: string | null;
  port: number | null;
  file_path: string | null;
  read_only: boolean;
}

export interface EntityRef {
  database: string | null;
  schema: string | null;
  name: string;
  kind: EntityKind;
}

export interface ColumnInfo {
  name: string;
  data_type: string;
  nullable: boolean;
  is_primary_key: boolean;
  default_value: string | null;
}

export interface IndexInfo {
  name: string;
  columns: string[];
  is_unique: boolean;
  is_primary: boolean;
}

export interface EntitySchema {
  entity: EntityRef;
  columns: ColumnInfo[];
  indexes: IndexInfo[];
  primary_key: string[];
  row_count_estimate: number | null;
}

export interface PageRequest {
  page: number;
  page_size: number;
}

export type CellValue =
  | { kind: "null" }
  | { kind: "bool"; value: boolean }
  | { kind: "int"; value: number }
  | { kind: "float"; value: number | "NaN" | "Infinity" | "-Infinity" }
  | { kind: "string"; value: string }
  | { kind: "bytes"; value: string }
  | { kind: "json"; value: unknown };

export interface ResultSet {
  kind: ResultKind;
  columns: string[];
  rows: CellValue[][];
  documents: unknown[];
  row_count: number;
  affected_rows: number | null;
  total_count: number | null;
  has_more: boolean;
  elapsed_ms: number;
}

export interface DbErrorPayload {
  code: string;
  message: string;
}

export type ThemeMode = "light" | "dark" | "system";
export type ResolvedThemeMode = "light" | "dark";

export interface CustomModeTokens {
  background: string | null;
  surface: string | null;
  primary: string | null;
  text: string | null;
  border: string | null;
}

export interface AppearanceSettings {
  version: number;
  mode: ThemeMode;
  accentPreset: string;
  customAccent: string | null;
  customTokens: {
    dark: CustomModeTokens;
    light: CustomModeTokens;
  };
}

export interface QueryHistoryEntry {
  id: number;
  time: string;
  query: string;
  elapsed_ms: number;
  rows: number;
  error: string | null;
}

export type TemplateLanguage =
  | "sql"
  | "sqlite"
  | "postgres"
  | "mysql"
  | "mssql"
  | "mongo";

export interface QueryTemplate {
  id: string;
  language: TemplateLanguage;
  title: string;
  description: string;
  preview: string;
  body: string;
}

export interface TemplateContext {
  database: string | null;
  schema: string | null;
  table: string | null;
  column: string | null;
  limit: number | null;
}

export const ENGINE_META: Record<
  DbKind,
  { label: string; shortTag: string; defaultPort: number | null; languageLabel: string }
> = {
  sqlite: { label: "SQLite", shortTag: "SQLite", defaultPort: null, languageLabel: "SQLite" },
  postgres: { label: "PostgreSQL", shortTag: "PG", defaultPort: 5432, languageLabel: "PostgreSQL" },
  mysql: { label: "MySQL", shortTag: "MySQL", defaultPort: 3306, languageLabel: "MySQL" },
  mssql: { label: "SQL Server", shortTag: "MSSQL", defaultPort: 1433, languageLabel: "T-SQL" },
  mongo: { label: "MongoDB", shortTag: "Mongo", defaultPort: 27017, languageLabel: "MongoDB" },
};

export function formatDbError(err: unknown): string {
  if (typeof err === "object" && err !== null && "message" in err) {
    const payload = err as Partial<DbErrorPayload>;
    if (payload.code && payload.message) {
      return `${payload.message} (${payload.code})`;
    }
    if (payload.message) {
      return String(payload.message);
    }
  }
  return String(err);
}
