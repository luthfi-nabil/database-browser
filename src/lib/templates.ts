import type { EntityRef, TemplateContext, TemplateLanguage } from "./types";

export const TEMPLATE_LANGUAGE_LABELS: Record<TemplateLanguage, string> = {
  sql: "Generic SQL",
  sqlite: "SQLite",
  postgres: "PostgreSQL",
  mysql: "MySQL",
  mssql: "T-SQL",
  mongo: "MongoDB",
};

export function templateContextFromEntity(
  entity: EntityRef | null,
  firstColumn?: string,
  limit?: number,
): TemplateContext {
  return {
    database: entity?.database ?? null,
    schema: entity?.schema ?? null,
    table: entity?.name ?? null,
    column: firstColumn ?? null,
    limit: limit ?? 100,
  };
}
