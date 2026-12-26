<script lang="ts">
  import type { Snippet } from "svelte";
  import { api } from "../lib/api";
  import {
    TEMPLATE_LANGUAGE_LABELS,
    templateContextFromEntity,
  } from "../lib/templates";
  import {
    ENGINE_META,
    formatDbError,
    type ActiveConnection,
    type CellValue,
    type EntityRef,
    type QueryHistoryEntry,
    type QueryTemplate,
    type ResultSet,
    type TemplateLanguage,
  } from "../lib/types";

  interface Props {
    sidebarNav: Snippet;
    topbar: Snippet;
    connection: ActiveConnection | null;
    contextEntity: EntityRef | null;
    contextFirstColumn: string | undefined;
    initialQuery: string | null;
    onConsumedInitialQuery: () => void;
    onGoConnections: () => void;
  }

  let {
    sidebarNav,
    topbar,
    connection,
    contextEntity,
    contextFirstColumn,
    initialQuery,
    onConsumedInitialQuery,
    onGoConnections,
  }: Props = $props();

  let tplFilter = $state("");
  let tplLangScope = $state<"all" | "dialect" | "sql">("all");
  let loadedTemplates = $state<QueryTemplate[]>([]);
  let loadedKind = $state<ActiveConnection["kind"] | null>(null);
  let activeTemplateId = $state<string | null>(null);
  let queryText = $state("");
  let maxRows = $state(1000);
  let running = $state(false);
  let activeTab = $state<"results" | "history">("results");
  let result = $state<ResultSet | null>(null);
  let errorMsg = $state<string | null>(null);
  let history = $state<QueryHistoryEntry[]>([]);
  let nextHistoryId = $state(1);
  let gutterEl = $state<HTMLDivElement | null>(null);

  let scopedTemplates = $derived.by(() => {
    if (!connection) return [];
    if (connection.kind === "mongo" || tplLangScope === "all") {
      return loadedTemplates;
    }
    if (tplLangScope === "sql") {
      return loadedTemplates.filter((t) => t.language === "sql");
    }
    return loadedTemplates.filter((t) => t.language === connection.kind);
  });

  let visibleTemplates = $derived.by(() => {
    const q = tplFilter.trim().toLowerCase();
    return scopedTemplates.filter(
      (t) =>
        !q ||
        t.title.toLowerCase().includes(q) ||
        t.description.toLowerCase().includes(q) ||
        t.preview.toLowerCase().includes(q),
    );
  });

  let lineNumbers = $derived.by(() => {
    const count = Math.max(1, queryText.split("\n").length);
    return Array.from({ length: count }, (_, i) => i + 1);
  });

  $effect(() => {
    const kind = connection?.kind ?? null;
    if (kind !== loadedKind) {
      loadedKind = kind;
      tplLangScope = "all";
      activeTemplateId = null;
      if (kind) {
        void loadTemplatesFor(kind);
      } else {
        loadedTemplates = [];
      }
    }
  });

  $effect(() => {
    if (initialQuery !== null) {
      queryText = initialQuery;
      onConsumedInitialQuery();
    }
  });

  async function loadTemplatesFor(kind: ActiveConnection["kind"]) {
    try {
      const list = await api.listTemplatesForDriver(kind, kind !== "mongo");
      loadedTemplates = list;
      if (queryText.trim().length === 0 && initialQuery === null && list.length > 0) {
        await applyTemplate(list[0]);
      }
    } catch (err) {
      errorMsg = formatDbError(err);
    }
  }

  async function applyTemplate(tpl: QueryTemplate) {
    activeTemplateId = tpl.id;
    try {
      const ctx = templateContextFromEntity(
        contextEntity,
        contextFirstColumn,
        Math.min(maxRows, 100),
      );
      queryText = await api.renderTemplate(tpl.id, ctx);
    } catch (err) {
      errorMsg = formatDbError(err);
    }
  }

  function langShortBadge(lang: TemplateLanguage): string {
    return TEMPLATE_LANGUAGE_LABELS[lang];
  }

  function syncGutterScroll(e: Event) {
    if (!gutterEl) return;
    const target = e.currentTarget as HTMLTextAreaElement;
    gutterEl.scrollTop = target.scrollTop;
  }

  function contextLabel(): string {
    if (!contextEntity) return "None selected";
    if (contextEntity.schema) return `${contextEntity.schema}.${contextEntity.name}`;
    return contextEntity.name;
  }

  async function runQuery() {
    if (!connection || running) return;
    const text = queryText.trim();
    if (!text) {
      errorMsg = "Query must not be empty.";
      return;
    }

    running = true;
    errorMsg = null;
    activeTab = "results";
    const startTime = new Date().toLocaleTimeString([], { hour12: false });

    try {
      const res = await api.execute(connection.connection_id, text, maxRows);
      result = res;
      history = [
        {
          id: nextHistoryId++,
          time: startTime,
          query: text,
          elapsed_ms: res.elapsed_ms,
          rows: res.kind === "affected" ? (res.affected_rows ?? 0) : res.row_count,
          error: null,
        },
        ...history.slice(0, 49),
      ];
    } catch (err) {
      const formatted = formatDbError(err);
      errorMsg = formatted;
      history = [
        {
          id: nextHistoryId++,
          time: startTime,
          query: text,
          elapsed_ms: 0,
          rows: 0,
          error: formatted,
        },
        ...history.slice(0, 49),
      ];
    } finally {
      running = false;
    }
  }

  async function cancelQuery() {
    if (!connection || !running) return;
    try {
      await api.cancel(connection.connection_id);
    } catch (err) {
      errorMsg = formatDbError(err);
    }
  }

  function formatQuery() {
    if (!connection) return;
    if (connection.kind === "mongo") {
      try {
        queryText = JSON.stringify(JSON.parse(queryText), null, 2);
      } catch {
        // Keep raw text when JSON is currently incomplete.
      }
      return;
    }
    queryText = queryText
      .split("\n")
      .map((line) => line.trimEnd())
      .join("\n")
      .trim();
  }

  function exportCsv() {
    if (!result || result.kind !== "tabular" || result.columns.length === 0) return;
    const escape = (val: string) => {
      if (val.includes(",") || val.includes('"') || val.includes("\n")) {
        return `"${val.replaceAll('"', '""')}"`;
      }
      return val;
    };
    const header = result.columns.map(escape).join(",");
    const body = result.rows.map((row) =>
      row.map((cell) => escape(plainCellValue(cell))).join(","),
    );
    const csv = [header, ...body].join("\n");
    const blob = new Blob([csv], { type: "text/csv;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = "query-results.csv";
    a.click();
    URL.revokeObjectURL(url);
  }

  function plainCellValue(cell: CellValue): string {
    switch (cell.kind) {
      case "null":
        return "";
      case "bool":
        return cell.value ? "true" : "false";
      case "int":
      case "float":
        return String(cell.value);
      case "string":
      case "bytes":
        return cell.value;
      case "json":
        return JSON.stringify(cell.value);
    }
  }

  function displayCell(cell: CellValue): { text: string; cls: string } {
    switch (cell.kind) {
      case "null":
        return { text: "NULL", cls: "val-null" };
      case "bool":
      case "int":
      case "float":
        return { text: String(cell.value), cls: "val-num" };
      case "bytes":
        return { text: `base64(${cell.value.slice(0, 24)})`, cls: "val-null" };
      case "json":
        return { text: JSON.stringify(cell.value), cls: "val-json" };
      case "string":
        return { text: cell.value, cls: "" };
    }
  }

  function handleKeyDown(e: KeyboardEvent) {
    if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
      e.preventDefault();
      void runQuery();
    }
  }
</script>

<div class="app">
  <aside class="sidebar">
    {@render sidebarNav()}
    {#if connection}
      <div class="sidebar-section">
        <div class="sidebar-section-head">
          <h2>Query templates</h2>
          <span class="lang-tag">{ENGINE_META[connection.kind].languageLabel}</span>
        </div>
        <div class="context-line">
          <span>{connection.kind === "mongo" ? "Collection" : "Table"}</span>
          <code>{contextLabel()}</code>
        </div>
        {#if connection.kind !== "mongo"}
          <div class="lang-scope" role="group" aria-label="Template language filter">
            <button
              type="button"
              class={["scope-btn", tplLangScope === "all" && "active"]}
              onclick={() => (tplLangScope = "all")}
            >
              All
            </button>
            <button
              type="button"
              class={["scope-btn", tplLangScope === "dialect" && "active"]}
              onclick={() => (tplLangScope = "dialect")}
            >
              {ENGINE_META[connection.kind].languageLabel}
            </button>
            <button
              type="button"
              class={["scope-btn", tplLangScope === "sql" && "active"]}
              onclick={() => (tplLangScope = "sql")}
            >
              Generic SQL
            </button>
          </div>
        {/if}
        <div class="filter-box">
          <input
            class="input input-sm"
            bind:value={tplFilter}
            aria-label="Filter query templates"
            placeholder="Filter templates"
          />
        </div>
        <div class="filter-count">{visibleTemplates.length} of {scopedTemplates.length} templates</div>
        <div class="tpl-list">
          {#each visibleTemplates as tpl (tpl.id)}
            <button
              type="button"
              class={["tpl-card", tpl.id === activeTemplateId && "selected"]}
              onclick={() => applyTemplate(tpl)}
            >
              <div class="tpl-head">
                <div class="tpl-title">{tpl.title}</div>
                {#if connection.kind !== "mongo" && tplLangScope === "all"}
                  <span class="tpl-lang">{langShortBadge(tpl.language)}</span>
                {/if}
              </div>
              <div class="tpl-desc">{tpl.description}</div>
              <div class="tpl-code">{tpl.preview}</div>
            </button>
          {/each}
        </div>
      </div>
    {:else}
      <div class="sidebar-section">
        <div class="sidebar-section-head">
          <h2>Query templates</h2>
        </div>
        <div class="tpl-empty">Connect to a database to browse dialect templates.</div>
      </div>
    {/if}
  </aside>

  <div class="main">
    {@render topbar()}
    {#if !connection}
      <div class="empty-state">
        <h2>No active connection</h2>
        <p>Connect to a saved profile to run queries and use built-in language templates.</p>
        <button class="btn btn-primary" type="button" onclick={onGoConnections}>Open Connections</button>
      </div>
    {:else}
      <div class="query-main">
      <div class="q-toolbar">
        <div class="q-left">
          <button class="btn btn-sm btn-primary" type="button" onclick={runQuery} disabled={running}>
            {running ? "Running..." : "Run (Ctrl+Enter)"}
          </button>
          <button class="btn btn-sm" type="button" onclick={cancelQuery} disabled={!running}>
            Cancel
          </button>
          <label class="limit-label" for="limitSelect">Row limit</label>
          <select class="limit-select" id="limitSelect" bind:value={maxRows}>
            <option value={100}>100</option>
            <option value={1000}>1000</option>
            <option value={5000}>5000</option>
            <option value={10000}>10000</option>
          </select>
        </div>
        <div class="q-right">
          <button class="btn btn-sm" type="button" onclick={formatQuery}>Format</button>
          <button
            class="btn btn-sm"
            type="button"
            onclick={exportCsv}
            disabled={!result || result.kind !== "tabular" || result.columns.length === 0}
          >
            Export CSV
          </button>
        </div>
      </div>

      <div class="editor-wrap">
        <div class="gutter" bind:this={gutterEl} aria-hidden="true">
          {#each lineNumbers as n}
            <div>{n}</div>
          {/each}
        </div>
        <textarea
          class="code-editor"
          bind:value={queryText}
          spellcheck="false"
          aria-label="Query editor"
          onscroll={syncGutterScroll}
          onkeydown={handleKeyDown}
          placeholder={connection.kind === "mongo"
            ? '{"find": "collection", "filter": {}, "limit": 50}'
            : "SELECT * FROM table LIMIT 100;"}
        ></textarea>
      </div>

      <div class="results-area">
        <div class="tabs-bar">
          <div class="tabs" role="tablist">
            <button
              class={["tab", activeTab === "results" && "active"]}
              type="button"
              role="tab"
              aria-selected={activeTab === "results"}
              onclick={() => (activeTab = "results")}
            >
              Results
            </button>
            <button
              class={["tab", activeTab === "history" && "active"]}
              type="button"
              role="tab"
              aria-selected={activeTab === "history"}
              onclick={() => (activeTab = "history")}
            >
              History
            </button>
          </div>
          <div class="res-meta">
            {#if result}
              {#if result.kind === "affected"}
                {result.affected_rows ?? 0} rows affected in {result.elapsed_ms} ms
              {:else if result.kind === "document"}
                {result.row_count} documents{result.has_more ? " (truncated)" : ""} in {result.elapsed_ms} ms
              {:else}
                {result.row_count} rows{result.has_more ? " (truncated)" : ""} in {result.elapsed_ms} ms
              {/if}
            {/if}
          </div>
        </div>

        {#if activeTab === "results"}
          <div class="res-table-wrap">
            {#if errorMsg}
              <div class="pad-box">
                <div class="banner error" role="alert">{errorMsg}</div>
              </div>
            {:else if !result}
              <div class="empty-state">Press Run or Ctrl+Enter to execute a query.</div>
            {:else if result.kind === "affected"}
              <div class="pad-box">
                <div class="banner success" role="status">
                  Statement completed: {result.affected_rows ?? 0} rows affected in {result.elapsed_ms} ms.
                </div>
              </div>
            {:else if result.kind === "document"}
              <div class="doc-list">
                {#if result.documents.length === 0}
                  <div class="empty-state">Query returned 0 documents.</div>
                {:else}
                  {#each result.documents as doc, idx}
                    <div class="doc-card">
                      <div class="doc-index">Document {idx + 1}</div>
                      <pre class="doc-pre">{JSON.stringify(doc, null, 2)}</pre>
                    </div>
                  {/each}
                {/if}
              </div>
            {:else}
              <table class="res-table">
                <thead>
                  <tr>
                    <th class="row-num">#</th>
                    {#each result.columns as col}
                      <th>{col}</th>
                    {/each}
                  </tr>
                </thead>
                <tbody>
                  {#if result.rows.length === 0}
                    <tr>
                      <td colspan={result.columns.length + 1} class="empty-cell">
                        Query returned 0 rows.
                      </td>
                    </tr>
                  {:else}
                    {#each result.rows as row, rIdx}
                      <tr>
                        <td class="row-num">{rIdx + 1}</td>
                        {#each row as cell}
                          <td class={displayCell(cell).cls}>{displayCell(cell).text}</td>
                        {/each}
                      </tr>
                    {/each}
                  {/if}
                </tbody>
              </table>
            {/if}
          </div>
        {:else}
          <div class="res-table-wrap">
            <table class="res-table">
              <thead>
                <tr>
                  <th class="row-num">#</th>
                  <th>Time</th>
                  <th>Query</th>
                  <th class="align-right">Duration</th>
                  <th class="align-right">Rows</th>
                </tr>
              </thead>
              <tbody>
                {#if history.length === 0}
                  <tr>
                    <td colspan={5} class="empty-cell">No queries run in this session yet.</td>
                  </tr>
                {:else}
                  {#each history as item, idx (item.id)}
                    <tr
                      class="history-row"
                      onclick={() => {
                        queryText = item.query;
                        activeTab = "results";
                      }}
                    >
                      <td class="row-num">{idx + 1}</td>
                      <td>{item.time}</td>
                      <td class="query-cell">{item.error ? `ERROR: ${item.query}` : item.query}</td>
                      <td class="val-num">{item.elapsed_ms} ms</td>
                      <td class="val-num">{item.rows}</td>
                    </tr>
                  {/each}
                {/if}
              </tbody>
            </table>
          </div>
        {/if}
      </div>
      </div>
    {/if}
  </div>
</div>

<style>
  .tpl-empty {
    padding: 8px;
    font-size: 13px;
    color: var(--text-muted);
  }

  .lang-tag {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-muted);
    border: 1px solid var(--border);
    border-radius: 4px;
    padding: 1px 6px;
  }

  .context-line {
    margin: 0 8px 8px;
    padding: 6px 8px;
    border-radius: 6px;
    border: 1px solid var(--border-subtle);
    background: var(--background);
    font-size: 12px;
    color: var(--text-muted);
    display: flex;
    justify-content: space-between;
    gap: 8px;
  }

  .context-line code {
    font-family: var(--font-mono);
    color: var(--text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .lang-scope {
    display: grid;
    grid-template-columns: auto 1fr auto;
    gap: 4px;
    padding: 0 8px 8px;
  }

  .scope-btn {
    padding: 4px 6px;
    border-radius: 6px;
    border: 1px solid var(--border);
    background: var(--background);
    color: var(--text-muted);
    font-size: 11.5px;
    font-weight: 500;
    transition: background-color 150ms ease, border-color 150ms ease, color 150ms ease;
  }

  .scope-btn:hover {
    background: var(--surface-hover);
    color: var(--text);
  }

  .scope-btn.active {
    border-color: var(--primary);
    background: var(--surface-active);
    color: var(--text);
    font-weight: 600;
  }

  .tpl-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }

  .tpl-lang {
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--text-muted);
    border: 1px solid var(--border-subtle);
    border-radius: 4px;
    padding: 0 4px;
    flex-shrink: 0;
  }

  .tpl-list {
    flex: 1;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 0 4px;
  }

  .tpl-card {
    width: 100%;
    text-align: left;
    background: var(--background);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 8px 10px;
    display: flex;
    flex-direction: column;
    gap: 3px;
    transition: background-color 150ms ease, border-color 150ms ease;
  }

  .tpl-card:hover {
    background: var(--surface-hover);
  }

  .tpl-card.selected {
    border-color: var(--primary);
    background: var(--surface-active);
  }

  .tpl-title {
    font-size: 13px;
    font-weight: 600;
    color: var(--text);
  }

  .tpl-desc {
    font-size: 12px;
    color: var(--text-muted);
  }

  .tpl-code {
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: var(--text-muted);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .query-main {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }

  .q-toolbar {
    height: 48px;
    flex-shrink: 0;
    padding: 0 24px;
    background: var(--background);
    border-bottom: 1px solid var(--border);
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
  }

  .q-left,
  .q-right {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .limit-label {
    font-size: 13px;
    color: var(--text-muted);
    margin-left: 8px;
  }

  .limit-select {
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 5px 8px;
    font-size: 13px;
    color: var(--text);
  }

  .editor-wrap {
    height: 260px;
    flex-shrink: 0;
    background: var(--background);
    border-bottom: 1px solid var(--border);
    display: flex;
    font-family: var(--font-mono);
    font-size: 13.5px;
    line-height: 1.65;
    overflow: hidden;
  }

  .gutter {
    width: 48px;
    flex-shrink: 0;
    background: var(--surface);
    border-right: 1px solid var(--border-subtle);
    padding: 14px 10px;
    text-align: right;
    color: var(--text-muted);
    user-select: none;
    overflow: hidden;
  }

  .code-editor {
    flex: 1;
    background: var(--background);
    color: var(--text);
    border: none;
    resize: none;
    padding: 14px 18px;
    font-family: var(--font-mono);
    font-size: 13.5px;
    line-height: 1.65;
    white-space: pre;
    overflow: auto;
  }

  .results-area {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    background: var(--background);
  }

  .tabs-bar {
    padding: 0 24px;
    background: var(--surface);
    border-bottom: 1px solid var(--border);
    display: flex;
    align-items: center;
    justify-content: space-between;
  }

  .res-meta {
    font-size: 13px;
    color: var(--text-muted);
  }

  .res-table-wrap {
    flex: 1;
    overflow: auto;
  }

  .pad-box {
    padding: 16px 24px;
  }

  .res-table {
    width: 100%;
    border-collapse: collapse;
    font-family: var(--font-mono);
    font-size: 13px;
  }

  .res-table thead th {
    text-align: left;
    padding: 8px 14px;
    background: var(--surface);
    border-bottom: 1px solid var(--border);
    border-right: 1px solid var(--border-subtle);
    color: var(--text);
    font-weight: 600;
    position: sticky;
    top: 0;
  }

  .res-table tbody tr {
    border-bottom: 1px solid var(--border-subtle);
    transition: background-color 120ms ease;
  }

  .res-table tbody tr:hover {
    background: var(--surface-hover);
  }

  .res-table tbody td {
    padding: 8px 14px;
    border-right: 1px solid var(--border-subtle);
    white-space: nowrap;
  }

  .row-num {
    width: 44px;
    text-align: right;
    color: var(--text-muted);
    background: var(--surface);
  }

  .val-num,
  .align-right {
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

  .history-row {
    cursor: pointer;
  }

  .query-cell {
    max-width: 520px;
    overflow: hidden;
    text-overflow: ellipsis;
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
  }
</style>
