<script lang="ts">
  import type { Snippet } from "svelte";
  import {
    ENGINE_META,
    formatDbError,
    type DbKind,
    type ProfileSummary,
    type SaveProfileInput,
    type TlsMode,
  } from "../lib/types";
  import { api } from "../lib/api";

  interface Props {
    sidebarNav: Snippet;
    topbar: Snippet;
    profiles: ProfileSummary[];
    enabledDrivers: DbKind[];
    profilesPath: string;
    onProfilesChanged: () => Promise<void>;
    onConnected: (profileId: string) => Promise<void>;
  }

  let {
    sidebarNav,
    topbar,
    profiles,
    enabledDrivers,
    profilesPath,
    onProfilesChanged,
    onConnected,
  }: Props = $props();

  const ENGINES: DbKind[] = ["sqlite", "postgres", "mysql", "mssql", "mongo"];

  let filterText = $state("");
  let selectedId = $state<string | null>(null);
  let isCreating = $state(false);

  // Form fields
  let engine = $state<DbKind>("sqlite");
  let name = $state("");
  let host = $state("127.0.0.1");
  let port = $state("");
  let database = $state("");
  let filePath = $state("");
  let username = $state("");
  let password = $state("");
  let hasStoredPassword = $state(false);
  let clearPassword = $state(false);
  let readOnly = $state(true);
  let tls = $state<TlsMode>("prefer");
  let existingOptions = $state<Record<string, string>>({});

  let busy = $state(false);
  let statusKind = $state<"idle" | "success" | "error">("idle");
  let statusText = $state("");
  let statusLatency = $state<string | null>(null);

  let visibleProfiles = $derived.by(() => {
    const q = filterText.trim().toLowerCase();
    return profiles.filter(
      (p) =>
        !q ||
        p.name.toLowerCase().includes(q) ||
        p.kind.toLowerCase().includes(q) ||
        (p.host ?? "").toLowerCase().includes(q) ||
        (p.file_path ?? "").toLowerCase().includes(q),
    );
  });

  $effect(() => {
    if (!isCreating && selectedId === null && profiles.length > 0) {
      loadProfileIntoForm(profiles[0]);
    }
  });

  function loadProfileIntoForm(p: ProfileSummary) {
    selectedId = p.id;
    isCreating = false;
    engine = p.kind;
    name = p.name;
    host = p.host ?? "";
    port = p.port != null ? String(p.port) : "";
    database = p.database ?? "";
    filePath = p.file_path ?? "";
    username = p.username ?? "";
    password = "";
    hasStoredPassword = p.has_password;
    clearPassword = false;
    readOnly = p.read_only;
    tls = p.tls;
    existingOptions = { ...p.options };
    statusKind = "idle";
    statusText = "";
    statusLatency = null;
  }

  function startNewProfile() {
    selectedId = null;
    isCreating = true;
    engine = enabledDrivers.includes("sqlite") ? "sqlite" : (enabledDrivers[0] ?? "sqlite");
    name = "";
    host = engine === "sqlite" ? "" : "127.0.0.1";
    port = ENGINE_META[engine].defaultPort ? String(ENGINE_META[engine].defaultPort) : "";
    database = "";
    filePath = "";
    username = "";
    password = "";
    hasStoredPassword = false;
    clearPassword = false;
    readOnly = true;
    tls = engine === "sqlite" ? "disabled" : "prefer";
    existingOptions = {};
    statusKind = "idle";
    statusText = "";
    statusLatency = null;
  }

  function selectEngine(next: DbKind) {
    engine = next;
    if (next === "sqlite") {
      tls = "disabled";
      port = "";
    } else {
      if (!host.trim()) host = "127.0.0.1";
      const defPort = ENGINE_META[next].defaultPort;
      if (defPort) port = String(defPort);
      if (tls === "disabled") tls = "prefer";
    }
  }

  function buildInput(): SaveProfileInput {
    const parsedPort =
      engine === "sqlite" || !port.trim() ? null : Number.parseInt(port.trim(), 10);
    return {
      id: isCreating ? null : selectedId,
      name: name.trim(),
      kind: engine,
      host: engine === "sqlite" ? null : host.trim() || null,
      port: Number.isFinite(parsedPort) ? parsedPort : null,
      database: engine === "sqlite" ? null : database.trim() || null,
      file_path: engine === "sqlite" ? filePath.trim() || null : null,
      username: engine === "sqlite" ? null : username.trim() || null,
      password:
        engine === "sqlite"
          ? null
          : password.length > 0
            ? password
            : null,
      clear_password: clearPassword,
      read_only: readOnly,
      tls: engine === "sqlite" ? "disabled" : tls,
      options: isCreating ? {} : { ...existingOptions },
    };
  }

  async function handleTest() {
    busy = true;
    statusKind = "idle";
    statusText = "";
    statusLatency = null;
    try {
      const res = await api.testProfileConnection(buildInput());
      statusKind = "success";
      statusText = res.message;
      statusLatency = `${res.elapsed_ms} ms`;
    } catch (err) {
      statusKind = "error";
      statusText = formatDbError(err);
    } finally {
      busy = false;
    }
  }

  async function handleSave(): Promise<ProfileSummary | null> {
    if (!name.trim()) {
      statusKind = "error";
      statusText = "Profile name is required.";
      return null;
    }
    busy = true;
    statusKind = "idle";
    statusText = "";
    statusLatency = null;
    try {
      const saved = await api.saveProfile(buildInput());
      await onProfilesChanged();
      loadProfileIntoForm(saved);
      statusKind = "success";
      statusText = "Profile saved to app_data_dir.";
      return saved;
    } catch (err) {
      statusKind = "error";
      statusText = formatDbError(err);
      return null;
    } finally {
      busy = false;
    }
  }

  async function handleConnect() {
    let targetId = selectedId;
    if (isCreating || !targetId) {
      const saved = await handleSave();
      if (!saved) return;
      targetId = saved.id;
    } else {
      const saved = await handleSave();
      if (!saved) return;
      targetId = saved.id;
    }
    busy = true;
    try {
      await onConnected(targetId);
    } catch (err) {
      statusKind = "error";
      statusText = formatDbError(err);
    } finally {
      busy = false;
    }
  }

  async function handleDuplicate() {
    if (!selectedId) return;
    isCreating = true;
    selectedId = null;
    name = name ? `${name} Copy` : "New Connection Copy";
    password = "";
    hasStoredPassword = false;
    clearPassword = false;
    statusKind = "idle";
    statusText = "";
  }

  async function handleDelete() {
    if (!selectedId) return;
    busy = true;
    try {
      await api.deleteProfile(selectedId);
      selectedId = null;
      await onProfilesChanged();
      if (profiles.length > 0) {
        loadProfileIntoForm(profiles[0]);
      } else {
        startNewProfile();
      }
    } catch (err) {
      statusKind = "error";
      statusText = formatDbError(err);
    } finally {
      busy = false;
    }
  }

  function subtitleFor(p: ProfileSummary): string {
    if (p.kind === "sqlite") return p.file_path ?? "(no file path)";
    const h = p.host ?? "localhost";
    const pt = p.port != null ? `:${p.port}` : "";
    const db = p.database ? `/${p.database}` : "";
    return `${h}${pt}${db}`;
  }
