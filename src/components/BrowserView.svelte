<script lang="ts">
  import type { Snippet } from "svelte";
  import Icons from "./Icons.svelte";
  import { api } from "../lib/api";
  import {
    formatDbError,
    type ActiveConnection,
    type CellValue,
    type EntityRef,
    type EntitySchema,
    type ResultSet,
  } from "../lib/types";

  interface Props {
    sidebarNav: Snippet;
    topbar: Snippet;
    connection: ActiveConnection | null;
    onOpenInQuery: (entity: EntityRef, firstColumn?: string) => void;
    onGoConnections: () => void;
  }

  let { sidebarNav, topbar, connection, onOpenInQuery, onGoConnections }: Props = $props();

  interface TreeSchemaNode {
    name: string;
    expanded: boolean;
    loaded: boolean;
    entities: EntityRef[];
  }

  interface TreeDbNode {
    name: string;
    expanded: boolean;
    loaded: boolean;
    schemas: TreeSchemaNode[];
    entities: EntityRef[];
  }

  let treeFilter = $state("");
  let databases = $state<TreeDbNode[]>([]);
  let treeLoading = $state(false);
  let treeError = $state<string | null>(null);

  let selectedEntity = $state<EntityRef | null>(null);
  let activeTab = $state<"data" | "structure">("data");

  let page = $state(0);
  let pageSize = $state(100);
  let dataResult = $state<ResultSet | null>(null);
  let schemaResult = $state<EntitySchema | null>(null);
  let contentLoading = $state(false);
  let contentError = $state<string | null>(null);

  let loadedConnectionId = $state<string | null>(null);

  $effect(() => {
    const connId = connection?.connection_id ?? null;
    if (connId !== loadedConnectionId) {
      loadedConnectionId = connId;
      selectedEntity = null;
      dataResult = null;
      schemaResult = null;
      contentError = null;
      treeError = null;
      databases = [];
      if (connId) {
        void loadDatabases();
      }
    }
  });

  async function loadDatabases() {
    if (!connection) return;
    treeLoading = true;
    treeError = null;
    try {
      const dbNames = await api.listDatabases(connection.connection_id);
      const list = dbNames.length > 0 ? dbNames : [connection.database ?? "main"];
      databases = list.map((name) => ({
        name,
        expanded: false,
        loaded: false,
        schemas: [],
        entities: [],
      }));
      // Auto-expand the default connected database (or the first one).
      const targetIdx = Math.max(
        0,
        databases.findIndex((d) => connection.database && d.name === connection.database),
      );
      if (databases[targetIdx]) {
        await toggleDatabase(targetIdx);
      }
    } catch (err) {
      treeError = formatDbError(err);
    } finally {
      treeLoading = false;
    }
  }

  async function toggleDatabase(index: number) {
    if (!connection) return;
    const dbNode = databases[index];
    if (!dbNode) return;
    if (dbNode.expanded) {
      dbNode.expanded = false;
      return;
    }
    dbNode.expanded = true;
    if (dbNode.loaded) return;

    try {
      const schemaNames = await api.listSchemas(connection.connection_id, dbNode.name);
      if (schemaNames.length > 0) {
        dbNode.schemas = schemaNames.map((name) => ({
          name,
          expanded: false,
          loaded: false,
          entities: [],
        }));
        const defaultSchemaIdx = Math.max(
          0,
          dbNode.schemas.findIndex((s) => s.name === "public" || s.name === "dbo"),
        );
        if (dbNode.schemas[defaultSchemaIdx]) {
          await toggleSchema(index, defaultSchemaIdx);
        }
      } else {
        dbNode.entities = await api.listEntities(connection.connection_id, dbNode.name, null);
      }
      dbNode.loaded = true;
    } catch (err) {
      treeError = formatDbError(err);
    }
  }

  async function toggleSchema(dbIdx: number, schemaIdx: number) {
    if (!connection) return;
    const dbNode = databases[dbIdx];
    const schemaNode = dbNode?.schemas[schemaIdx];
    if (!dbNode || !schemaNode) return;
    if (schemaNode.expanded) {
      schemaNode.expanded = false;
      return;
    }
    schemaNode.expanded = true;
    if (schemaNode.loaded) return;

    try {
      schemaNode.entities = await api.listEntities(
        connection.connection_id,
        dbNode.name,
        schemaNode.name,
      );
      schemaNode.loaded = true;
    } catch (err) {
      treeError = formatDbError(err);
    }
  }

  function matchesFilter(entity: EntityRef): boolean {
    const q = treeFilter.trim().toLowerCase();
    return !q || entity.name.toLowerCase().includes(q);
  }

  function entitiesByKind(list: EntityRef[], kind: EntityRef["kind"]): EntityRef[] {
    return list.filter((e) => e.kind === kind && matchesFilter(e));
  }

  function isSelected(entity: EntityRef): boolean {
    return (
      selectedEntity !== null &&
      selectedEntity.name === entity.name &&
      selectedEntity.schema === entity.schema &&
      selectedEntity.database === entity.database
    );
  }

  async function selectEntity(entity: EntityRef) {
    selectedEntity = entity;
    page = 0;
    await loadEntityViews(entity);
  }

  async function loadEntityViews(entity: EntityRef) {
    if (!connection) return;
    contentLoading = true;
    contentError = null;
    try {
      const [desc, rows] = await Promise.all([
        api.describe(connection.connection_id, entity),
        api.fetch(connection.connection_id, entity, { page, page_size: pageSize }),
      ]);
      schemaResult = desc;
      dataResult = rows;
    } catch (err) {
      contentError = formatDbError(err);
    } finally {
      contentLoading = false;
    }
  }

  async function loadPage(nextPage: number) {
    if (!connection || !selectedEntity) return;
    page = Math.max(0, nextPage);
    contentLoading = true;
    contentError = null;
    try {
      dataResult = await api.fetch(connection.connection_id, selectedEntity, {
        page,
        page_size: pageSize,
      });
    } catch (err) {
      contentError = formatDbError(err);
    } finally {
      contentLoading = false;
    }
  }

  function formatCell(cell: CellValue): { text: string; cls: string } {
    switch (cell.kind) {
      case "null":
        return { text: "NULL", cls: "val-null" };
      case "bool":
        return { text: cell.value ? "true" : "false", cls: "val-num" };
      case "int":
      case "float":
        return { text: String(cell.value), cls: "val-num" };
      case "bytes":
        return { text: `base64(${cell.value.slice(0, 24)}${cell.value.length > 24 ? "..." : ""})`, cls: "val-null" };
      case "json":
        return { text: JSON.stringify(cell.value), cls: "val-json" };
      case "string":
        return { text: cell.value, cls: "" };
    }
  }

  function colMetaFor(colName: string) {
    return schemaResult?.columns.find((c) => c.name === colName) ?? null;
  }

  function breadcrumbFor(entity: EntityRef): string {
    const parts: string[] = [];
    if (entity.database) parts.push(entity.database);
    if (entity.schema) parts.push(entity.schema);
    return parts.length > 0 ? `${parts.join(" / ")} /` : "";
  }

  function kindLabel(kind: EntityRef["kind"]): string {
    if (kind === "view") return "View";
    if (kind === "collection") return "Collection";
    return "Table";
  }

  let pagerSummary = $derived.by(() => {
    if (!dataResult) return "";
    if (dataResult.row_count === 0) return "0 rows";
    const start = page * pageSize + 1;
    const end = start + dataResult.row_count - 1;
    return dataResult.has_more
      ? `Rows ${start} to ${end}, more rows available`
      : `Rows ${start} to ${end}, end of ${selectedEntity?.kind === "collection" ? "collection" : "table"}`;
  });