</script>

<div class="app">
  <aside class="sidebar">
    {@render sidebarNav()}
    <div class="sidebar-section">
      <div class="sidebar-section-head">
        <h2>Saved profiles</h2>
        <button class="btn btn-sm" type="button" onclick={startNewProfile}>New</button>
      </div>
      <div class="filter-box">
        <input
          class="input input-sm"
          bind:value={filterText}
          aria-label="Filter saved profiles"
          placeholder="Filter profiles"
        />
      </div>
      <div class="filter-count">{visibleProfiles.length} of {profiles.length} profiles</div>
      <div class="profile-list">
        {#if visibleProfiles.length === 0}
          <div class="list-empty">No profiles found. Create one to connect.</div>
        {:else}
          {#each visibleProfiles as p (p.id)}
            <button
              type="button"
              class={["profile-item", !isCreating && p.id === selectedId && "selected"]}
              onclick={() => loadProfileIntoForm(p)}
            >
              <div class="profile-row">
                <span class="profile-name">{p.name}</span>
                <span class="engine-tag">{ENGINE_META[p.kind].shortTag}</span>
              </div>
              <div class="profile-host">{subtitleFor(p)}</div>
              <div class={["profile-mode", !p.read_only && "rw"]}>
                {p.read_only ? "Read-only" : "Read and write"}
              </div>
            </button>
          {/each}
        {/if}
      </div>
    </div>
  </aside>

  <div class="main">
    {@render topbar()}
    <main class="workspace-pane">
    <div class="form-container">
      <div class="page-head">
        <div>
          <h1>{isCreating || !selectedId ? "New connection" : "Edit connection"}</h1>
          <p>Profiles are saved in app_data_dir and passwords are stored in Windows Credential Manager.</p>
        </div>
        {#if !isCreating && selectedId}
          <div class="page-head-actions">
            <button class="btn btn-sm" type="button" onclick={handleDuplicate} disabled={busy}>
              Duplicate
            </button>
            <button class="btn btn-sm btn-danger" type="button" onclick={handleDelete} disabled={busy}>
              Delete
            </button>
          </div>
        {/if}
      </div>

      <form class="form-grid" onsubmit={(e) => { e.preventDefault(); handleSave(); }}>
        <div class="field">
          <span class="field-label">Database engine</span>
          <div class="engine-group" role="radiogroup" aria-label="Database engine">
            {#each ENGINES as kind}
              <button
                class={["engine-btn", engine === kind && "active"]}
                type="button"
                role="radio"
                aria-checked={engine === kind}
                disabled={enabledDrivers.length > 0 && !enabledDrivers.includes(kind)}
                onclick={() => selectEngine(kind)}
              >
                {ENGINE_META[kind].label}
              </button>
            {/each}
          </div>
        </div>

        <div class="row-2">
          <div class="field">
            <label for="fName">Profile name</label>
            <input class="input" id="fName" bind:value={name} placeholder="Local SQLite or Staging DB" />
          </div>
          {#if engine !== "sqlite"}
            <div class="field">
              <label for="fTls">TLS mode</label>
              <select class="input" id="fTls" bind:value={tls}>
                <option value="prefer">Prefer</option>
                <option value="require">Require</option>
                <option value="verify_ca">Verify CA</option>
                <option value="verify_full">Verify Full</option>
                <option value="disabled">Disabled</option>
              </select>
            </div>
          {/if}
        </div>

        {#if engine === "sqlite"}
          <div class="field">
            <label for="fFilePath">Database file path</label>
            <input
              class="input input-mono"
              id="fFilePath"
              bind:value={filePath}
              placeholder="C:\Data\app.sqlite or :memory:"
            />
          </div>
        {:else}
          <div class="row-3">
            <div class="field">
              <label for="fHost">Host</label>
              <input class="input input-mono" id="fHost" bind:value={host} placeholder="127.0.0.1" />
            </div>
            <div class="field">
              <label for="fPort">Port</label>
              <input class="input input-mono" id="fPort" bind:value={port} placeholder={String(ENGINE_META[engine].defaultPort ?? "")} />
            </div>
            <div class="field">
              <label for="fDb">Database</label>
              <input class="input input-mono" id="fDb" bind:value={database} placeholder="Optional default database" />
            </div>
          </div>

          <div class="row-2">
            <div class="field">
              <label for="fUser">Username</label>
              <input class="input input-mono" id="fUser" bind:value={username} />
            </div>
            <div class="field">
              <label for="fPass">
                <span>Password</span>
                <span class="field-hint">
                  {#if hasStoredPassword && !clearPassword}
                    Saved in OS keychain
                  {:else}
                    Stored in OS keychain
                  {/if}
                </span>
              </label>
              <div class="pw-row">
                <input
                  class="input input-mono"
                  type="password"
                  id="fPass"
                  bind:value={password}
                  placeholder={hasStoredPassword && !clearPassword ? "Leave blank to keep saved password" : "Enter password"}
                  oninput={() => { if (password.length > 0) clearPassword = false; }}
                />
                {#if hasStoredPassword && !clearPassword}
                  <button
                    class="btn btn-sm"
                    type="button"
                    onclick={() => { clearPassword = true; password = ""; }}
                  >
                    Clear
                  </button>
                {/if}
              </div>
            </div>
          </div>
        {/if}

        <label class={["checkbox-row", !readOnly && "warn"]} for="fReadOnly">
          <input type="checkbox" id="fReadOnly" bind:checked={readOnly} />
          <div>
            <div class="checkbox-title">{readOnly ? "Read-only mode" : "Read and write mode"}</div>
            <div class="checkbox-desc">
              {readOnly
                ? "Blocks INSERT, UPDATE, DELETE, DROP, and schema changes on this connection."
                : "Write statements are allowed on this connection."}
            </div>
          </div>
        </label>

        {#if statusKind !== "idle"}
          <div class={["banner", statusKind === "success" && "success", statusKind === "error" && "error"]} role="status">
            <span>{statusText}</span>
            {#if statusLatency}
              <span class="mono-meta">{statusLatency}</span>
            {/if}
          </div>
        {/if}

        <div class="form-actions">
          <div class="storage-path" title={profilesPath}>{profilesPath}</div>
          <div class="action-btns">
            <button class="btn" type="button" onclick={handleTest} disabled={busy}>
              Test connection
            </button>
            <button class="btn" type="submit" disabled={busy}>
              Save
            </button>
            <button class="btn btn-primary" type="button" onclick={handleConnect} disabled={busy}>
              Connect
            </button>
          </div>
        </div>
      </form>
    </div>
  </main>
  </div>
</div>

<style>
  .profile-list {
    flex: 1;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 0 4px;
  }

  .list-empty {
    padding: 16px 8px;
    font-size: 13px;
    color: var(--text-muted);
  }

  .profile-item {
    width: 100%;
    text-align: left;
    background: transparent;
    border: 1px solid transparent;
    border-radius: 6px;
    padding: 8px 10px;
    display: flex;
    flex-direction: column;
    gap: 2px;
    transition: background-color 150ms ease, border-color 150ms ease;
  }

  .profile-item:hover {
    background: var(--surface-hover);
  }

  .profile-item.selected {
    background: var(--surface-active);
    border-color: var(--primary);
  }

  .profile-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .profile-name {
    font-weight: 600;
    font-size: 13.5px;
    color: var(--text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .engine-tag {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-muted);
    border: 1px solid var(--border);
    border-radius: 4px;
    padding: 1px 5px;
    flex-shrink: 0;
  }

  .profile-host {
    font-family: var(--font-mono);
    font-size: 12px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .profile-mode {
    font-size: 12px;
    color: var(--text-muted);
  }

  .profile-mode.rw {
    color: var(--warn-text);
  }

  .workspace-pane {
    flex: 1;
    min-width: 0;
    overflow-y: auto;
    padding: 24px 32px;
  }

  .form-container {
    max-width: 760px;
    display: flex;
    flex-direction: column;
    gap: 24px;
  }

  .page-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 16px;
    padding-bottom: 16px;
    border-bottom: 1px solid var(--border-subtle);
  }

  .page-head h1 {
    font-size: 20px;
    font-weight: 600;
    line-height: 1.3;
  }

  .page-head p {
    font-size: 13.5px;
    color: var(--text-muted);
    margin-top: 4px;
  }

  .page-head-actions {
    display: flex;
    gap: 8px;
    flex-shrink: 0;
  }

  .form-grid {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .row-2 {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 16px;
  }

  .row-3 {
    display: grid;
    grid-template-columns: 2fr 1fr 1.5fr;
    gap: 16px;
  }

  .field {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .field label,
  .field-label {
    font-size: 13px;
    font-weight: 500;
    color: var(--text);
    display: flex;
    justify-content: space-between;
    gap: 8px;
  }

  .field-hint {
    font-size: 12px;
    font-weight: 400;
    color: var(--text-muted);
  }

  .pw-row {
    display: flex;
    gap: 8px;
  }

  .engine-group {
    display: grid;
    grid-template-columns: repeat(5, 1fr);
    gap: 8px;
  }

  .engine-btn {
    padding: 8px 10px;
    border-radius: 6px;
    border: 1px solid var(--border);
    background: var(--surface);
    color: var(--text-muted);
    font-size: 13px;
    font-weight: 500;
    text-align: center;
    transition: background-color 150ms ease, border-color 150ms ease, color 150ms ease;
  }

  .engine-btn:hover:not(:disabled) {
    background: var(--surface-hover);
    color: var(--text);
  }

  .engine-btn.active {
    border-color: var(--primary);
    background: var(--surface-active);
    color: var(--text);
    font-weight: 600;
  }

  .engine-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .checkbox-row {
    display: flex;
    align-items: flex-start;
    gap: 12px;
    padding: 12px 16px;
    border-radius: 6px;
    border: 1px solid var(--border);
    background: var(--surface);
    cursor: pointer;
  }

  .checkbox-row.warn {
    border-color: var(--warn-border);
    background: var(--warn-bg);
  }

  .checkbox-row input[type="checkbox"] {
    width: 16px;
    height: 16px;
    margin-top: 3px;
    accent-color: var(--primary);
    flex-shrink: 0;
  }

  .checkbox-title {
    font-size: 14px;
    font-weight: 500;
    color: var(--text);
  }

  .checkbox-desc {
    font-size: 13px;
    color: var(--text-muted);
    margin-top: 2px;
  }

  .mono-meta {
    font-family: var(--font-mono);
    font-size: 12.5px;
    white-space: nowrap;
  }

  .form-actions {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding-top: 16px;
    border-top: 1px solid var(--border-subtle);
  }

  .storage-path {
    font-family: var(--font-mono);
    font-size: 12px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .action-btns {
    display: flex;
    gap: 8px;
    flex-shrink: 0;
  }
</style>