</script>

<div class="app">
  <aside class="sidebar">
    {@render sidebarNav()}
    {#if connection}
      <div class="sidebar-section">
        <div class="sidebar-section-head">
          <h2>Object explorer</h2>
          <button class="btn btn-xs" type="button" onclick={loadDatabases} disabled={treeLoading}>
            Refresh
          </button>
        </div>
        <div class="filter-box">
          <input
            class="input input-sm"
            bind:value={treeFilter}
            aria-label="Filter tables, views, or collections"
            placeholder="Filter tables, views"
          />
        </div>

        {#if treeError}
          <div class="tree-err">{treeError}</div>
        {/if}

        <div class="tree-list">
          {#each databases as dbNode, dbIdx (dbNode.name)}
            <button
              class="tree-node clickable"
              type="button"
              onclick={() => toggleDatabase(dbIdx)}
            >
              <Icons name={dbNode.expanded ? "chevron-down" : "chevron-right"} size={14} />
              <strong>{dbNode.name}</strong>
            </button>

            {#if dbNode.expanded}
              {#if dbNode.schemas.length > 0}
                {#each dbNode.schemas as schemaNode, sIdx (schemaNode.name)}
                  <button
                    class="tree-node l1 clickable"
                    type="button"
                    onclick={() => toggleSchema(dbIdx, sIdx)}
                  >
                    <Icons name={schemaNode.expanded ? "chevron-down" : "chevron-right"} size={14} />
                    <span>{schemaNode.name}</span>
                  </button>

                  {#if schemaNode.expanded}
                    {#if entitiesByKind(schemaNode.entities, "table").length > 0}
                      <div class="tree-node l2">Tables</div>
                      {#each entitiesByKind(schemaNode.entities, "table") as entity (entity.name)}
                        <button
                          class={["tree-node l3 clickable", isSelected(entity) && "selected"]}
                          type="button"
                          onclick={() => selectEntity(entity)}
                        >
                          {entity.name}
                        </button>
                      {/each}
                    {/if}
                    {#if entitiesByKind(schemaNode.entities, "view").length > 0}
                      <div class="tree-node l2">Views</div>
                      {#each entitiesByKind(schemaNode.entities, "view") as entity (entity.name)}
                        <button
                          class={["tree-node l3 clickable", isSelected(entity) && "selected"]}
                          type="button"
                          onclick={() => selectEntity(entity)}
                        >
                          {entity.name}
                        </button>
                      {/each}
                    {/if}
                  {/if}
                {/each}
              {:else}
                {#if entitiesByKind(dbNode.entities, "collection").length > 0}
                  <div class="tree-node l1 muted-heading">Collections</div>
                  {#each entitiesByKind(dbNode.entities, "collection") as entity (entity.name)}
                    <button
                      class={["tree-node l2-item clickable", isSelected(entity) && "selected"]}
                      type="button"
                      onclick={() => selectEntity(entity)}
                    >
                      {entity.name}
                    </button>
                  {/each}
                {/if}
                {#if entitiesByKind(dbNode.entities, "table").length > 0}
                  <div class="tree-node l1 muted-heading">Tables</div>
                  {#each entitiesByKind(dbNode.entities, "table") as entity (entity.name)}
                    <button
                      class={["tree-node l2-item clickable", isSelected(entity) && "selected"]}
                      type="button"
                      onclick={() => selectEntity(entity)}
                    >
                      {entity.name}
                    </button>
                  {/each}
                {/if}
                {#if entitiesByKind(dbNode.entities, "view").length > 0}
                  <div class="tree-node l1 muted-heading">Views</div>
                  {#each entitiesByKind(dbNode.entities, "view") as entity (entity.name)}
                    <button
                      class={["tree-node l2-item clickable", isSelected(entity) && "selected"]}
                      type="button"
                      onclick={() => selectEntity(entity)}
                    >
                      {entity.name}
                    </button>
                  {/each}
                {/if}
              {/if}
            {/if}
          {/each}
        </div>
      </div>
    {:else}
      <div class="sidebar-section">
        <div class="sidebar-section-head">
          <h2>Object explorer</h2>
        </div>
        <div class="tree-empty">Connect to a database to explore its objects.</div>
      </div>
    {/if}
  </aside>

  <div class="main">
    {@render topbar()}
    {#if !connection}
      <div class="empty-state">
        <h2>No active connection</h2>
        <p>Connect to a saved profile to browse databases, schemas, tables, and collections.</p>
        <button class="btn btn-primary" type="button" onclick={onGoConnections}>Open Connections</button>
      </div>
    {:else}
      <div class="browser-main">
      {#if !selectedEntity}
        <div class="empty-state">
          <h2>Select a table, view, or collection</h2>
          <p>Choose an object from the explorer to inspect its rows and structure.</p>
        </div>
      {:else}
        <div class="entity-header">
          <div class="entity-row">
            <div class="entity-title-wrap">
              {#if breadcrumbFor(selectedEntity)}
                <span class="breadcrumb">{breadcrumbFor(selectedEntity)}</span>
              {/if}
              <h1>{selectedEntity.name}</h1>
              <span class="entity-kind">{kindLabel(selectedEntity.kind)}</span>
            </div>
            <div class="entity-actions">
              <button
                class="btn btn-sm"
                type="button"
                onclick={() => selectedEntity && loadEntityViews(selectedEntity)}
                disabled={contentLoading}
              >
                {activeTab === "data" ? "Reload" : "Refresh schema"}
              </button>
              <button
                class="btn btn-sm btn-primary"
                type="button"
                onclick={() =>
                  selectedEntity &&
                  onOpenInQuery(selectedEntity, schemaResult?.columns[0]?.name)
                }
              >
                Open in Query
              </button>
            </div>
          </div>

          <div class="tabs-bar">
            <div class="tabs" role="tablist">
              <button
                class={["tab", activeTab === "data" && "active"]}
                type="button"
                role="tab"
                aria-selected={activeTab === "data"}
                onclick={() => (activeTab = "data")}
              >
                Data
              </button>
              <button
                class={["tab", activeTab === "structure" && "active"]}
                type="button"
                role="tab"
                aria-selected={activeTab === "structure"}
                onclick={() => (activeTab = "structure")}
              >
                Structure
              </button>
            </div>
            <div class="tab-summary">
              {#if activeTab === "data" && dataResult}
                {dataResult.row_count} {dataResult.kind === "document" ? "documents" : "rows"} loaded in {dataResult.elapsed_ms} ms
              {:else if activeTab === "structure" && schemaResult}
                {schemaResult.primary_key.length > 0
                  ? `Primary key: ${schemaResult.primary_key.join(", ")}`
                  : "No primary key"}
              {/if}
            </div>
          </div>
        </div>

        {#if contentError}
          <div class="err-pad">
            <div class="banner error" role="alert">{contentError}</div>
          </div>
        {/if}

        {#if activeTab === "data"}
          <div class="grid-wrap">
            {#if contentLoading && !dataResult}
              <div class="empty-state">Loading data...</div>
            {:else if dataResult && dataResult.kind === "document"}
              <div class="doc-list">
                {#if dataResult.documents.length === 0}
                  <div class="empty-state">No documents on this page.</div>
                {:else}
                  {#each dataResult.documents as doc, idx}
                    <div class="doc-card">
                      <div class="doc-index">Document {page * pageSize + idx + 1}</div>
                      <pre class="doc-pre">{JSON.stringify(doc, null, 2)}</pre>
                    </div>
                  {/each}
                {/if}
              </div>
            {:else if dataResult}
              <table class="data-table">
                <thead>
                  <tr>
                    <th class="row-num">#</th>
                    {#each dataResult.columns as col}
                      <th>
                        <span>{col}</span>
                        {#if colMetaFor(col)?.is_primary_key}
                          <span class="pk-label">PK</span>
                        {/if}
                        {#if colMetaFor(col)?.data_type}
                          <span class="col-type">{colMetaFor(col)?.data_type}</span>
                        {/if}
                      </th>
                    {/each}
                  </tr>
                </thead>
                <tbody>
                  {#if dataResult.rows.length === 0}
                    <tr>
                      <td colspan={dataResult.columns.length + 1} class="empty-cell">
                        No rows on this page.
                      </td>
                    </tr>
                  {:else}
                    {#each dataResult.rows as row, rIdx}
                      <tr>
                        <td class="row-num">{page * pageSize + rIdx + 1}</td>
                        {#each row as cell}
                          <td class={formatCell(cell).cls}>{formatCell(cell).text}</td>
                        {/each}
                      </tr>
                    {/each}
                  {/if}
                </tbody>
              </table>
            {/if}
          </div>

          <footer class="pager">
            <div>{pagerSummary}</div>
            <div class="pager-controls">
              <label for="pageSizeSelect">Page size</label>
              <select
                class="page-select"
                id="pageSizeSelect"
                bind:value={pageSize}
                onchange={() => loadPage(0)}
              >
                <option value={50}>50</option>
                <option value={100}>100</option>
                <option value={250}>250</option>
                <option value={500}>500</option>
              </select>
              <button
                class="btn btn-sm"
                type="button"
                disabled={page === 0 || contentLoading}
                onclick={() => loadPage(page - 1)}
              >
                Previous
              </button>
              <span class="page-label">Page {page + 1}</span>
              <button
                class="btn btn-sm"
                type="button"
                disabled={!dataResult?.has_more || contentLoading}
                onclick={() => loadPage(page + 1)}
              >
                Next
              </button>
            </div>
          </footer>
        {:else if schemaResult}
          <div class="struct-workspace">
            <section>
              <div class="section-head">
                <h2>{selectedEntity.kind === "collection" ? "Sampled fields" : "Columns"}</h2>
                <span class="section-note">{schemaResult.columns.length} {selectedEntity.kind === "collection" ? "fields" : "columns"}</span>
              </div>
              <div class="table-frame">
                <table class="struct-table">
                  <thead>
                    <tr>
                      <th>Name</th>
                      <th>Data type</th>
                      <th>Key</th>
                      <th>Nullable</th>
                      <th>Default</th>
                    </tr>
                  </thead>
                  <tbody>
                    {#if schemaResult.columns.length === 0}
                      <tr>
                        <td colspan={5} class="muted">No columns or sampled fields available.</td>
                      </tr>
                    {:else}
                      {#each schemaResult.columns as col}
                        <tr>
                          <td>{col.name}</td>
                          <td class="type-col">{col.data_type || "unknown"}</td>
                          <td class={col.is_primary_key ? "pk-text" : "muted"}>
                            {col.is_primary_key ? "Primary key" : "None"}
                          </td>
                          <td class="cell-sans">{col.nullable ? "Yes" : "No"}</td>
                          <td class={col.default_value ? "" : "muted"}>
                            {col.default_value ?? "None"}
                          </td>
                        </tr>
                      {/each}
                    {/if}
                  </tbody>
                </table>
              </div>
            </section>

            <section>
              <div class="section-head">
                <h2>Indexes</h2>
                <span class="section-note">{schemaResult.indexes.length} indexes</span>
              </div>
              <div class="table-frame">
                <table class="struct-table">
                  <thead>
                    <tr>
                      <th>Index name</th>
                      <th>Columns</th>
                      <th>Constraint</th>
                    </tr>
                  </thead>
                  <tbody>
                    {#if schemaResult.indexes.length === 0}
                      <tr>
                        <td colspan={3} class="muted">No indexes reported for this object.</td>
                      </tr>
                    {:else}
                      {#each schemaResult.indexes as idx}
                        <tr>
                          <td>{idx.name}</td>
                          <td>{idx.columns.join(", ")}</td>
                          <td class={idx.is_primary ? "pk-text" : idx.is_unique ? "uniq-text" : "cell-sans muted"}>
                            {#if idx.is_primary}
                              Primary, unique
                            {:else if idx.is_unique}
                              Unique
                            {:else}
                              Non-unique
                            {/if}
                          </td>
                        </tr>
                      {/each}
                    {/if}
                  </tbody>
                </table>
              </div>
            </section>
          </div>
        {/if}
      {/if}
      </div>
    {/if}
  </div>
</div>

<style>
  .tree-empty {
    padding: 8px;
    font-size: 13px;
    color: var(--text-muted);
  }

  .tree-err {
    margin: 0 8px 8px;
    padding: 8px;
    border-radius: 6px;
    border: 1px solid var(--danger-border);
    background: var(--danger-bg);
    color: var(--danger-text);
    font-size: 12px;
  }

  .tree-list {
    flex: 1;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 0 4px;
  }

  .tree-node {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 5px 8px;
    border-radius: 6px;
    font-size: 13px;
    color: var(--text);
    background: transparent;
    border: none;
    width: 100%;
    text-align: left;
    transition: background-color 150ms ease, color 150ms ease;
  }

  .tree-node.l1 {
    padding-left: 20px;
  }

  .tree-node.muted-heading {
    color: var(--text-muted);
    font-size: 12.5px;
  }

  .tree-node.l2 {
    padding-left: 32px;
    color: var(--text-muted);
    font-size: 12.5px;
  }

  .tree-node.l2-item {
    padding-left: 32px;
    font-family: var(--font-mono);
    font-size: 12.5px;
  }

  .tree-node.l3 {
    padding-left: 44px;
    font-family: var(--font-mono);
    font-size: 12.5px;
  }

  .tree-node.clickable:hover {
    background: var(--surface-hover);
  }

  .tree-node.selected {
    background: var(--surface-active);
    color: var(--primary);
    font-weight: 600;
  }

  .browser-main {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }

  .entity-header {
    padding: 16px 24px 0;
    background: var(--background);
    border-bottom: 1px solid var(--border);
  }

  .entity-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    margin-bottom: 12px;
  }

  .entity-title-wrap {
    display: flex;
    align-items: baseline;
    gap: 10px;
    min-width: 0;
  }

  .breadcrumb {
    font-family: var(--font-mono);
    font-size: 13px;
    color: var(--text-muted);
  }

  .entity-title-wrap h1 {
    font-family: var(--font-mono);
    font-size: 18px;
    font-weight: 600;
    color: var(--text);
  }

  .entity-kind {
    font-size: 12px;
    color: var(--text-muted);
    border: 1px solid var(--border);
    border-radius: 4px;
    padding: 1px 6px;
  }

  .entity-actions {
    display: flex;
    gap: 8px;
  }

  .tabs-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }

  .tab-summary {
    font-size: 12.5px;
    color: var(--text-muted);
    padding-bottom: 6px;
  }

  .err-pad {
    padding: 12px 24px 0;
  }

  .grid-wrap {
    flex: 1;
    overflow: auto;
    background: var(--background);
  }

  .data-table {
    width: 100%;
    border-collapse: collapse;
    font-family: var(--font-mono);
    font-size: 13px;
  }

  .data-table thead th {
    text-align: left;
    position: sticky;
    top: 0;
    z-index: 1;
    background: var(--surface);
    border-bottom: 1px solid var(--border);
    border-right: 1px solid var(--border-subtle);
    padding: 8px 12px;
    font-weight: 600;
    color: var(--text);
    vertical-align: top;
  }

  .col-type {
    display: block;
    font-size: 11.5px;
    font-weight: 400;
    color: var(--text-muted);
    margin-top: 2px;
  }

  .pk-label {
    font-family: var(--font-sans);
    font-size: 11px;
    font-weight: 600;
    color: var(--warn-text);
    margin-left: 6px;
  }

  .data-table tbody tr {
    border-bottom: 1px solid var(--border-subtle);
    transition: background-color 120ms ease;
  }

  .data-table tbody tr:hover {
    background: var(--surface-hover);
  }

  .data-table tbody td {
    padding: 8px 12px;
    border-right: 1px solid var(--border-subtle);
    white-space: nowrap;
  }

  .row-num {
    width: 44px;
    text-align: right;
    color: var(--text-muted);
    background: var(--surface);
  }

  .val-num {
    text-align: right;
    color: var(--num-text);
  }

  .val-null {
    color: var(--text-muted);
    font-style: italic;
  }

  .val-json {
    color: var(--json-text);
  }

  .empty-cell {
    text-align: center;
    color: var(--text-muted);
    padding: 24px;
  }

  .doc-list {
    padding: 16px 24px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .doc-card {
    border: 1px solid var(--border);
    border-radius: 8px;
    background: var(--surface);
    overflow: hidden;
  }

  .doc-index {
    padding: 6px 12px;
    font-size: 12px;
    font-weight: 600;
    color: var(--text-muted);
    border-bottom: 1px solid var(--border-subtle);
  }

  .doc-pre {
    padding: 10px 12px;
    font-family: var(--font-mono);
    font-size: 12.5px;
    overflow-x: auto;
    color: var(--text);
  }

  .pager {
    height: 44px;
    flex-shrink: 0;
    background: var(--surface);
    border-top: 1px solid var(--border);
    padding: 0 24px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    font-size: 13px;
    color: var(--text-muted);
  }

  .pager-controls {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .page-select {
    background: var(--background);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 4px 8px;
    font-size: 13px;
    color: var(--text);
  }

  .page-label {
    color: var(--text);
    padding: 0 4px;
  }

  .struct-workspace {
    flex: 1;
    overflow-y: auto;
    padding: 24px 32px;
    display: flex;
    flex-direction: column;
    gap: 24px;
  }

  .section-head {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    margin-bottom: 8px;
  }

  .section-head h2 {
    font-size: 15px;
    font-weight: 600;
    color: var(--text);
  }

  .section-note {
    font-size: 13px;
    color: var(--text-muted);
  }

  .table-frame {
    border: 1px solid var(--border);
    border-radius: 8px;
    overflow: hidden;
    background: var(--surface);
  }

  .struct-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 13.5px;
  }

  .struct-table thead th {
    text-align: left;
    padding: 9px 14px;
    background: var(--background);
    border-bottom: 1px solid var(--border);
    color: var(--text-muted);
    font-weight: 600;
    font-size: 12.5px;
  }

  .struct-table tbody tr {
    border-bottom: 1px solid var(--border-subtle);
    transition: background-color 120ms ease;
  }

  .struct-table tbody tr:last-child {
    border-bottom: none;
  }

  .struct-table tbody tr:hover {
    background: var(--surface-hover);
  }

  .struct-table tbody td {
    padding: 9px 14px;
    font-family: var(--font-mono);
    font-size: 13px;
  }

  .cell-sans {
    font-family: var(--font-sans);
    font-size: 13px;
  }

  .type-col {
    color: var(--num-text);
  }

  .pk-text {
    font-family: var(--font-sans);
    font-size: 12px;
    font-weight: 600;
    color: var(--warn-text);
  }

  .uniq-text {
    font-family: var(--font-sans);
    font-size: 12px;
    font-weight: 500;
    color: var(--primary);
  }

  .muted {
    color: var(--text-muted);
  }
</style>
